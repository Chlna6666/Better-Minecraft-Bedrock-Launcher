"""Refuse a stable/nightly build whose release metadata differs from Cargo."""
import argparse
from pathlib import Path
import re
import tomllib

SEMVER = r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"


def verify_metadata(manifest, tag, version, channel):
    package = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]
    cargo_version = package["version"]
    if package["name"] != "bmcbl" or not re.fullmatch(SEMVER, cargo_version):
        raise ValueError("invalid BMCBL Cargo package version")
    if tag != f"v{version}":
        raise ValueError("release tag/version mismatch")
    if channel == "stable":
        matches = version == cargo_version
    elif channel == "nightly":
        matches = re.fullmatch(re.escape(cargo_version) + r"-nightly\.[0-9]{8}\.[1-9][0-9]*", version)
    else:
        matches = False
    if not matches:
        raise ValueError(f"{channel} release version {version!r} does not match Cargo {cargo_version!r}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=Path(__file__).resolve().parent.parent / "Cargo.toml")
    parser.add_argument("--tag", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--channel", choices=("stable", "nightly"), required=True)
    args = parser.parse_args()
    verify_metadata(args.manifest, args.tag, args.version, args.channel)
    print(f"Verified {args.channel}: {args.tag}")
