"""Black-box tests for the actual launcher executable. No GUI, game, network, or real profile."""
import argparse
import hashlib
import json
import tomllib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile


def main(binary):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="bmcbl-cli-") as tmp:
        tmp = Path(tmp)
        exe = tmp / binary.name
        try:
            os.link(binary, exe)
        except OSError:
            shutil.copy2(binary, exe)
        env = os.environ.copy()
        env.update(APPDATA=str(tmp / "roaming"), LOCALAPPDATA=str(tmp / "local"),
                   XDG_DATA_HOME=str(tmp / "data"), XDG_CACHE_HOME=str(tmp / "cache"),
                   XDG_CONFIG_HOME=str(tmp / "config"), XDG_STATE_HOME=str(tmp / "state"),
                   USERPROFILE=str(tmp / "home"), HOME=str(tmp / "home"))
        data = tmp / ("roaming/BMCBL" if os.name == "nt" else "data/bmcbl")
        count = 0

        def call(*args, code=0, machine=True):
            nonlocal count
            proc = subprocess.run([str(exe), *args], cwd=tmp, env=env, stdin=subprocess.DEVNULL,
                                  capture_output=True, encoding="utf-8", timeout=35)
            assert proc.returncode == code, (args, proc.returncode, proc.stdout, proc.stderr)
            count += 1
            if not machine:
                return proc.stdout
            out = json.loads(proc.stderr if code else proc.stdout)
            assert out["schemaVersion"] == 1 and out["ok"] == (not code), (args, out)
            return out.get("data", out.get("error"))

        assert "resource" in call("--help", machine=False)
        assert "launch" in call("play", "--help", machine=False)
        for verb in ("info", "chunks", "chunk", "block", "blocks", "entities", "export", "restore"):
            assert "--offline" in call("world", verb, "--help", machine=False)
        for group, verbs in (("resource", ("export", "restore")), ("instance", ("backup", "restore"))):
            for verb in verbs:
                assert "--offline" in call(group, verb, "--help", machine=False)
        assert call("instance", "list", "--json") == []
        assert call("plugin", "list", "--json") == []
        assert call("diagnostics", "list", "--json") == []
        api = tomllib.loads((Path(__file__).resolve().parents[2] / "crates/bmcbl-plugin-api/Cargo.toml").read_text())["package"]["version"]
        package = tmp / "fixture.bmcblx"
        manifest = f'schema_version=1\nid="fixture"\nname="CLI fixture"\nversion="1.0.0"\napi_version="{api}"\nentry="plugin.wasm"\ncapabilities=[]\n'
        with zipfile.ZipFile(package, "w") as archive:
            archive.writestr("plugin.toml", manifest)
        inspected = call("plugin", "inspect", str(package), "--json")
        assert inspected["id"] == "fixture" and inspected["sha256"] == hashlib.sha256(package.read_bytes()).hexdigest()
        call("diagnostics", "show", "not-a-report", "--json", code=1)
        for name in ("Alpha", "Beta"):
            d = data / "versions" / name
            d.mkdir(parents=True)
            # Synthetic inert metadata: no executable code, accounts or actual game files.
            (d / "Minecraft.Windows.exe").write_bytes(b"fixture-not-executable")
            (d / "AppxManifest.xml").write_text('<Package><Identity Name="Demo" Version="1.20.1.0" /></Package>')
        assert len(call("instance", "list", "--json")) == 2
        call("instance", "show", "1.20.1.0", "--json", code=1)
        alpha = data / "versions/Alpha"
        assert call("instance", "show", str(alpha), "--json")["folder"] == "Alpha"
        assert Path(call("instance", "path", "Alpha", "--json")).resolve() == alpha.resolve()
        assert call("instance", "stats", "Alpha", "--json")["sessions"] == 0
        assert call("instance", "assets", "Alpha", "worlds", "--json") == []
        settings = ("instance", "settings", "Alpha")
        assert len(call(*settings, "list", "--json")) >= 7
        assert call(*settings, "get", "editor_mode", "--json")["value"] is False
        path = alpha / "config/BMCBL/config.json"
        assert not path.exists()
        path.parent.mkdir(parents=True)
        path.write_text('{"other":{"preserve":111}}')
        assert call(*settings, "set", "editor_mode", "true", "--json")["value"] is True
        assert call("instance", "settings", "Beta", "get", "editor_mode", "--json")["value"] is False
        assert call(*settings, "reset", "editor_mode", "--json")["value"] is False
        before = path.read_bytes()
        call(*settings, "set", "reduce_pixels", "-9", "--json", code=2)
        call(*settings, "set", "editor_mode", "on", "--json", code=1)
        call(*settings, "set", "unknown", "true", "--json", code=1)
        assert path.read_bytes() == before and json.loads(before)["other"] == {"preserve": 111}
        opts = tmp / "local/Packages/Microsoft.MinecraftUWP_8wekyb3d8bbwe/LocalState/games/com.mojang/minecraftpe/options.txt"
        if os.name == "nt":
            opts.parent.mkdir(parents=True)
            opts.write_bytes(b"gfx_vsync:1\r\nfuture_fixture:abc\r\n")
            assert call("instance", "options", "Alpha", "get", "gfx_vsync", "--json")["value"] == "1"
            call("instance", "options", "Alpha", "set", "gfx_vsync", "0", "--json")
            assert opts.read_bytes() == b"gfx_vsync:0\r\nfuture_fixture:abc\r\n"
        pack = tmp / "fixture.mcpack"
        with zipfile.ZipFile(pack, "w") as z:
            z.writestr("manifest.json", json.dumps({
                "format_version": 2, "header": {"name":"Fixture", "description":"fixture",
                "uuid":"6e994ab5-80ca-4c83-b5e1-ff35db3e158a","version":[1,0,0],"min_engine_version":[1,16,0]},
                "modules":[{"type":"resources","uuid":"f886a356-07b8-4701-911e-d1831d36f9e4","version":[1,0,0]}]}))
        assert call("resource", "inspect", str(pack), "--json")["valid"]
        if os.name == "nt":
            call("resource", "install", str(pack), "--instance", "Alpha", "--json")
            call("resource", "install", str(pack), "--instance", "Alpha", "--json", code=1)
            assert len(call("instance", "assets", "Alpha", "resource-packs", "--json")) == 1
        call("resource", "files", "0", "--json", code=1)
        for op in ("show", "install", "launch"):
            assert call("game", "store", op, "--dry-run", "--json")["dryRun"]
        assert "--download-directory" in call("game", "store", "download", "--directory", str(tmp / "output"),
                                             "--dry-run", "--json")["args"]
        call("instance", "remove", "Beta", "--json", code=2)
        assert (data / "versions/Beta").exists()
        call("instance", "rename", "Beta", "Gamma", "--json")
        call("instance", "remove", "Gamma", "--yes", "--json")
        assert not (data / "versions/Gamma").exists()
        print(f"Passed {count} CLI process invocations (isolated, offline, no game launched).")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    main(parser.parse_args().binary)
