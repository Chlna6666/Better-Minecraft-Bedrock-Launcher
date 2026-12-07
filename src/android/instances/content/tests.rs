use std::io::{Cursor, Write};

use super::super::{Abi, GameVersion, Store};
use super::*;
use zip::{ZipWriter, write::SimpleFileOptions};

const PACK_ID: &str = "dbbaeb88-6282-4c0b-be41-ad160f9bff3e";

fn version() -> GameVersion {
    GameVersion {
        version_name: "1.26.60".to_string(),
        version_code: 1,
        abis: vec![Abi::X86_64],
    }
}

fn zip(files: &[(&str, &[u8])]) -> Result<Cursor<Vec<u8>>> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer.start_file(*name, SimpleFileOptions::default())?;
        writer.write_all(bytes)?;
    }
    Ok(writer.finish()?)
}

fn manifest(module: &str) -> String {
    format!(
        r#"{{"header":{{"uuid":"{PACK_ID}","name":"Fixture"}},"modules":[{{"type":"{module}"}}]}}"#
    )
}

fn resource() -> Result<Cursor<Vec<u8>>> {
    zip(&[
        ("manifest.json", manifest("resources").as_bytes()),
        ("textures/pixel.txt", b"pixel"),
    ])
}

#[test]
fn resource_pack_is_isolated_atomic_and_non_overwriting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let first = store.create(version())?;
    let second = store.create(version())?;
    let first_pack = import(&first, ImportKind::Pack, resource()?)?;
    assert_eq!(first_pack.kind, ContentKind::ResourcePack);
    assert_eq!(first_pack.id.to_string(), PACK_ID);
    assert_eq!(first_pack.directory, first.resource_packs().join(PACK_ID));
    assert_eq!(
        fs::read(first_pack.directory.join("textures/pixel.txt"))?,
        b"pixel"
    );
    assert!(!second.resource_packs().join(PACK_ID).exists());
    let before = fs::read(first_pack.directory.join("manifest.json"))?;
    assert!(import(&first, ImportKind::Pack, resource()?).is_err());
    assert_eq!(
        before,
        fs::read(first_pack.directory.join("manifest.json"))?
    );
    assert_eq!(fs::read_dir(&first.root)?.count(), 5);
    assert!(import(&second, ImportKind::Pack, resource()?).is_ok());
    Ok(())
}

#[test]
fn behavior_modules_and_world_route_independently() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = Store::open(root.path())?.create(version())?;
    let pack = import(
        &instance,
        ImportKind::Pack,
        zip(&[
            ("manifest.json", manifest("script").as_bytes()),
            ("scripts/main.js", b"// fixture"),
        ])?,
    )?;
    assert_eq!(pack.kind, ContentKind::BehaviorPack);
    assert_eq!(pack.directory, instance.behavior_packs().join(PACK_ID));
    let world = import(
        &instance,
        ImportKind::World,
        zip(&[
            ("level.dat", &[10, 0, 0, 0, 4, 0, 0, 0, 0x0a, 0, 0, 0]),
            ("db/CURRENT", b"MANIFEST-000001\n"),
            ("db/MANIFEST-000001", b"fixture"),
        ])?,
    )?;
    assert_eq!(world.kind, ContentKind::World);
    assert_eq!(
        world.directory,
        instance.worlds().join(world.id.to_string())
    );
    Ok(())
}

#[test]
fn malformed_content_leaves_no_published_or_staged_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = Store::open(root.path())?.create(version())?;
    for name in [
        "../escape",
        "nested/../../escape",
        "foo\\bar",
        "data/COM1.txt",
        "data/main.so",
        "file:stream",
    ] {
        assert!(
            import(
                &instance,
                ImportKind::Pack,
                zip(&[
                    ("manifest.json", manifest("resources").as_bytes()),
                    (name, b"fixture")
                ])?,
            )
            .is_err(),
            "{name}"
        );
    }
    let invalid_world = zip(&[
        ("level.dat", &[10, 0, 0, 0, 1, 0, 0, 0, 0x0a]),
        ("db/CURRENT", b"MANIFEST-../outside\n"),
    ])?;
    assert!(import(&instance, ImportKind::World, invalid_world).is_err());
    assert_eq!(fs::read_dir(instance.worlds())?.count(), 0);
    assert_eq!(fs::read_dir(instance.resource_packs())?.count(), 0);
    assert_eq!(fs::read_dir(&instance.root)?.count(), 5);
    Ok(())
}

#[test]
fn pack_metadata_cannot_be_oversized() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = Store::open(root.path())?.create(version())?;
    let large = vec![b' '; MAX_MANIFEST as usize + 1];
    let data = zip(&[("manifest.json", &large)])?;
    let error = import(&instance, ImportKind::Pack, data).unwrap_err();
    assert!(format!("{error:#}").contains("metadata exceeds size limit"));
    assert_eq!(fs::read_dir(instance.resource_packs())?.count(), 0);
    Ok(())
}

