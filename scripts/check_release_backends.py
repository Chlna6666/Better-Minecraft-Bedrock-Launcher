"""Fail packaging if a renderer or embedded shader escapes the release allowlist."""

import argparse
import json
import re
from pathlib import Path

EXPECTED = {"windows": {"dx11"}, "linux": {"opengl", "vulkan"}}
RENDERERS = {"dx11", "dx12", "metal", "opengl", "vulkan", "webgl"}
SHADER_CRATES = {"bmcbl", "gpui", "gpui_3d"}


def check(platform, messages):
    expected = EXPECTED[platform]
    renderers = set()
    owners = {}
    out_dirs = {}
    for line in messages:
        event = json.loads(line)
        if event["reason"] == "build-script-executed":
            out_dirs[event["package_id"]] = Path(event["out_dir"])
        elif event["reason"] == "compiler-artifact" and "lib" in event["target"]["kind"]:
            name = event["target"]["name"]
            if name.startswith("gfx_") and name[4:] in RENDERERS:
                renderers.add(name[4:])
            if name in SHADER_CRATES:
                owners[name] = event["package_id"]

    def require(label, actual, required):
        if actual != required:
            raise SystemExit(f"{label}: expected {sorted(required)}, got {sorted(actual)}")

    require("renderer crates", renderers, expected)
    require("shader owners", set(owners), SHADER_CRATES)
    for name, package_id in sorted(owners.items()):
        # Use Cargo's exact OUT_DIR and referenced data, not stale directories
        # or the empty lookup functions generated for excluded backends.
        table = (out_dirs[package_id] / "shaders_bytes.rs").read_text(encoding="utf-8")
        payloads = set(re.findall(r'"/gfx_shaders/([^/"]+)/', table))
        require(f"{name} embedded shaders", payloads, expected)
    print(f"{platform}: verified renderer crates and embedded shaders: {', '.join(sorted(expected))}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=EXPECTED)
    parser.add_argument("build_log", type=Path)
    args = parser.parse_args()
    with args.build_log.open(encoding="utf-8-sig") as build_log:
        check(args.platform, build_log)
