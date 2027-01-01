import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from package_windows import ARCHITECTURES, compress, names, verify_architecture
from verify_windows_release import verify_windows_release


def mock_pe(machine):
    data = bytearray(512)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x80)
    data[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<HH", data, 0x84, machine, 1)
    struct.pack_into("<HHH", data, 0x94, 240, 2, 0x20B)
    return data


def mock_load_config(machine, pointer=0):
    data = mock_pe(machine) + bytearray(512)
    optional = 0x98
    section = optional + 240
    struct.pack_into("<I", data, optional + 108, 16)
    struct.pack_into("<II", data, optional + 192, 0x1040, 208)
    struct.pack_into("<III", data, section + 12, 0x1000, 512, 512)
    struct.pack_into("<I", data, 576, 208)
    struct.pack_into("<Q", data, 576 + 200, pointer)
    return data


def sidecar(path):
    data = path.read_bytes()
    path.with_name(path.name + ".sha256").write_bytes(
        f"{hashlib.sha256(data).hexdigest()}  {path.name}\n".encode("ascii")
    )


def make_assets(folder, tag, channel, swap_arm=False):
    for arch, (_, machine) in ARCHITECTURES.items():
        artifacts = {kind: folder / name for kind, name in names(tag, channel, arch).items()}
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "BMCBL.exe"
            exe.write_bytes(mock_pe(0x8664 if swap_arm and arch == "aarch64" else machine))
            compress(exe, artifacts["update"])
            with zipfile.ZipFile(artifacts["portable"], "w") as archive:
                archive.write(exe, "BMCBL.exe")
            # Real inert fixture: compile an installer of the synthetic PE,
            # then publisher statically extracts the payload. Nothing executes.
            makensis = shutil.which("makensis")
            if makensis is None and sys.platform == "win32":
                candidate = Path(os.environ.get("ProgramFiles(x86)", "C:/Program Files (x86)")) / "NSIS/makensis.exe"
                if candidate.is_file():
                    makensis = str(candidate)
            if not makensis or not shutil.which("7z"):
                raise unittest.SkipTest("NSIS and 7-Zip are needed for static setup fixtures")
            switch = "/" if sys.platform == "win32" else "-"
            defines = {"LAUNCHER": exe, "OUTPUT": artifacts["installer"], "VERSION": tag[1:],
                       "CHANNEL": channel, "ARCH": arch, "APP_ICON": SCRIPTS.parent / "assets/icons/icon.ico",
                       "PRODUCT_VERSION": tag[1:].split("-")[0] + ".0"}
            subprocess.run([makensis, *(f"{switch}D{k}={v}" for k, v in defines.items()),
                            str(SCRIPTS.parent / "packaging/windows/launcher.nsi")], check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            if "legacy" in artifacts:
                shutil.copyfile(artifacts["update"], artifacts["legacy"])
            if "bridge" in artifacts:
                shutil.copyfile(exe, artifacts["bridge"])
        for artifact in artifacts.values():
            sidecar(artifact)


class WindowsReleaseTests(unittest.TestCase):
    def test_windows_names_and_bridge_gate(self):
        for tag, channel, bridge in [("v0.3.0", "stable", True), ("v0.3.1", "stable", False),
                                      ("v0.3.0-nightly.20261231.216", "nightly", False)]:
            x64 = names(tag, channel, "x86_64")
            arm = names(tag, channel, "aarch64")
            self.assertEqual(x64["update"], f"BMCBL-x86_64-{tag}.windows.x64.zst")
            self.assertEqual(x64["legacy"], f"BMCBL-x86_64-{tag}.windows.zst")
            self.assertEqual(arm["update"], f"BMCBL-aarch64-{tag}.windows.arm64.zst")
            self.assertEqual("bridge" in x64, bridge)
            self.assertNotIn("legacy", arm)
            self.assertNotIn("bridge", arm)
        for tag in ("v0.3.0/other", "windows-downloads-v0_3_0", "v0.3.0-nightly.20261231.216"):
            with self.assertRaises(ValueError):
                names(tag, "stable")

    def test_pe_architecture_mismatch_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "BMCBL.exe"
            exe.write_bytes(mock_pe(0xAA64))
            verify_architecture(exe, "aarch64")
            with self.assertRaises(ValueError):
                verify_architecture(exe, "x86_64")
            exe.write_bytes(b"not a PE")
            with self.assertRaises(ValueError):
                verify_architecture(exe, "aarch64")

    def test_pe_structure_is_rejected_before_shipping(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "BMCBL.exe"
            for offset, value in [(0x86, 0), (0x86, 97), (0x86, 0xffff), (0x94, 111),
                                  (0x94, 4097), (0x94, 0xffff), (0x96, 0x2002), (0x96, 0), (0x98, 0x10b)]:
                invalid = mock_pe(0xAA64)
                struct.pack_into("<H", invalid, offset, value)
                exe.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    verify_architecture(exe, "aarch64")
            exe.write_bytes(mock_pe(0xAA64)[:400])
            with self.assertRaises(ValueError):
                verify_architecture(exe, "aarch64")

    def test_embedded_game_loader_rejects_wrong_machine_and_image_kind(self):
        with tempfile.TemporaryDirectory() as tmp:
            dll = Path(tmp) / "BLoader.dll"
            exe = Path(tmp) / "BLoaderCrashLogger.exe"
            for arch, (_, machine) in ARCHITECTURES.items():
                data = mock_load_config(machine)
                exe.write_bytes(data)
                verify_architecture(exe, arch)
                struct.pack_into("<H", data, 0x96, 0x2002)
                dll.write_bytes(data)
                verify_architecture(dll, arch, expected_dll=True)
                with self.assertRaises(ValueError):
                    verify_architecture(exe, arch, expected_dll=True)
                with self.assertRaises(ValueError):
                    verify_architecture(dll, arch)
                if arch == "aarch64":
                    with self.assertRaisesRegex(ValueError, "PE machine mismatch"):
                        verify_architecture(dll, "x86_64", expected_dll=True)
                    with self.assertRaisesRegex(ValueError, "PE machine mismatch"):
                        verify_architecture(exe, "x86_64")
            hybrid = mock_load_config(0x8664, 0x18001000)
            struct.pack_into("<H", hybrid, 0x96, 0x2002)
            dll.write_bytes(hybrid)
            with self.assertRaisesRegex(ValueError, "hybrid CHPE"):
                verify_architecture(dll, "x86_64", expected_dll=True)
            command = [sys.executable, str(SCRIPTS / "verify_windows_pe.py"),
                       "--arch", "x86_64", "--dll", str(dll), "--exe", str(exe)]
            self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)
            data = mock_pe(0x8664)
            exe.write_bytes(data)
            struct.pack_into("<H", data, 0x96, 0x2002)
            dll.write_bytes(data)
            self.assertEqual(subprocess.run(command, capture_output=True).returncode, 0)

    def test_pe_hybrid_indicators_and_load_config_bounds(self):
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "BMCBL.exe"
            for arch, (_, machine) in ARCHITECTURES.items():
                # Both ordinary PE64 formats still pass, including a
                # mapped load-config directory with no CHPE pointer.
                exe.write_bytes(mock_load_config(machine))
                verify_architecture(exe, arch)
                exe.write_bytes(mock_load_config(machine, 0x18001000))
                with self.assertRaisesRegex(ValueError, "hybrid CHPE"):
                    verify_architecture(exe, arch)
                # The config RVA must map to a complete 208-byte range
                # within a raw section and the underlying file.
                for offset, value in [(0x98 + 192, 0x8000),
                                      (0x98 + 240 + 16, 271),
                                      (0x98 + 240 + 20, 900)]:
                    broken = mock_load_config(machine)
                    struct.pack_into("<I", broken, offset, value)
                    exe.write_bytes(broken)
                    with self.assertRaisesRegex(ValueError, "load-config"):
                        verify_architecture(exe, arch)
                exe.write_bytes(mock_load_config(machine)[:783])
                with self.assertRaisesRegex(ValueError, "load-config"):
                    verify_architecture(exe, arch)
                # A shorter legacy config has no pointer field. Ignore
                # bytes beyond its declared size, as the updater does.
                legacy = mock_load_config(machine, 0x18001000)
                struct.pack_into("<I", legacy, 576, 200)
                exe.write_bytes(legacy)
                verify_architecture(exe, arch)
            for hybrid_machine in (0xA641, 0xA64E):
                exe.write_bytes(mock_pe(hybrid_machine))
                with self.assertRaisesRegex(ValueError, "hybrid ARM64"):
                    verify_architecture(exe, "aarch64")

    def test_disabled_legacy_alias_rejected_by_publisher(self):
        bash = shutil.which("bash")
        if sys.platform == "win32":
            git_bash = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/bin/bash.exe"
            bash = str(git_bash) if git_bash.is_file() else None
        if not bash:
            self.skipTest("publisher requires Bash")
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "artifacts"
            folder.mkdir()
            scripts = Path(tmp) / "scripts"
            scripts.mkdir()
            for name in ("package_windows.py", "verify_windows_release.py", "windows_release_assets.sh"):
                shutil.copyfile(SCRIPTS / name, scripts / name)
            package = scripts / "package_windows.py"
            package.write_text(package.read_text().replace("LEGACY_X64_UPDATE_ALIAS = True", "LEGACY_X64_UPDATE_ALIAS = False"))
            with patch("package_windows.LEGACY_X64_UPDATE_ALIAS", False):
                self.assertNotIn("legacy", names("v0.3.1", "stable"))
                make_assets(folder, "v0.3.1", "stable")
            shell = 'source "$1"; partition_windows_assets "$2" "$3" "$4"'
            cmd = [bash, "-ec", shell, "--", (scripts / "windows_release_assets.sh").as_posix(),
                   folder.as_posix(), "v0.3.1", "stable"]
            env = dict(os.environ, BMCBL_RELEASE_PYTHON=Path(sys.executable).as_posix())
            self.assertEqual(subprocess.run(cmd, capture_output=True, env=env).returncode, 0)
            legacy = folder / "BMCBL-x86_64-v0.3.1.windows.zst"
            shutil.copyfile(folder / names("v0.3.1", "stable")["update"], legacy)
            sidecar(legacy)
            rejected = subprocess.run(cmd, capture_output=True, env=env)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn(b"Unexpected disabled x64 compatibility alias", rejected.stderr)

    def test_sidecars_and_wrong_architecture_rejected_even_when_rehashed(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            make_assets(folder, "v0.3.1", "stable", swap_arm=True)
            with self.assertRaisesRegex(ValueError, "PE machine mismatch"):
                verify_windows_release(folder, "v0.3.1", "stable")
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            make_assets(folder, "v0.3.1", "stable")
            verify_windows_release(folder, "v0.3.1", "stable")
            x64_installer = folder / names("v0.3.1", "stable")["installer"]
            arm_installer = folder / names("v0.3.1", "stable", "aarch64")["installer"]
            arm_contents = arm_installer.read_bytes()
            shutil.copyfile(x64_installer, arm_installer)
            sidecar(arm_installer)
            with self.assertRaisesRegex(ValueError, "installer does not contain"):
                verify_windows_release(folder, "v0.3.1", "stable")
            arm_installer.write_bytes(arm_contents)
            sidecar(arm_installer)
            legacy = folder / names("v0.3.1", "stable")["legacy"]
            legacy.write_bytes(b"not identical")
            sidecar(legacy)
            with self.assertRaisesRegex(ValueError, "alias mismatch"):
                verify_windows_release(folder, "v0.3.1", "stable")
            legacy.with_name(legacy.name + ".sha256").write_bytes(b"fake  wrong-name\n")
            with self.assertRaisesRegex(ValueError, "sidecar"):
                verify_windows_release(folder, "v0.3.1", "stable")

    def test_legacy_client_cannot_pick_installer_or_zip_on_any_asset_order(self):
        bash = shutil.which("bash")
        if sys.platform == "win32":
            git_bash = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/bin/bash.exe"
            bash = str(git_bash) if git_bash.is_file() else None
        if not bash:
            self.skipTest("publisher requires Bash")
        for tag, channel in [("v0.3.0", "stable"), ("v0.4.0", "stable"),
                             ("v0.3.0-nightly.20261231.216", "nightly")]:
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp)
                make_assets(folder, tag, channel)
                shell = 'source "$1"; partition_windows_assets "$2" "$3" "$4" || exit 1; printf "%s\\n" "$companion" "${assets[@]}" "::manual" "${manual[@]}"'
                cmd = [bash, "-ec", shell, "--", (SCRIPTS / "windows_release_assets.sh").as_posix(), folder.as_posix(), tag, channel]
                env = dict(os.environ, BMCBL_RELEASE_PYTHON=Path(sys.executable).as_posix())
                lines = subprocess.check_output(cmd, text=True, env=env).splitlines()
                self.assertIsNone(re.search(r"\d+\.\d+\.\d+", lines[0]))
                boundary = lines.index("::manual")
                primary = {Path(p).name for p in lines[1:boundary]}
                manual = {Path(p).name for p in lines[boundary+1:]}
                eligible = [p for p in primary if p.lower().endswith((".exe", ".msi", ".zip", ".7z"))]
                x64 = names(tag, channel)
                self.assertEqual(eligible, [x64["bridge"]] if "bridge" in x64 else [])
                for arch in ARCHITECTURES:
                    artifacts = names(tag, channel, arch)
                    self.assertIn(artifacts["portable"], manual)
                    self.assertIn(artifacts["installer"], manual)
                    self.assertIn(artifacts["update"], primary)
                (folder / "unexpected.zip").write_bytes(b"oops")
                self.assertNotEqual(subprocess.run(cmd, capture_output=True, env=env).returncode, 0)


if __name__ == "__main__":
    unittest.main()
