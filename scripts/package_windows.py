"""Build Windows distributions from the one release DX11 launcher. No game data."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import tempfile
import subprocess

import zipfile

ROOT = Path(__file__).resolve().parent.parent
STABLE = r"v[0-9]+\.[0-9]+\.[0-9]+"
NIGHTLY = STABLE + r"-nightly\.[0-9]{8}\.[0-9]+"
# Remove after the 0.3.0 migration. Old clients copy the first EXE/MSI/ZIP/7z
# asset over their launcher. Only this exact stable release gets a raw bridge.
LEGACY_BRIDGE_TAG = "v0.3.0"
# Compatibility alias for v0.3.0's exact-name updater. Keep until old clients
# have migrated: a client may skip the first release with the new name.
LEGACY_X64_UPDATE_ALIAS = True
ARCHITECTURES = {"x86_64": ("x64", 0x8664), "aarch64": ("arm64", 0xAA64)}


def names(tag, channel, architecture="x86_64"):
    if channel not in ("stable", "nightly") or not re.fullmatch(
        STABLE if channel == "stable" else NIGHTLY, tag
    ):
        raise ValueError(f"invalid {channel} tag: {tag}")
    if architecture not in ARCHITECTURES:
        raise ValueError(f"unsupported Windows architecture: {architecture}")
    suffix, _ = ARCHITECTURES[architecture]
    return {
        "update": f"BMCBL-{architecture}-{tag}.windows.{suffix}.zst",
        "portable": f"BMCBL-windows-{architecture}-{tag}-portable.zip",
        "installer": f"BMCBL-windows-{architecture}-{tag}-setup.exe",
        **({"legacy": f"BMCBL-x86_64-{tag}.windows.zst"}
           if architecture == "x86_64" and LEGACY_X64_UPDATE_ALIAS else {}),
        **({"bridge": f"BMCBL-windows-x86_64-{tag}.exe"}
           if architecture == "x86_64" and channel == "stable" and tag == LEGACY_BRIDGE_TAG else {}),
    }


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def pe_machine(path, *, expected_dll=False):
    """Match the bounded PE64 checks in src/utils/windows_pe.rs.

    Reject known hybrid indicators. This is not an exhaustive ARM64X decoder
    or proof that an executable can run on the selected operating system.
    """
    with path.open("rb") as executable:
        length = os.fstat(executable.fileno()).st_size
        dos = executable.read(64)
        if len(dos) != 64 or dos[:2] != b"MZ":
            raise ValueError(f"not a DOS/PE executable: {path}")
        offset, = struct.unpack_from("<I", dos, 60)
        if offset < 64 or offset + 24 > length:
            raise ValueError(f"invalid PE header offset: {path}")
        executable.seek(offset)
        header = executable.read(24)
        if len(header) != 24 or header[:4] != b"PE\0\0":
            raise ValueError(f"invalid PE signature: {path}")
        machine, sections = struct.unpack_from("<HH", header, 4)
        optional_size, characteristics = struct.unpack_from("<HH", header, 20)
        section_end = offset + 24 + optional_size + sections * 40
        if (not 1 <= sections <= 96 or not 112 <= optional_size <= 4096
                or section_end > length or not characteristics & 2
                or bool(characteristics & 0x2000) != expected_dll):
            raise ValueError(f"not a structurally valid 64-bit {'DLL' if expected_dll else 'executable'}: {path}")
        optional = executable.read(optional_size)
        if len(optional) != optional_size or struct.unpack_from("<H", optional)[0] != 0x20B:
            raise ValueError(f"not a structurally valid 64-bit {'DLL' if expected_dll else 'executable'}: {path}")
        if machine in (0xA641, 0xA64E):
            raise ValueError(f"hybrid ARM64EC/ARM64X executable is not a native release: {path}")
        # ARM64EC/ARM64X images can have an AMD64/ARM64 COFF machine.
        # Map the load-config directory RVA through the raw section table,
        # reading CHPEMetadataPointer only if both lengths cover it.
        if optional_size >= 200 and struct.unpack_from("<I", optional, 108)[0] > 10:
            rva, directory_size = struct.unpack_from("<II", optional, 192)
            if rva and directory_size >= 208:
                config_offset = None
                for _ in range(sections):
                    section = executable.read(40)
                    if len(section) != 40:
                        raise ValueError(f"truncated PE section table: {path}")
                    virtual_address, raw_size, raw_start = struct.unpack_from("<III", section, 12)
                    delta = rva - virtual_address
                    if (delta >= 0 and delta + 208 <= raw_size
                            and raw_start + delta + 208 <= length):
                        config_offset = raw_start + delta
                if config_offset is None:
                    raise ValueError(f"invalid PE load-config directory: {path}")
                executable.seek(config_offset)
                config_size = executable.read(4)
                if len(config_size) != 4:
                    raise ValueError(f"truncated PE load-config directory: {path}")
                if struct.unpack("<I", config_size)[0] >= 208:
                    executable.seek(config_offset + 200)
                    pointer = executable.read(8)
                    if len(pointer) != 8:
                        raise ValueError(f"truncated PE CHPE metadata pointer: {path}")
                    if struct.unpack("<Q", pointer)[0]:
                        raise ValueError(f"hybrid CHPE metadata is not a native release: {path}")
        return machine


def verify_architecture(path, architecture, *, expected_dll=False):
    actual = pe_machine(path, expected_dll=expected_dll)
    expected = ARCHITECTURES[architecture][1]
    if actual != expected:
        raise ValueError(f"PE machine mismatch: {path}: {actual:#06x}, expected {expected:#06x}")


def decode_update(source, destination):
    try:
        from compression import zstd
    except ImportError:
        try:
            import zstandard
        except ImportError:
            with destination.open("wb") as dst:
                subprocess.run(["zstd", "-qdc", str(source)], stdout=dst, check=True)
        else:
            with source.open("rb") as src, destination.open("wb") as dst:
                with zstandard.ZstdDecompressor().stream_reader(src) as restored:
                    shutil.copyfileobj(restored, dst, length=1024 * 1024)
    else:
        with zstd.open(source, "rb") as src, destination.open("wb") as dst:
            shutil.copyfileobj(src, dst, length=1024 * 1024)


def compress(source, output):
    try:
        from compression import zstd  # Python >=3.14 (release CI)
    except ImportError:
        # Older Python can use zstandard or the zstd CLI with the same format.
        try:
            import zstandard
        except ImportError:
            subprocess.run(["zstd", "-q", "-15", "--check", "-f", str(source), "-o", str(output)], check=True)
        else:
            with source.open("rb") as src, output.open("wb") as dst:
                zstandard.ZstdCompressor(level=15, write_checksum=True, write_content_size=True).copy_stream(src, dst, size=source.stat().st_size)
        with tempfile.TemporaryDirectory() as tmp:
            restored = Path(tmp) / "restored.exe"
            decode_update(output, restored)
            actual = sha256(restored)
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


def verify_installer_payload(path, source, sevenzip="7z"):
    # NSIS uses an x86 stub; the architecture that matters is the packaged EXE.
    # Read the embedded file without executing the installer or launcher.
    with tempfile.TemporaryFile() as stderr:
        with subprocess.Popen([str(sevenzip), "x", "-tNsis", "-so", str(path), "BMCBL.exe"],
                              stdout=subprocess.PIPE, stderr=stderr) as extractor:
            actual = hashlib.file_digest(extractor.stdout, "sha256").hexdigest()
            if extractor.wait() != 0:
                stderr.seek(0)
                raise ValueError(f"cannot extract NSIS installer payload: {stderr.read().decode(errors='replace')}")
    if actual != sha256(source):
        raise ValueError("installer does not contain the built executable")


def package(source, dist, tag, channel, makensis, architecture="x86_64", sevenzip="7z"):
    source = source.resolve(strict=True)
    verify_architecture(source, architecture)
    dist = dist.resolve()
    dist.mkdir(parents=True, exist_ok=True)
    if any(dist.iterdir()):
        raise ValueError(f"use an empty Windows artifact directory: {dist}")
    artifacts = {kind: dist / name for kind, name in names(tag, channel, architecture).items()}
    compress(source, artifacts["update"])
    if "legacy" in artifacts:
        shutil.copyfile(artifacts["update"], artifacts["legacy"])
    with zipfile.ZipFile(artifacts["portable"], "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.write(source, "BMCBL.exe")
    with zipfile.ZipFile(artifacts["portable"]) as archive, archive.open("BMCBL.exe") as exe:
        if archive.namelist() != ["BMCBL.exe"] or hashlib.file_digest(exe, "sha256").hexdigest() != sha256(source):
            raise ValueError("portable ZIP does not contain the built executable")
    switch = "/" if os.name == "nt" else "-"
    defines = {"LAUNCHER": source, "OUTPUT": artifacts["installer"], "VERSION": tag[1:],
               "CHANNEL": channel, "ARCH": architecture, "APP_ICON": ROOT / "assets/icons/icon.ico",
               "PRODUCT_VERSION": tag[1:].split("-")[0] + ".0"}
    subprocess.run([str(makensis), *(f"{switch}D{k}={v}" for k,v in defines.items()),
                    str(ROOT / "packaging/windows/launcher.nsi")], check=True)
    verify_installer_payload(artifacts["installer"], source, sevenzip)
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
    parser.add_argument("--arch", choices=ARCHITECTURES, default="x86_64")
    parser.add_argument("--7zip", dest="sevenzip", default="7z")
    args = parser.parse_args()
    package(args.binary, args.output_dir, args.tag, args.channel, args.makensis, args.arch, args.sevenzip)
