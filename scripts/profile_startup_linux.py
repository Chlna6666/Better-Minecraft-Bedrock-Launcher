#!/usr/bin/env python3
"""Measure BMCBL process start to the first presentation of its main Wayland window.

Example: python3 scripts/profile_startup_linux.py ./baseline ./candidate --pairs 12
Requires Fedora/Linux, Mutter, dbus-run-session and wp_presentation with a monotonic
clock. Runs a separate compositor; never touches the live desktop or user profile.
--fresh-cache isolates application and Mesa caches per launch, not the kernel page cache.
"""

import argparse
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile
import threading
import time


class NoPresentation(RuntimeError):
    """A real readiness failure. Record it, rather than discard or turn it into a speedup."""


class MainPresentation:
    """Match only the surface identified by BMCBL's xdg_toplevel title."""

    def __init__(self, executable_name="BMCBL"):
        self.titles = {"BMCBL", executable_name}
        self.xdg = {}
        self.toplevel = {}
        self.main = None
        self.feedback = {}
        self.clocks = {}
        self.configured = set()
        self.first_buffer = set()
        self.empty_before_buffer = {}

    def consume(self, line):
        if m := re.search(r"get_xdg_surface\(new id xdg_surface#(\d+), wl_surface#(\d+)\)", line):
            self.xdg[m[1]] = m[2]
        elif m := re.search(r"xdg_surface#(\d+)\.get_toplevel\(new id xdg_toplevel#(\d+)\)", line):
            self.toplevel[m[2]] = self.xdg.get(m[1])
        elif m := re.search(r'xdg_toplevel#(\d+)\.set_title\("([^"]+)"\)', line):
            if m[2] in self.titles:
                self.main = self.toplevel.get(m[1])
        elif m := re.search(r"xdg_surface#(\d+)\.ack_configure\(", line):
            if (surface := self.xdg.get(m[1])) is not None:
                self.configured.add(surface)
        elif m := re.search(r"wl_surface#(\d+)\.attach\(wl_buffer#", line):
            self.first_buffer.add(m[1])
        elif m := re.search(r"wl_surface#(\d+)\.commit\(", line):
            if m[1] in self.configured and m[1] not in self.first_buffer:
                self.empty_before_buffer[m[1]] = self.empty_before_buffer.get(m[1], 0) + 1
        elif m := re.search(r"wp_presentation#(\d+)\.clock_id\((\d+)\)", line):
            self.clocks[m[1]] = int(m[2])
        elif m := re.search(r"wp_presentation#(\d+)\.feedback\(wl_surface#(\d+), new id wp_presentation_feedback#(\d+)\)", line):
            self.feedback[m[3]] = (m[1], m[2])
        elif m := re.search(r"wp_presentation_feedback#(\d+)\.discarded\(", line):
            self.feedback.pop(m[1], None)
        elif m := re.search(r"wp_presentation_feedback#(\d+)\.presented\((\d+), (\d+), (\d+),", line):
            clock, surface = self.feedback.pop(m[1], (None, None))
            if self.main and surface == self.main and self.clocks.get(clock) == time.CLOCK_MONOTONIC:
                return (((int(m[2]) << 32) | int(m[3])) * 10**9 + int(m[4]))
        return None


