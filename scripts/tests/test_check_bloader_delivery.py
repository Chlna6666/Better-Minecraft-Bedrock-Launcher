"""The remote BLoader release gate runs without compiling or downloading BLoader."""

import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "check_bloader_delivery.py"
SPEC = importlib.util.spec_from_file_location("check_bloader_delivery", SCRIPT)
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


class RemoteDeliveryGate(unittest.TestCase):
    def test_source_rejects_legacy_binary_and_embed_reference(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "src").mkdir()
            (root / "build.rs").write_text("fn main() {}", encoding="utf-8")
            CHECKER.check_source(root)

            (root / "assets/bin").mkdir(parents=True)
            binary = root / "assets/bin/BLoaderCrashLogger.exe"
            binary.write_bytes(b"not a real executable")
            with self.assertRaisesRegex(ValueError, "obsolete embedded BLoader input"):
                CHECKER.check_source(root)
            binary.unlink()
            (root / "src/embed.rs").write_text(
                'const _: &str = env!("BMCBL_BLOADER_VERSION");', encoding="utf-8"
            )
            with self.assertRaisesRegex(ValueError, "obsolete embedded BLoader reference"):
                CHECKER.check_source(root)

    def test_build_report_requires_remote_and_zero_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            report = out / "resource_size_report.json"
            def log():
                return io.StringIO("\n".join(map(json.dumps, [
                    {"reason": "build-script-executed", "package_id": "bmcbl", "out_dir": str(out)},
                    {
                        "reason": "compiler-artifact",
                        "package_id": "bmcbl",
                        "target": {"name": "bmcbl", "kind": ["lib"]},
                    },
                ])))
            base = {
                "delivery": "remote", "source_bytes": 0,
                "embedded_bytes": 0, "compressed_saved_bytes": 0,
            }
            report.write_text(json.dumps({"bloader": base}), encoding="utf-8")
            CHECKER.check_build(log())
            for change in (
                {"delivery": "embedded"}, {"embedded_bytes": 1},
                {"source_bytes": 1}, {"compressed_saved_bytes": 1},
            ):
                report.write_text(json.dumps({"bloader": base | change}), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "zero embedded/source bytes"):
                    CHECKER.check_build(log())
            with self.assertRaisesRegex(ValueError, "exactly one BMCBL library"):
                CHECKER.check_build(io.StringIO(""))


if __name__ == "__main__":
    unittest.main()
