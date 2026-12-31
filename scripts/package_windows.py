"""Build Windows distributions from the one release DX11 launcher. No game data."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess

import zipfile

ROOT = Path(__file__).resolve().parent.parent
STABLE = r"v[0-9]+\.[0-9]+\.[0-9]+"
NIGHTLY = STABLE + r"-nightly\.[0-9]{8}\.[0-9]+"
# Remove after the 0.3.0 migration. Old clients copy the first EXE/MSI/ZIP/7z
# asset over their launcher. Only this exact stable release gets a raw bridge.
LEGACY_BRIDGE_TAG = "v0.3.0"


def names(tag, channel):
    if channel not in ("stable", "nightly") or not re.fullmatch(
        STABLE if channel == "stable" else NIGHTLY, tag
    ):
        raise ValueError(f"invalid {channel} tag: {tag}")
    return {
        "update": f"BMCBL-x86_64-{tag}.windows.zst",
        "portable": f"BMCBL-windows-x86_64-{tag}-portable.zip",
        "installer": f"BMCBL-windows-x86_64-{tag}-setup.exe",
        **({"bridge": f"BMCBL-windows-x86_64-{tag}.exe"}
           if channel == "stable" and tag == LEGACY_BRIDGE_TAG else {}),
    }


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def compress(source, output):
    try:
        from compression import zstd  # Python >=3.14 (release CI)
    except ImportError:
        # For developers on older Python, zstd CLI produces the same contract.
        subprocess.run(["zstd", "-q", "-15", "--check", "-f", str(source), "-o", str(output)], check=True)
        with subprocess.Popen(["zstd", "-qdc", str(output)], stdout=subprocess.PIPE) as decoder:
            actual = hashlib.file_digest(decoder.stdout, "sha256").hexdigest()
            if decoder.wait() != 0:
                raise ValueError("zstd round-trip failed")
    else:
        codec = zstd.ZstdCompressor(options={
            zstd.CompressionParameter.compression_level: 15,
            zstd.CompressionParameter.checksum_flag: 1,
        })
        codec.set_pledged_input_size(source.stat().st_size)
        with source.open("rb") as src, output.open("wb") as dst:
            while block := src.read(1024 * 1024):
                dst.write(codec.compress(block))
            dst.write(codec.flush())
        with zstd.open(output, "rb") as restored:
            actual = hashlib.file_digest(restored, "sha256").hexdigest()
    if actual != sha256(source):
        raise ValueError("update does not decode to the built executable")


def package(source, dist, tag, channel, makensis):
    source = source.resolve(strict=True)
    dist = dist.resolve()
    dist.mkdir(parents=True, exist_ok=True)
    if any(dist.iterdir()):
        raise ValueError(f"use an empty Windows artifact directory: {dist}")
    artifacts = {kind: dist / name for kind, name in names(tag, channel).items()}
    compress(source, artifacts["update"])
    with zipfile.ZipFile(artifacts["portable"], "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.write(source, "BMCBL.exe")
    with zipfile.ZipFile(artifacts["portable"]) as archive, archive.open("BMCBL.exe") as exe:
        if archive.namelist() != ["BMCBL.exe"] or hashlib.file_digest(exe, "sha256").hexdigest() != sha256(source):
            raise ValueError("portable ZIP does not contain the built executable")
    switch = "/" if os.name == "nt" else "-"
    defines = {"LAUNCHER": source, "OUTPUT": artifacts["installer"], "VERSION": tag[1:],
               "CHANNEL": channel, "APP_ICON": ROOT / "assets/icons/icon.ico",
               "PRODUCT_VERSION": tag[1:].split("-")[0] + ".0"}
    subprocess.run([str(makensis), *(f"{switch}D{k}={v}" for k,v in defines.items()),
                    str(ROOT / "packaging/windows/launcher.nsi")], check=True)
    if "bridge" in artifacts:
        shutil.copyfile(source, artifacts["bridge"])
    for path in artifacts.values():
        if not path.stat().st_size:
            raise ValueError(f"empty artifact: {path}")
        path.with_name(path.name + ".sha256").write_text(
            f"{sha256(path)}  {path.name}\n", encoding="ascii", newline="\n")
    old, new = source.stat().st_size, artifacts["update"].stat().st_size
    print(f"Windows updater: {old:,} -> {new:,} bytes ({1-new/old:.1%} smaller)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--channel", choices=("stable", "nightly"), required=True)
    parser.add_argument("--makensis", default="makensis")
    args = parser.parse_args()
    package(args.binary, args.output_dir, args.tag, args.channel, args.makensis)