def sample(executable, env):
    parser = MainPresentation(executable.name)
    start = time.monotonic_ns()
    proc = subprocess.Popen(
        [str(executable)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        env={**env, "WAYLAND_DEBUG": "client"},
    )
    kill_timeout = threading.Timer(15, proc.kill)
    kill_timeout.start()
    result = None
    trace_tail = []
    try:
        for packet in proc.stdout:
            line = packet.decode(errors="replace")
            if "panicked at" in line or "fatal protocol error" in line.lower():
                raise RuntimeError(f"client failed: {line}")
            if any(s in line for s in (".presented(", ".discarded(", ".set_title(", ".feedback(wl_surface", ".clock_id(", ".get_xdg_surface(", ".get_toplevel(")):
                trace_tail.append(line.strip())
                if len(trace_tail) > 25:
                    trace_tail.pop(0)
            presented = parser.consume(line)
            if presented is None:
                continue
            received = time.monotonic_ns()
            if not start <= presented <= received:
                raise RuntimeError("compositor and client clocks do not match")
            pid = Path("/proc") / str(proc.pid)
            status = (pid / "status").read_text()
            fields = (pid / "stat").read_text().rsplit(")", 1)[1].split()
            result = {
                "empty_commits_after_ack_before_buffer": parser.empty_before_buffer.get(parser.main, 0),
                "first_present_ms": round((presented - start) / 1e6, 2),
                "feedback_ms": round((received - start) / 1e6, 2),
                "rss_kib": int(re.search(r"VmRSS:\s*(\d+)", status)[1]),
                "cpu_ms": round(1000 * (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK"), 1),
                "threads": int(re.search(r"Threads:\s*(\d+)", status)[1]),
            }
            cpu_workers = 0
            for name in (pid / "task").glob("*/comm"):
                try:
                    cpu_workers += name.read_text().startswith("bmcbl-cpu-")
                except FileNotFoundError:
                    pass  # A short-lived thread completed after the presentation sample.
            result["launcher_cpu_workers"] = cpu_workers
            # Let BMCBL's asynchronous logger record the selected backend.
            time.sleep(0.24)
            break
    finally:
        if proc.poll() is None:
            proc.terminate()
        try:
            proc.wait(2)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()
        kill_timeout.cancel()
        kill_timeout.join()
    if result is None:
        raise NoPresentation(f"{executable.name}: no verified main-window presentation; surface={parser.main} "
                           f"clocks={parser.clocks}, packets={trace_tail}")
    return result


def private_session(options, root):
    env = dict(os.environ)
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS",
                "SESSION_MANAGER", "XDG_SESSION_ID", "BMCBL_CONFIG_DIR", "ZED_HEADLESS"):
        env.pop(key, None)
    for key in ("HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME",
                "XDG_STATE_HOME", "XDG_CACHE_HOME", "MESA_SHADER_CACHE_DIR"):
        path = root / key
        path.mkdir(mode=0o700)
        env[key] = str(path)
    env.update(GIO_USE_VFS="local", GVFS_DISABLE_FUSE="1", GSETTINGS_BACKEND="memory",
               XDG_SESSION_TYPE="wayland", LC_ALL="C.UTF-8", LANGUAGE="zh_CN", RUST_LOG="info")
    for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        env[key] = "http://127.0.0.1:1"
    cfg = Path(env["XDG_CONFIG_HOME"]) / "bmcbl"
    cfg.mkdir()
    settings = (
        f'[launcher]\nrenderer_backend = "{options.backend}"\nstats_upload = false\n'
        'error_report_sentry_enabled = false\nauto_check_updates = false\n'
        '[app_state]\nagreement_accepted_version = 2\nonboarding_completed_version = 4\nonboarding_stats = false\n'
    )
    (cfg / "settings.toml").write_text(settings)
    command = [
        "dbus-run-session", "--", "mutter", "--headless", "--virtual-monitor", "1280x720@60",
        "--wayland-display", "gpui-startup-bench", "--", sys.executable, str(Path(__file__).resolve()),
        str(options.baseline), str(options.candidate), "--backend", options.backend,
        "--pairs", str(options.pairs), "--private-runtime", str(root),
    ]
    if options.fresh_cache:
        command.append("--fresh-cache")
    if options.vulkan_unavailable:
        command.append("--vulkan-unavailable")
    with (root / "compositor.log").open("w") as log:
        result = subprocess.run(command, env=env, stderr=log)
    data = root / "result.json"
    if result.returncode or not data.exists():
        print((root / "compositor.log").read_text()[-4500:], file=sys.stderr)
        raise RuntimeError("private compositor or benchmark failed")
    report = json.loads(data.read_text())
    diagnostics = (root / "compositor.log").read_text(errors="replace")
    report["compositor_warnings"] = {
        "first_buffer_without_configure_ack": diagnostics.count("committed initial non-empty content without acknowledging configuration"),
        "invalid_window_geometry": diagnostics.count("provided invalid window geometry"),
    }
    print(json.dumps(report, indent=2))


def run_pairs(options):
    root = options.private_runtime
    if Path(os.environ["XDG_RUNTIME_DIR"]).parent != root:
        raise RuntimeError("not inside benchmark's private compositor")
    rows = {"baseline": [], "candidate": []}
    warmup_failures = []
    for index in range(options.pairs + 1):
        order = ("baseline", "candidate") if index % 2 == 0 else ("candidate", "baseline")
        for name in order:
            env = dict(os.environ)
            with tempfile.TemporaryDirectory(dir=root) as directory:
                if options.fresh_cache:
                    for key in ("XDG_CACHE_HOME", "MESA_SHADER_CACHE_DIR"):
                        path = Path(directory) / key
                        path.mkdir()
                        env[key] = str(path)
                if options.vulkan_unavailable:
                    # Only the test client sees an unavailable driver; never the compositor.
                    env["VK_DRIVER_FILES"] = str(root / "missing-vulkan-icd.json")
                try:
                    row = sample(getattr(options, name), env)
                except NoPresentation as error:
                    failure = {"status": "no_main_presentation", "first_present_ms": None, "detail": str(error)}
                    if index:
                        rows[name].append(failure)
                    else:
                        warmup_failures.append(name)
                    continue
            log = (Path(env["XDG_STATE_HOME"]) / "bmcbl/logs/latest.log").read_text(errors="replace")
            backends = re.findall(r"renderer_path=nova-gfx backend=([\w-]+)", log)
            expected = "nova-opengl" if options.backend == "opengl" or options.vulkan_unavailable else "nova-vulkan"
            if backends[-1:] != [expected]:
                raise RuntimeError(f"unexpected rendered backend {backends}, wanted {expected}")
            row["backend"] = expected
            row["render_log"] = [line for line in log.splitlines() if
                                 "renderer preparation:" in line or "device_ms=" in line and "startup:" in line]
            stage = re.search(r"startup critical path complete; entering GPUI elapsed_ms=(\d+)", log)
            row["app_to_gpui_ms"] = int(stage[1]) if stage else None
            if index:
                rows[name].append(row)
    result = {"method": "CLOCK_MONOTONIC process start to confirmed Wayland presentation; AB/BA after warmup pair",
              "fresh_app_and_mesa_cache": options.fresh_cache, "vulkan_unavailable": options.vulkan_unavailable, "warmup_failures": warmup_failures, **rows}
    for name, runs in rows.items():
        successful = [sample for sample in runs if sample["first_present_ms"] is not None]
        result[name + "_failures"] = len(runs) - len(successful)
        result[name + "_median"] = {
            key: statistics.median(s[key] for s in successful) if successful else None
            for key in ("first_present_ms", "cpu_ms", "rss_kib", "threads")
        }
    (root / "result.json").write_text(json.dumps(result, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--pairs", type=int, default=8)
    parser.add_argument("--fresh-cache", action="store_true")
    parser.add_argument("--backend", choices=("auto", "opengl"), default="auto")
    parser.add_argument("--vulkan-unavailable", action="store_true", help="test Vulkan-to-OpenGL fallback")
    parser.add_argument("--private-runtime", type=Path, help=argparse.SUPPRESS)
    options = parser.parse_args()
    if options.pairs < 1:
        parser.error("--pairs must be positive")
    for key in ("baseline", "candidate"):
        setattr(options, key, getattr(options, key).resolve(strict=True))
    if options.private_runtime:
        run_pairs(options)
    else:
        with tempfile.TemporaryDirectory(prefix="bmcbl-present-", ignore_cleanup_errors=True) as directory:
            private_session(options, Path(directory))


if __name__ == "__main__":
    main()
