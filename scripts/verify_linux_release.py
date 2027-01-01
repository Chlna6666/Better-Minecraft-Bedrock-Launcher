"""Verify the four Linux release assets and their portable checksum manifest."""
import argparse
import hashlib
from pathlib import Path

from package_windows import names


def verify_linux_release(folder, tag, channel):
    names(tag, channel)  # shared canonical release tag validation
    prefix = f"BMCBL-linux-x86_64-{tag}"
    manifest = folder / f"{prefix}.sha256"
    if manifest.is_symlink() or not manifest.is_file():
        raise ValueError("missing Linux release checksum manifest")
    expected = []
    for suffix in ("deb", "rpm", "AppImage", "flatpak"):
        path = folder / f"{prefix}.{suffix}"
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            raise ValueError(f"missing or empty Linux release asset: {path.name}")
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        expected.append(f"{digest}  {path.name}\n")
    if manifest.read_bytes() != "".join(expected).encode("ascii"):
        raise ValueError("Linux checksum manifest differs from the four exact asset names and digests")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("tag")
    parser.add_argument("channel", choices=("stable", "nightly"))
    args = parser.parse_args()
    verify_linux_release(args.folder, args.tag, args.channel)
    print(f"Verified Linux packages: {args.tag}")
