#!/usr/bin/env python3
"""Compare native GPUI CPU Frame publication with the same fixture at two revisions."""
import argparse
from contextlib import contextmanager, ExitStack
import json
import os
import platform
from pathlib import Path
import statistics
import subprocess
import tempfile

from frame_scaling_stats import paired_publication

PREFIX = "GPUI_FRAME_SCALING "
MODULE = Path("crates/gpui/gpui/src/window/scroll_rows.rs")
FIXTURE = MODULE.with_suffix("") / "frame_scaling.rs"
DECLARATION = "\n#[cfg(test)]\nmod frame_scaling;\n"


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()


@contextmanager
def worktree(root, revision, fixture):
    with tempfile.TemporaryDirectory(prefix="gpui-frame-") as temporary:
        checkout = Path(temporary) / "checkout"
        subprocess.run(["git", "-C", str(root), "worktree", "add", "--detach",
                        str(checkout), revision], check=True)
        try:
            path = checkout / FIXTURE
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(fixture)
            module = checkout / MODULE
            with module.open(encoding="utf-8") as source:
                registered = "mod frame_scaling;" in source.read()
            if not registered:
                with module.open("a", encoding="utf-8") as source:
                    source.write(DECLARATION)
            yield checkout
        finally:
            # Only remove the temporary worktree created above. Never change
            # the user's primary working directory or branch.
            subprocess.run(["git", "-C", str(root), "worktree", "remove",
                            "--force", str(checkout)], check=True)


def run(checkout, features, samples, target, log, mode):
    env = dict(os.environ, GPUI_FRAME_SCALING_SAMPLES=str(samples),
               CARGO_TARGET_DIR=str(target))
    command = ["cargo", "test", "--locked", "--release", "-p", "gpui",
               "--lib", "--no-default-features", "--features", features,
               "frame_scaling::full_frame_scaling", "--", "--ignored",
               "--nocapture", "--test-threads=1"]
    with log.open("w", encoding="utf-8") as output:
        subprocess.run(command, cwd=checkout, env=env, stdout=output,
                       stderr=subprocess.STDOUT, check=True)
    reports = [json.loads(line.split(PREFIX, 1)[1])
               for line in log.read_text(encoding="utf-8").splitlines()
               if PREFIX in line]
    keys = {(row["scenario"], row["scale"]) for row in reports}
    if len(reports) != 15 or len(keys) != 15 or any(
        row["samples"] != samples or row.get("mode") != mode
        or len(row["captured_rows"]) != samples
        or any(len(row[field]) != samples for field in (
            ("draw_ns", "dispatch_ns") if mode == "latency" else
            ("allocation_blocks", "allocation_bytes", "scoped_peak_bytes", "scoped_live_bytes")
        ))
        for row in reports
    ):
        raise RuntimeError(f"incomplete benchmark: {log}")
    return reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", default="HEAD")
    parser.add_argument("--features", required=True,
                        help="same backend/features for both revisions")
    parser.add_argument("--mode", choices=("latency", "allocation"), default="latency")
    parser.add_argument("--samples", type=int)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.samples is None:
        args.samples = 256 if args.mode == "latency" else 16
    minimum = 100 if args.mode == "latency" else 1
    if not minimum <= args.samples <= 10_000 or args.rounds < 1:
        parser.error(f"samples must be {minimum}..10000; rounds must be positive")
    features = args.features.replace(",", " ").split()
    if "dhat-heap" in features and args.mode != "allocation":
        parser.error("dhat-heap cannot be used for latency measurements")
    if args.mode == "allocation" and "dhat-heap" not in features:
        features.append("dhat-heap")
    args.features = " ".join(features)
    root = Path(git(Path.cwd(), "rev-parse", "--show-toplevel"))
    refs = {name: git(root, "rev-parse", "--verify", ref + "^{commit}")
            for name, ref in (("base", args.base), ("head", args.head))}
    fixture = subprocess.check_output(
        ["git", "-C", str(root), "show", f"{refs['head']}:{FIXTURE.as_posix()}"])
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    metadata = {"revisions": refs, "features": args.features,
                "samples": args.samples, "rounds": args.rounds, "mode": args.mode,
                "fixture_revision": refs["head"],
                "platform": platform.platform(), "machine": platform.machine(),
                "cpu_count": os.cpu_count()}
    (output / "metadata.json").write_text(json.dumps(metadata, indent=2), encoding="utf-8")
    results = {"base": [], "head": []}
    with ExitStack() as stack:
        checkouts = {name: stack.enter_context(worktree(root, ref, fixture))
                     for name, ref in refs.items()}
        for index in range(args.rounds):
            order = ("base", "head") if index % 2 == 0 else ("head", "base")
            for name in order:
                print(f"round {index + 1}: {name} {refs[name][:12]}", flush=True)
                rows = run(checkouts[name], args.features, args.samples,
                           output / f"target-{name}", output / f"{index + 1}-{name}.log",
                           args.mode)
                if args.mode == "latency":
                    rows.extend(paired_publication(rows))
                results[name].append(rows)
    (output / "samples.json").write_text(json.dumps(results, indent=2), encoding="utf-8")
    groups = {}
    for name, rounds in results.items():
        for rows in rounds:
            for row in rows:
                key = (row["scenario"], row["scale"])
                groups.setdefault(key, {"base": [], "head": []})[name].append(row)
    summary = []
    for (scenario, scale), sides in sorted(groups.items()):
        base, head = sides["base"], sides["head"]
        if len(base) != args.rounds or len(head) != args.rounds:
            raise RuntimeError(f"missing paired results: {scenario}/{scale}")
        row = {"scenario": scenario, "scale": scale}
        metrics = ("p50_ns", "p95_ns", "p99_ns", "max_ns") if args.mode == "latency" else (
            "allocation_blocks", "allocation_bytes", "scoped_peak_bytes", "scoped_live_bytes")
        for metric in metrics:
            def round_value(item):
                value = item[metric]
                if isinstance(value, list):
                    return max(value) if metric == "scoped_peak_bytes" else statistics.median(value)
                return value
            old = statistics.median(round_value(item) for item in base)
            new = statistics.median(round_value(item) for item in head)
            row[metric] = {"base": old, "head": new,
                           "change_percent": (new / old - 1) * 100 if old else None}
        row["captured_rows"] = {
            name: sorted({count for item in sides[name] for count in item["captured_rows"]})
            for name in sides
        }
        # Compare the actual workload sample-by-sample, not just the set
        # of observed counts. A different capture sequence invalidates A/B.
        row["matching_capture_counts"] = all(
            a["captured_rows"] == b["captured_rows"] for a, b in zip(base, head)
        )
        if not row["matching_capture_counts"]:
            raise RuntimeError(f"capture workload differs: {scenario}/{scale}")
        summary.append(row)
    (output / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(f"Reports: {output / 'summary.json'}")


if __name__ == "__main__":
    main()
