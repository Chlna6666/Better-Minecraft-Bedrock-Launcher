//! CLI integration against a synthetic Bedrock snapshot (never a user's world).
use bedrock_world::chunk::{LegacySubChunkBuilder, LegacySubChunkEncoding};
use bedrock_world::nbt::NbtTag;
use bedrock_world::scan::encode_consecutive_roots;
use bedrock_world::{
    ChunkKey, ChunkPos, ChunkRecordTag, CreateOptions, Dimension, FlatWorldPlan, OpenOptions, World,
};
use indexmap::IndexMap;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn hashes(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    fn visit(base: &Path, dir: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, files)
            } else {
                files.push((
                    path.strip_prefix(base).unwrap().to_owned(),
                    Sha256::digest(fs::read(&path).unwrap()).to_vec(),
                ))
            }
        }
    }
    visit(dir, dir, &mut files);
    files.sort();
    files
}
#[test]
fn offline_world_contract() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("world");
    FlatWorldPlan::parse(2, 2, "bedrock*1,stone*3")
        .unwrap()
        .create_new(&root, CreateOptions::new("CLI Fixture", 42))
        .unwrap();
    {
        let world = World::open(
            &root,
            OpenOptions {
                read_only: false,
                ..Default::default()
            },
        )
        .unwrap();
        let mut tx = world.transaction();
        let pos = ChunkPos {
            x: -1,
            z: -1,
            dimension: Dimension::Nether,
        };
        tx.put_raw(&ChunkKey::new(pos, ChunkRecordTag::Version), vec![10u8]);
        let mut legacy =
            LegacySubChunkBuilder::zeroed(0, LegacySubChunkEncoding::WithoutLightArrays).unwrap();
        legacy.set_block(15, 1, 15, 3, 2).unwrap();
        tx.put_raw(
            &ChunkKey::subchunk(pos, 0),
            legacy.build().unwrap().into_raw(),
        );
        let sign = NbtTag::Compound(IndexMap::from([
            ("id".into(), NbtTag::String("Sign".into())),
            ("x".into(), NbtTag::Int(-1)),
            ("y".into(), NbtTag::Int(1)),
            ("z".into(), NbtTag::Int(-1)),
            ("Text".into(), NbtTag::String("Synthetic hello".into())),
        ]));
        tx.put_raw(
            &ChunkKey::new(pos, ChunkRecordTag::BlockEntity),
            encode_consecutive_roots(&[sign]).unwrap(),
        );
        let actor = NbtTag::Compound(IndexMap::from([
            ("identifier".into(), NbtTag::String("minecraft:pig".into())),
            (
                "Pos".into(),
                NbtTag::List(vec![
                    NbtTag::Float(-1.0),
                    NbtTag::Float(2.0),
                    NbtTag::Float(-1.0),
                ]),
            ),
            ("UniqueID".into(), NbtTag::Long(123)),
        ]));
        tx.put_raw(
            &ChunkKey::new(pos, ChunkRecordTag::Entity),
            encode_consecutive_roots(&[actor]).unwrap(),
        );
        let modern_actor = NbtTag::Compound(IndexMap::from([
            ("identifier".into(), NbtTag::String("minecraft:cow".into())),
            ("UniqueID".into(), NbtTag::Long(456)),
            (
                "Pos".into(),
                NbtTag::List(vec![
                    NbtTag::Float(0.0),
                    NbtTag::Float(0.0),
                    NbtTag::Float(0.0),
                ]),
            ),
        ]));
        tx.put_actor(
            pos,
            bedrock_world::ActorUid::from_unique_id(456),
            bedrock_world::nbt::serialize_root(&modern_actor)
                .unwrap()
                .into(),
        )
        .unwrap();
        tx.commit().unwrap();
        world.storage().flush().unwrap();
    }
    let before = hashes(&root);
    let exe_path = Path::new(env!("CARGO_BIN_EXE_BMCBL"));
    let exe = temp.path().join(exe_path.file_name().unwrap());
    if fs::hard_link(exe_path, &exe).is_err() {
        fs::copy(exe_path, &exe).unwrap();
    }
    let calls = std::cell::Cell::new(0usize);
    let call_at = |source: &Path, verb: &str, args: &[&str], expected: i32| -> Value {
        let out = Command::new(&exe)
            .current_dir(temp.path())
            .env("APPDATA", temp.path().join("roaming"))
            .env("LOCALAPPDATA", temp.path().join("local"))
            .env("USERPROFILE", temp.path().join("user"))
            .env("HOME", temp.path().join("user"))
            .env("XDG_DATA_HOME", temp.path().join("data"))
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env("XDG_CACHE_HOME", temp.path().join("cache"))
            .env("XDG_STATE_HOME", temp.path().join("state"))
            .args(["world", verb])
            .arg(source)
            .args(["--offline", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected),
            "{verb} {args:?}\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let wire: Value = serde_json::from_slice(if expected == 0 {
            &out.stdout
        } else {
            &out.stderr
        })
        .unwrap();
        assert_eq!(wire["schemaVersion"], 1);
        assert_eq!(wire["ok"], expected == 0);
        calls.set(calls.get() + 1);
        wire[if expected == 0 { "data" } else { "error" }].clone()
    };
    let call = |verb: &str, args: &[&str], expected: i32| call_at(&root, verb, args, expected);
    let missing_ack = Command::new(&exe)
        .args(["world", "info"])
        .arg(&root)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(missing_ack.status.code(), Some(2));
    calls.set(calls.get() + 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&missing_ack.stderr).unwrap()["error"]["kind"],
        "usage"
    );
    let info = call("info", &[], 0);
    assert_eq!(info, call_at(&root.join("level.dat"), "info", &[], 0));
    let invalid = temp.path().join("invalid");
    fs::create_dir_all(invalid.join("db")).unwrap();
    fs::copy(root.join("level.dat"), invalid.join("level.dat")).unwrap();
    fs::write(invalid.join("db/LOCK"), []).unwrap();
    fs::write(invalid.join("db/CURRENT"), "../anything").unwrap();
    let error = call_at(&invalid, "info", &[], 1);
    assert!(error["message"].as_str().unwrap().contains("CURRENT"));
    assert_eq!(info["metadata"]["LevelName"], "CLI Fixture");
    assert_eq!(info["readOnly"], true);
    assert!(info["metadata"].get("RandomSeed").is_none());
    let bounds = [
        "--min-x", "-1", "--min-z", "-1", "--max-x", "0", "--max-z", "0",
    ];
    let mut paged = bounds.to_vec();
    paged.extend(["--limit", "2"]);
    let first = call("chunks", &paged, 0);
    assert_eq!(first["total"], 4);
    assert_eq!(first["nextOffset"], 2);
    assert_eq!(first["items"][0]["dimension"], 0);
    paged.extend(["--offset", "2"]);
    assert!(call("chunks", &paged, 0)["nextOffset"].is_null());
    let mut nether = bounds.to_vec();
    nether.extend(["--dimension", "1"]);
    assert_eq!(call("chunks", &nether, 0)["total"], 1);
    let chunk = call("chunk", &["--x", "-1", "--z", "-1", "--dimension", "1"], 0);
    assert!(
        chunk["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["tag"] == "SubChunkPrefix")
    );
    let modern = call("block", &["--x", "-1", "--y", "-63", "--z", "-1"], 0);
    assert_eq!(modern["state"]["name"], "minecraft:stone");
    let old = call(
        "block",
        &["--x", "-1", "--y", "1", "--z", "-1", "--dimension", "1"],
        0,
    );
    assert_eq!(old["state"]["name"], "legacy:3");
    assert_eq!(old["state"]["states"]["data"], 2);
    let absent = call("block", &["--x", "100", "--y", "1", "--z", "100"], 0);
    assert!(absent["state"].is_null());
    let mut b = bounds.to_vec();
    b.extend(["--min-y", "-64", "--max-y", "-63", "--limit", "3"]);
    let blocks = call("blocks", &b, 0);
    assert_eq!(blocks["total"], 8);
    assert_eq!(blocks["returned"], 3);
    assert_eq!(blocks["nextOffset"], 3);
    let params = ["--x", "-1", "--z", "-1", "--dimension", "1"];
    let actors = call("entities", &params, 0);
    assert_eq!(actors["items"][0]["identifier"], "minecraft:pig");
    assert!(actors["items"][0].get("uid").is_none());
    assert!(
        actors["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["identifier"] == "minecraft:cow"
                && entry["source"] == "actor-storage")
    );
    let mut sign = params.to_vec();
    sign.extend(["--kind", "block-entity", "--text"]);
    assert_eq!(
        call("entities", &sign, 0)["items"][0]["text"]["Text"],
        "Synthetic hello"
    );
    call(
        "chunks",
        &[
            "--min-x", "0", "--max-x", "10000", "--min-z", "0", "--max-z", "10000",
        ],
        1,
    );
    call(
        "blocks",
        &[
            "--min-x",
            "-2147483648",
            "--max-x",
            "2147483647",
            "--min-z",
            "-2147483648",
            "--max-z",
            "2147483647",
            "--min-y",
            "0",
            "--max-y",
            "1",
        ],
        1,
    );
    call("block", &["--x", "0", "--y", "2048", "--z", "0"], 1);
    assert_eq!(before, hashes(&root), "所有只读命令均不得改变世界字节");
    // The actual LevelDB lock must fail closed.
    {
        let db = World::open(
            &root,
            OpenOptions {
                read_only: false,
                ..Default::default()
            },
        )
        .unwrap();
        call("info", &[], 1);
        drop(db);
    }
    // Verify that even the synthetic lock-contention test leaves level.dat intact.
    let after = hashes(&root);
    assert_eq!(
        after.iter().find(|(p, _)| p == Path::new("level.dat")),
        before.iter().find(|(p, _)| p == Path::new("level.dat"))
    );
    println!(
        "Verified {} offline world CLI processes; all original world files hashed unchanged for read-only queries",
        calls.get()
    );
}
