import hashlib
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(SCRIPTS))
from package_windows import names


class WindowsReleaseTests(unittest.TestCase):
    def test_windows_names_and_bridge_gate(self):
        for tag,channel,bridge in [("v0.3.0","stable",True),("v0.3.1","stable",False),
                                   ("v0.3.0-nightly.20261231.216","nightly",False)]:
            artifacts=names(tag,channel)
            self.assertEqual(artifacts["update"],f"BMCBL-x86_64-{tag}.windows.zst")
            self.assertEqual("bridge" in artifacts,bridge)
        for tag in ("v0.3.0/other","windows-downloads-v0_3_0","v0.3.0-nightly.20261231.216"):
            with self.assertRaises(ValueError):
                names(tag,"stable")

    @unittest.skipIf(sys.platform=="win32","publisher runs on Linux")
    def test_legacy_client_cannot_pick_installer_or_zip_on_any_asset_order(self):
        for tag,channel in [("v0.3.0","stable"),("v0.4.0","stable"),("v0.3.0-nightly.20261231.216","nightly")]:
            with tempfile.TemporaryDirectory() as tmp:
                folder=Path(tmp)
                artifacts=names(tag,channel)
                for name in artifacts.values():
                    data=name.encode(); (folder/name).write_bytes(data)
                    (folder/(name+".sha256")).write_text(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
                shell='source "$1"; partition_windows_assets "$2" "$3" "$4" || exit 1; printf "%s\\n" "$companion" "${assets[@]}" "::manual" "${manual[@]}"'
                cmd=["bash","-ec",shell,"--",SCRIPTS/"windows_release_assets.sh",folder,tag,channel]
                lines=subprocess.check_output(cmd,text=True).splitlines()
                self.assertIsNone(re.search(r"\d+\.\d+\.\d+",lines[0])) # old scanner
                boundary=lines.index("::manual")
                eligible=[Path(p).name for p in lines[1:boundary] if p.lower().endswith((".exe",".msi",".zip",".7z"))]
                self.assertEqual(eligible,[artifacts["bridge"]] if "bridge" in artifacts else [])
                self.assertIn(str(folder/artifacts["portable"]),lines[boundary+1:])
                self.assertIn(str(folder/artifacts["installer"]),lines[boundary+1:])
                self.assertIn(str(folder/artifacts["update"]),lines[:boundary])
                (folder/"unexpected.zip").write_bytes(b"oops")
                self.assertNotEqual(subprocess.run(cmd,capture_output=True).returncode,0)
