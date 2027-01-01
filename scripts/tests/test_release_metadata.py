import hashlib
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from verify_release_metadata import verify_metadata
from verify_linux_release import verify_linux_release


class ReleaseMetadataTests(unittest.TestCase):
    def test_matching_channel_version_and_tag(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "Cargo.toml"
            manifest.write_text('[package]\nname = "bmcbl"\nversion = "0.3.1"\n', encoding="utf-8")
            verify_metadata(manifest, "v0.3.1", "0.3.1", "stable")
            verify_metadata(manifest, "v0.3.1-nightly.20270101.218", "0.3.1-nightly.20270101.218", "nightly")
            for tag, version, channel in [
                ("v0.3.0", "0.3.0", "stable"), ("v0.3.1", "0.3.2", "stable"),
                ("v0.3.1-nightly.20270101.218", "0.3.1-nightly.20270101.218", "stable"),
                ("v0.3.1", "0.3.1", "nightly"), ("v0.3.10-nightly.20270101.218", "0.3.10-nightly.20270101.218", "nightly"),
            ]:
                with self.assertRaises(ValueError):
                    verify_metadata(manifest, tag, version, channel)

    def test_linux_portable_manifest_missing_mismatch_and_wrong_names(self):
        for tag, channel in [("v0.3.1", "stable"), ("v0.3.1-nightly.20270101.218", "nightly")]:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                prefix = f"BMCBL-linux-x86_64-{tag}"
                paths = [root / f"{prefix}.{ext}" for ext in ("deb", "rpm", "AppImage", "flatpak")]
                lines = []
                for path in paths:
                    data = path.name.encode("ascii")
                    path.write_bytes(data)
                    lines.append(f"{hashlib.sha256(data).hexdigest()}  {path.name}\n")
                manifest = root / f"{prefix}.sha256"
                manifest.write_bytes("".join(lines).encode("ascii"))
                verify_linux_release(root, tag, channel)
                manifest.write_bytes("".join(lines).replace(prefix, "/runner/temp/" + prefix).encode("ascii"))
                with self.assertRaisesRegex(ValueError, "manifest differs"):
                    verify_linux_release(root, tag, channel)
                manifest.write_bytes("".join(lines).encode("ascii"))
                paths[0].write_bytes(b"different")
                with self.assertRaisesRegex(ValueError, "manifest differs"):
                    verify_linux_release(root, tag, channel)
                paths[0].unlink()
                with self.assertRaisesRegex(ValueError, "missing or empty"):
                    verify_linux_release(root, tag, channel)


if __name__ == "__main__":
    unittest.main()
