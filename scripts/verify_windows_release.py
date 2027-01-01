"""Fail closed on incomplete, mismatched or cross-architecture release artifacts."""
import argparse
import hashlib
from pathlib import Path
import tempfile
import zipfile

from package_windows import ARCHITECTURES, LEGACY_X64_UPDATE_ALIAS, decode_update, names, sha256, verify_architecture, verify_installer_payload


def verify_sidecar(path):
    if not path.is_file() or not path.stat().st_size:
        raise ValueError(f"missing or empty release asset: {path}")
    checksum = path.with_name(path.name + ".sha256")
    expected = f"{sha256(path)}  {path.name}\n"
    if checksum.read_bytes() != expected.encode("ascii"):
        raise ValueError(f"invalid release sidecar: {checksum}")


def verify_windows_release(folder, tag, channel):
    if not LEGACY_X64_UPDATE_ALIAS:
        alias = folder / f"BMCBL-x86_64-{tag}.windows.zst"
        if alias.exists() or alias.with_name(alias.name + ".sha256").exists():
            raise ValueError(f"Unexpected disabled x64 compatibility alias: {alias.name}")
    for architecture in ARCHITECTURES:
        artifacts = {kind: folder / name for kind, name in names(tag, channel, architecture).items()}
        for path in artifacts.values():
            verify_sidecar(path)
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "BMCBL.exe"
            decode_update(artifacts["update"], exe)
            verify_architecture(exe, architecture)
            digest = sha256(exe)
            with zipfile.ZipFile(artifacts["portable"]) as archive, archive.open("BMCBL.exe") as portable:
                if archive.namelist() != ["BMCBL.exe"] or hashlib.file_digest(portable, "sha256").hexdigest() != digest:
                    raise ValueError(f"portable payload mismatch: {artifacts['portable']}")
            verify_installer_payload(artifacts["installer"], exe)
            if "bridge" in artifacts and sha256(artifacts["bridge"]) != digest:
                raise ValueError("legacy raw executable mismatch")
        if "legacy" in artifacts and sha256(artifacts["legacy"]) != sha256(artifacts["update"]):
            raise ValueError("legacy x64 update alias mismatch")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("tag")
    parser.add_argument("channel", choices=("stable", "nightly"))
    args = parser.parse_args()
    verify_windows_release(args.folder, args.tag, args.channel)
    print('1' if LEGACY_X64_UPDATE_ALIAS else '0')
