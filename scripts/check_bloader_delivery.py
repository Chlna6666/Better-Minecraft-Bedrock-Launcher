"""Offline release gate: BLoader is delivered at runtime, never by this build."""

import argparse
import json
from pathlib import Path


def check_source(root):
    for path in (
        "assets/bin/BLoader.dll",
        "assets/bin/BLoaderCrashLogger.exe",
        "assets/bin/BLoader.lock",
        ".github/workflows/sync-bloader.yml",
    ):
        if (root / path).exists():
            raise ValueError(f"obsolete embedded BLoader input: {path}")
    # The retired build functions/environment and include paths must not
    # return, even when a previous OUT_DIR still has their compressed files.
    markers = (
        "generate_embedded_bloader",
        "BMCBL_BLOADER_VERSION",
        "BLoader.dll.zst",
        "BLoaderCrashLogger.exe.zst",
    )
    for path in [root / "build.rs", *(root / "src").rglob("*.rs")]:
        content = path.read_text(encoding="utf-8")
        for marker in markers:
            if marker in content:
                raise ValueError(f"obsolete embedded BLoader reference {marker}: {path}")


def check_build(messages):
    owners = set()
    out_dirs = {}
    for line in messages:
        event = json.loads(line)
        if event["reason"] == "build-script-executed":
            out_dirs[event["package_id"]] = Path(event["out_dir"])
        elif event["reason"] == "compiler-artifact":
            target = event["target"]
            if target["name"] == "bmcbl" and "lib" in target["kind"]:
                owners.add(event["package_id"])
    if len(owners) != 1:
        raise ValueError("expected exactly one BMCBL library in Cargo build log")
    owner = owners.pop()
    if owner not in out_dirs:
        raise ValueError("missing BMCBL build-script output")
    report = json.loads(
        (out_dirs[owner] / "resource_size_report.json").read_text(encoding="utf-8")
    )
    loader = report["bloader"]
    if loader["delivery"] != "remote" or any(
        loader[key] != 0 for key in ("source_bytes", "embedded_bytes", "compressed_saved_bytes")
    ):
        raise ValueError("BLoader must be remote with zero embedded/source bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--build-log", type=Path)
    args = parser.parse_args()
    try:
        check_source(args.root)
        if args.build_log:
            with args.build_log.open(encoding="utf-8-sig") as messages:
                check_build(messages)
    except (OSError, ValueError, KeyError) as error:
        parser.exit(1, f"BLoader delivery check failed: {error}\n")
    print("BLoader delivery: remote; no embedded inputs" + (
        "; verified zero embedded bytes" if args.build_log else ""
    ))


if __name__ == "__main__":
    main()