#[test]
fn rejects_symlink_entries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let instance = Store::open(root.path())?.create(version())?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.start_file("manifest.json", SimpleFileOptions::default())?;
    writer.write_all(manifest("resources").as_bytes())?;
    writer.add_symlink("data/link", "../../unrelated", SimpleFileOptions::default())?;
    let error = import(&instance, ImportKind::Pack, writer.finish()?).unwrap_err();
    assert!(format!("{error:#}").contains("link or unsupported"));
    assert_eq!(fs::read_dir(instance.resource_packs())?.count(), 0);
    Ok(())
}

#[test]
fn lists_and_exports_a_pack_only_from_its_owner() -> Result<()> {
    let private = tempfile::tempdir()?;
    let store = Store::open(private.path())?;
    let first = store.create(version())?;
    let other = store.create(version())?;
    let pack = import(&first, ImportKind::Pack, resource()?)?;
    let rows = list(&store.load(first.id())?, "en-US")?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, pack.id);
    assert_eq!(rows[0].name, "Fixture");
    assert!(list(&other, "en-US")?.is_empty());

    let path = private.path().join("backup.mcpack");
    assert!(export(&other, pack.kind, pack.id, File::create(&path)?).is_err());
    export(&first, pack.kind, pack.id, File::create(&path)?)?;
    let restored = import(&other, ImportKind::Pack, File::open(&path)?)?;
    assert_eq!(restored.id, pack.id);
    assert_eq!(
        fs::read(restored.directory.join("textures/pixel.txt"))?,
        b"pixel"
    );
    Ok(())
}

#[test]
fn world_name_survives_export_and_reimport() -> Result<()> {
    let private = tempfile::tempdir()?;
    let store = Store::open(private.path())?;
    let first = store.create(version())?;
    let other = store.create(version())?;
    let world = import(
        &first,
        ImportKind::World,
        zip(&[
            ("level.dat", &[10, 0, 0, 0, 4, 0, 0, 0, 0x0a, 0, 0, 0]),
            ("levelname.txt", "地图测试".as_bytes()),
            (
                "db/CURRENT",
                b"MANIFEST-000001
",
            ),
            ("db/MANIFEST-000001", b"fixture"),
        ])?,
    )?;
    let path = private.path().join("backup.mcworld");
    export(&first, world.kind, world.id, File::create(&path)?)?;
    let recovered = import(&other, ImportKind::World, File::open(&path)?)?;
    assert_ne!(recovered.id, world.id);
    assert_eq!(list(&first, "en-US")?[0].name, "地图测试");
    assert_eq!(list(&other, "en-US")?[0].name, "地图测试");
    Ok(())
}

#[test]
fn imports_one_wrapped_world_with_recoverable_metadata_length() -> Result<()> {
    let private = tempfile::tempdir()?;
    let instance = Store::open(private.path())?.create(version())?;
    let world = import(
        &instance,
        ImportKind::World,
        zip(&[
            // Older export: claimed 8 bytes, actual complete 4-byte empty
            // compound. The shared parser warns but accepts this document.
            (
                "Backup/level.dat",
                &[10, 0, 0, 0, 8, 0, 0, 0, 0x0a, 0, 0, 0],
            ),
            ("Backup/levelname.txt", b"Wrapped map"),
            ("Backup/db/CURRENT", b"MANIFEST-000001\n"),
            ("Backup/db/MANIFEST-000001", b"fixture"),
            ("__MACOSX/.DS_Store", b"archive metadata"),
        ])?,
    )?;
    assert!(world.directory.join("level.dat").is_file());
    assert!(!world.directory.join("Backup").exists());
    assert!(!world.directory.join("__MACOSX").exists());
    assert_eq!(list(&instance, "en-US")?[0].name, "Wrapped map");
    assert_eq!(fs::read_dir(&instance.root)?.count(), 5);
    Ok(())
}

#[test]
fn rejects_ambiguous_or_non_nbt_world_without_publishing() -> Result<()> {
    let private = tempfile::tempdir()?;
    let instance = Store::open(private.path())?.create(version())?;
    let ambiguous = zip(&[
        ("Backup A/level.dat", b"fixture"),
        ("Backup B/level.dat", b"fixture"),
    ])?;
    assert!(
        import(&instance, ImportKind::World, ambiguous)
            .unwrap_err()
            .to_string()
            .contains("multiple Bedrock worlds")
    );

    let truncated = zip(&[
        ("Backup/level.dat", &[10, 0, 0, 0, 1, 0, 0, 0, 0x0a]),
        ("Backup/db/CURRENT", b"MANIFEST-000001\n"),
        ("Backup/db/MANIFEST-000001", b"fixture"),
    ])?;
    assert!(
        import(&instance, ImportKind::World, truncated)
            .unwrap_err()
            .to_string()
            .contains("parse Bedrock level.dat")
    );
    assert!(list(&instance, "en-US")?.is_empty());
    assert_eq!(fs::read_dir(&instance.root)?.count(), 5);
    Ok(())
}

