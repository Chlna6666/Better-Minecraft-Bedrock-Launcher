//! Real CLI backup/restore against synthetic worlds and packs; never user data.
use bedrock_world::{CreateOptions, FlatWorldPlan, OpenOptions, World};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn files(root: &Path, skip_lock: bool) -> Vec<(PathBuf, Vec<u8>)> {
    fn visit(root: &Path, path: &Path, skip_lock: bool, result: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, skip_lock, result)
            } else {
                let relative = path.strip_prefix(root).unwrap().to_owned();
                if skip_lock && relative == Path::new("db/LOCK") {
                    continue;
                }
                result.push((relative, Sha256::digest(fs::read(&path).unwrap()).to_vec()));
            }
        }
    }
    let mut result = Vec::new();
    visit(root, root, skip_lock, &mut result);
    result.sort();
    result
}
const MANIFEST: &str = r#"{"format_version":2,"header":{"name":"Fixture","description":"synthetic","uuid":"6e994ab5-80ca-4c83-b5e1-ff35db3e158a","version":[1,0,0],"min_engine_version":[1,16,0]},"modules":[{"type":"resources","uuid":"f886a356-07b8-4701-911e-d1831d36f9e4","version":[1,0,0]}]}"#;
fn make_zip(path: &Path, other: &[(&str, &[u8])]) {
    let mut writer = ZipWriter::new(File::create(path).unwrap());
    let settings = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("manifest.json", settings).unwrap();
    writer.write_all(MANIFEST.as_bytes()).unwrap();
    for (name, data) in other {
        writer.start_file(*name, settings).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}
fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}
#[test]
fn local_asset_roundtrips() {
    let tmp = tempfile::tempdir().unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_BMCBL"));
    let exe = tmp.path().join(binary.file_name().unwrap());
    if fs::hard_link(binary, &exe).is_err() {
        fs::copy(binary, &exe).unwrap();
    }
    let data = tmp.path().join("roaming/BMCBL");
    let target = tmp
        .path()
        .join("local/Packages/Microsoft.MinecraftUWP_8wekyb3d8bbwe/LocalState/games/com.mojang");
    let world = target.join("minecraftWorlds/Fixture");
    fs::create_dir_all(world.parent().unwrap()).unwrap();
    FlatWorldPlan::parse(1, 1, "bedrock*1,stone*3")
        .unwrap()
        .create_new(&world, CreateOptions::new("Backup Fixture", 71))
        .unwrap();
    let pack = tmp.path().join("pack");
    fs::create_dir_all(pack.join("texts")).unwrap();
    fs::write(pack.join("manifest.json"), MANIFEST).unwrap();
    fs::write(pack.join("texts/en_US.lang"), "fixture.name=Synthetic\n").unwrap();
    let calls = Cell::new(0usize);
    let call = |args: &[&str], code: i32| -> Value {
        let out = Command::new(&exe)
            .current_dir(tmp.path())
            .env("APPDATA", tmp.path().join("roaming"))
            .env("LOCALAPPDATA", tmp.path().join("local"))
            .env("USERPROFILE", tmp.path().join("user"))
            .env("HOME", tmp.path().join("user"))
            .env("XDG_DATA_HOME", tmp.path().join("data"))
            .env("XDG_CONFIG_HOME", tmp.path().join("config"))
            .env("XDG_CACHE_HOME", tmp.path().join("cache"))
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let envelope: Value =
            serde_json::from_slice(if code == 0 { &out.stdout } else { &out.stderr }).unwrap();
        assert_eq!(envelope["ok"], code == 0);
        assert_eq!(envelope["schemaVersion"], 1);
        calls.set(calls.get() + 1);
        envelope[if code == 0 { "data" } else { "error" }].clone()
    };
    let original = files(&world, false);
    let payload = files(&world, true);
    let exported = tmp.path().join("world.mcworld");
    let receipt = call(
        &[
            "world",
            "export",
            text(&world),
            "--output",
            text(&exported),
            "--offline",
        ],
        0,
    );
    assert_eq!(receipt["kind"], "world");
    assert_eq!(
        receipt["sha256"],
        hex::encode(Sha256::digest(fs::read(&exported).unwrap()))
    );
    assert_eq!(receipt["files"], payload.len());
    assert_eq!(original, files(&world, false));
    call(
        &[
            "world",
            "backup",
            text(&world),
            "--output",
            text(&exported),
            "--offline",
        ],
        1,
    );
    assert_eq!(
        receipt["sha256"],
        hex::encode(Sha256::digest(fs::read(&exported).unwrap()))
    );
    let inside = world.join("inside.mcworld");
    call(
        &[
            "world",
            "backup",
            text(&world),
            "--output",
            text(&inside),
            "--offline",
        ],
        1,
    );
    assert!(!inside.exists());
    let restored = tmp.path().join("world-restored");
    call(
        &[
            "world",
            "import",
            text(&exported),
            "--destination",
            text(&restored),
            "--offline",
        ],
        2,
    );
    assert!(!restored.exists());
    call(
        &[
            "world",
            "restore",
            text(&exported),
            "--destination",
            text(&restored),
            "--offline",
            "--yes",
        ],
        0,
    );
    assert_eq!(files(&restored, true), payload);
    assert_eq!(restored.join("db/LOCK").metadata().unwrap().len(), 0);
    let block = call(
        &[
            "world",
            "block",
            text(&restored),
            "--x",
            "0",
            "--y",
            "-63",
            "--z",
            "0",
            "--offline",
        ],
        0,
    );
    assert_eq!(block["state"]["name"], "minecraft:stone");
    call(
        &[
            "world",
            "restore",
            text(&exported),
            "--destination",
            text(&restored),
            "--offline",
            "--yes",
        ],
        1,
    );
    assert_eq!(files(&restored, true), payload);

    let pack_before = files(&pack, false);
    let archive = tmp.path().join("pack.mcpack");
    assert_eq!(
        call(
            &[
                "resource",
                "backup",
                text(&pack),
                "--output",
                text(&archive),
                "--offline"
            ],
            0
        )["kind"],
        "resource-pack"
    );
    let pack_copy = tmp.path().join("pack-restored");
    call(
        &[
            "resource",
            "import",
            text(&archive),
            "--destination",
            text(&pack_copy),
            "--yes",
            "--offline",
        ],
        0,
    );
    assert_eq!(files(&pack_copy, false), pack_before);
    assert_eq!(files(&pack, false), pack_before);

    #[cfg(windows)]
    {
        let instance = data.join("versions/Alpha");
        fs::create_dir_all(&instance).unwrap();
        fs::write(instance.join("Minecraft.Windows.exe"), "inert fixture").unwrap();
        fs::write(
            instance.join("AppxManifest.xml"),
            "<Package><Identity Name=\"Demo\" Version=\"1.20.1.0\"/></Package>",
        )
        .unwrap();
        let instance_backup = tmp.path().join("instance-world.zip");
        call(
            &[
                "instance",
                "backup",
                "Alpha",
                "--kind",
                "world",
                "--folder",
                "Fixture",
                "--output",
                text(&instance_backup),
                "--offline",
            ],
            0,
        );
        call(
            &[
                "instance",
                "import",
                "Alpha",
                "--kind",
                "world",
                "--folder",
                "InstanceCopy",
                "--archive",
                text(&instance_backup),
                "--offline",
                "--yes",
            ],
            0,
        );
        assert_eq!(
            files(&target.join("minecraftWorlds/InstanceCopy"), true),
            payload
        );
        let packs = target.join("resource_packs");
        fs::create_dir_all(&packs).unwrap();
        call(
            &[
                "instance",
                "restore",
                "Alpha",
                "--kind",
                "resource-pack",
                "--folder",
                "Pack1",
                "--archive",
                text(&archive),
                "--offline",
                "--yes",
            ],
            0,
        );
        call(
            &[
                "instance",
                "restore",
                "Alpha",
                "--kind",
                "resource-pack",
                "--folder",
                "Pack2",
                "--archive",
                text(&archive),
                "--offline",
                "--yes",
            ],
            1,
        );
        assert!(!packs.join("Pack2").exists());
        assert_eq!(files(&packs.join("Pack1"), false), pack_before);
        call(
            &[
                "instance",
                "backup",
                "Alpha",
                "--kind",
                "world",
                "--folder",
                "../escape",
                "--output",
                text(&tmp.path().join("escape.zip")),
                "--offline",
            ],
            1,
        );
        let instance_pack = tmp.path().join("instance-pack.mcpack");
        call(
            &[
                "instance",
                "export",
                "Alpha",
                "--kind",
                "resource-pack",
                "--folder",
                "Pack1",
                "--output",
                text(&instance_pack),
                "--offline",
            ],
            0,
        );
    }

    // Archive corruption, traversal, aliases, case collision and source hardlink rejection.
    let malicious = tmp.path().join("traversal.zip");
    make_zip(&malicious, &[("xx/escape.txt", b"not allowed")]);
    let mut bytes = fs::read(&malicious).unwrap();
    // Same-length replacement in both local and central entries.
    let from = b"xx/escape.txt";
    let to = b"../escape.txt";
    for i in 0..=bytes.len() - from.len() {
        if &bytes[i..i + from.len()] == from {
            bytes[i..i + from.len()].copy_from_slice(to);
        }
    }
    fs::write(&malicious, bytes).unwrap();
    let rejected = tmp.path().join("rejected");
    let parent_count = fs::read_dir(tmp.path()).unwrap().count();
    call(
        &[
            "resource",
            "restore",
            text(&malicious),
            "--destination",
            text(&rejected),
            "--offline",
            "--yes",
        ],
        1,
    );
    assert!(!rejected.exists());
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), parent_count);
    assert!(!tmp.path().join("escape.txt").exists());
    let case_zip = tmp.path().join("case.zip");
    make_zip(&case_zip, &[("A/x.txt", b"x"), ("a/y.txt", b"y")]);
    call(
        &[
            "resource",
            "restore",
            text(&case_zip),
            "--destination",
            text(&rejected),
            "--offline",
            "--yes",
        ],
        1,
    );
    assert!(!rejected.exists());
    let corrupt = tmp.path().join("crc.zip");
    let marker = b"SYNTHETIC_PAYLOAD_CRC";
    make_zip(&corrupt, &[("texts/fixture.txt", marker)]);
    let mut content = fs::read(&corrupt).unwrap();
    let offset = content
        .windows(marker.len())
        .position(|w| w == marker)
        .unwrap();
    content[offset] ^= 1;
    fs::write(&corrupt, content).unwrap();
    call(
        &[
            "resource",
            "restore",
            text(&corrupt),
            "--destination",
            text(&rejected),
            "--offline",
            "--yes",
        ],
        1,
    );
    assert!(!rejected.exists());
    let external = tmp.path().join("external.txt");
    fs::write(&external, b"synthetic protected source").unwrap();
    fs::hard_link(&external, pack.join("texts/link.txt")).unwrap();
    let no_publish = tmp.path().join("link.mcpack");
    call(
        &[
            "resource",
            "export",
            text(&pack),
            "--output",
            text(&no_publish),
            "--offline",
        ],
        1,
    );
    assert!(!no_publish.exists());
    fs::remove_file(pack.join("texts/link.txt")).unwrap();
    assert_eq!(files(&pack, false), pack_before);
    assert_eq!(files(&world, false), original);
    let writer = World::open(
        &world,
        OpenOptions {
            read_only: false,
            ..Default::default()
        },
    )
    .unwrap();
    let busy = tmp.path().join("busy.mcworld");
    call(
        &[
            "world",
            "export",
            text(&world),
            "--output",
            text(&busy),
            "--offline",
        ],
        1,
    );
    assert!(!busy.exists());
    drop(writer);
    println!(
        "Passed {} real CLI local backup/restore calls; synthetic source file hashes preserved",
        calls.get()
    );
}