#[test]
fn rename_changes_the_display_label_not_the_instance_address() -> Result<()> {
    let private = tempfile::tempdir()?;
    let store = Store::open(private.path())?;
    let first = store.create(version())?;
    let other = store.create(version())?;
    let path = first.worlds().join("data");
    fs::write(&path, b"private fixture")?;

    assert!(store.rename(first.id(), "").is_err());
    assert!(store.rename(first.id(), &"名".repeat(65)).is_err());
    let renamed = store.rename(first.id(), " 我的世界 ")?;
    assert_eq!(renamed.id(), first.id());
    assert_eq!(renamed.worlds(), first.worlds());
    assert_eq!(fs::read(&path)?, b"private fixture");
    let reopened = store.load(first.id())?;
    assert_eq!(reopened.display_name(), Some("我的世界"));
    assert_eq!(store.load(other.id())?.display_name(), None);
    Ok(())
}

#[test]
fn resolves_pack_label_from_preferred_locale_and_english_fallback() -> Result<()> {
    let root = tempfile::tempdir()?;
    let texts = root.path().join("texts");
    fs::create_dir(&texts)?;
    fs::write(texts.join("zh_CN.lang"), "\u{feff}pack.name=Localized ## comment\n")?;
    fs::write(texts.join("en_US.lang"), "pack.name=English\n")?;
    assert_eq!(pack_name(root.path(), "pack.name".into(), "zh-CN"), "Localized");
    assert_eq!(pack_name(root.path(), "pack.name".into(), "ko-KR"), "English");
    assert_eq!(pack_name(root.path(), "My pack".into(), "zh-CN"), "My pack");
    assert_eq!(pack_name(root.path(), "pack.name".into(), "../zh_CN"), "English");
    Ok(())
}

#[test]
fn world_metadata_edit_persists_and_exports_without_touching_chunks() -> Result<()> {
    use bedrock_world::nbt::NbtTag;
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let instance = store.create(version())?;
    let other = store.create(version())?;
    let world = import(
        &instance,
        ImportKind::World,
        zip(&[
            ("level.dat", &[10, 0, 0, 0, 4, 0, 0, 0, 0x0a, 0, 0, 0]),
            ("levelname.txt", b"Imported"),
            ("db/CURRENT", b"MANIFEST-000001\n"),
            ("db/MANIFEST-000001", b"fixture"),
        ])?,
    )?;
    let (mut document, source) = read_world_metadata(&instance, world.id)?;
    let original = fs::read(source.join("level.dat"))?;
    let NbtTag::Compound(fields) = &mut document.root else { panic!("test NBT root") };
    fields.insert("LevelName".into(), NbtTag::String("地图编辑验证".into()));
    fields.insert("Difficulty".into(), NbtTag::Int(3));
    assert!(save_world_metadata(&other, world.id, &document).is_err());
    assert_eq!(fs::read(source.join("level.dat"))?, original);
    save_world_metadata(&instance, world.id, &document)?;
    let backup = instance.worlds().join(format!(".{}.level.dat.bak", world.id));
    assert_eq!(fs::read(&backup)?, original);
    assert_eq!(fs::read(source.join("levelname.txt"))?, "地图编辑验证".as_bytes());
    assert_eq!(fs::read(source.join("db/MANIFEST-000001"))?, b"fixture");
    let (persisted, _) = read_world_metadata(&store.load(instance.id())?, world.id)?;
    assert_eq!(persisted.root, document.root);
    save_world_metadata(&instance, world.id, &document)?;
    assert_eq!(fs::read(&backup)?, original);
    let export_path = root.path().join("edited.mcworld");
    export(&instance, ContentKind::World, world.id, File::create(&export_path)?)?;
    let copied = import(&other, ImportKind::World, File::open(export_path)?)?;
    let (actual, _) = read_world_metadata(&other, copied.id)?;
    assert_eq!(actual.root, document.root);
    assert_eq!(list(&other, "zh-CN")?[0].name, "地图编辑验证");
    let NbtTag::Compound(fields) = &mut document.root else { panic!("test NBT root") };
    fields.insert("LevelName".into(), NbtTag::String("bad\nname".into()));
    assert!(save_world_metadata(&instance, world.id, &document).is_err());
    assert_eq!(read_world_metadata(&instance, world.id)?.0.root, persisted.root);
    let before_failed_save = fs::read(source.join("level.dat"))?;
    fs::remove_file(source.join("levelname.txt"))?;
    fs::create_dir(source.join("levelname.txt"))?;
    let NbtTag::Compound(fields) = &mut document.root else { panic!("test NBT root") };
    fields.insert("LevelName".into(), NbtTag::String("Cannot publish name".into()));
    assert!(save_world_metadata(&instance, world.id, &document).is_err());
    assert_eq!(fs::read(source.join("level.dat"))?, before_failed_save);
    Ok(())
}
