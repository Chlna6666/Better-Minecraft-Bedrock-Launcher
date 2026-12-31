use super::art::cube;
use super::{QUICK, SIZE, load_item_catalog};
use ::image::{Rgba, RgbaImage, imageops};
use std::{collections::BTreeSet, path::Path};
fn png(color: [u8; 4], w: u32, h: u32) -> Vec<u8> {
    let i = RgbaImage::from_pixel(w, h, Rgba(color));
    let mut out = std::io::Cursor::new(Vec::new());
    i.write_to(&mut out, ::image::ImageFormat::Png).unwrap();
    out.into_inner()
}
fn archive(path: &Path, files: &[(&str, Vec<u8>)]) {
    let mut table = vec![0x7d, 0x27, 0x25, 0xb1, 0xa0, 0x52, 0x70, 0x26];
    table.extend((files.len() as u32).to_le_bytes());
    table.extend(1u32.to_le_bytes());
    let mut payload = Vec::<u8>::new();
    for (name, data) in files {
        let mut rec = [0u8; 256];
        rec[0] = name.len() as u8;
        rec[1..1 + name.len()].copy_from_slice(name.as_bytes());
        rec[248..252].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        rec[252..].copy_from_slice(&(data.len() as u32).to_le_bytes());
        table.extend(rec);
        payload.extend_from_slice(data);
    }
    table.extend(payload);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, table).unwrap();
}
#[test]
fn archived_mapping_and_payload_in_different_packs_do_not_invent_items() {
    let temp = tempfile::tempdir().unwrap();
    let rp = temp.path().join("data/resource_packs");
    let pack = rp.join("vanilla");
    let overlay = rp.join("vanilla_1.21.80");
    archive(
        &pack.join("__brarchive/textures.brarchive"),
        &[(
            "item_texture.json",
            br#"{"texture_data":{"diamond":{"textures":"textures/items/missing_override"}}}"#
                .to_vec(),
        )],
    );
    let atlas=br#"{"texture_data":{"diamond":{"textures":"textures/items/texture_only"},"shield":{"textures":"textures/entity/shield"}}}"#;
    archive(
        &overlay.join("__brarchive/textures.brarchive"),
        &[("item_texture.json", atlas.to_vec())],
    );
    archive(
        &pack.join("__brarchive/textures/items.brarchive"),
        &[("texture_only.png", png([50, 140, 210, 255], 16, 16))],
    );
    let mut sheet = RgbaImage::from_pixel(64, 64, Rgba([255, 0, 0, 255]));
    for x in 1..13 {
        for y in 1..23 {
            sheet.put_pixel(x, y, Rgba([0, 255, 0, 255]));
        }
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    sheet
        .write_to(&mut bytes, ::image::ImageFormat::Png)
        .unwrap();
    archive(
        &pack.join("__brarchive/textures/entity.brarchive"),
        &[("shield.png", bytes.into_inner())],
    );
    let catalog = load_item_catalog(temp.path());
    let ids = catalog
        .quick
        .iter()
        .map(|e| e.id.as_ref())
        .collect::<Vec<&str>>();
    assert_eq!(ids, ["minecraft:diamond", "minecraft:shield"]);
    assert!(catalog.icon("some_addon:diamond").is_none());
    assert!(catalog.icon("../diamond").is_none());
    assert!(
        catalog
            .icon("absolutely_missing_item")
            .unwrap()
            .pixels()
            .is_err()
    );
    let d = catalog.icon("diamond").unwrap().pixels().unwrap();
    assert_eq!(d.get_pixel(24, 24).0, [50, 140, 210, 255]);
    let s = catalog.icon("shield").unwrap().pixels().unwrap();
    assert_eq!(s.get_pixel(0, 24)[3], 0);
    assert!(s.pixels().all(|p| p[3] == 0 || p.0 == [0, 255, 0, 255]));
}
#[test]
fn carried_texture_overrides_placed_block_without_changing_world_art() {
    let temp = tempfile::tempdir().unwrap();
    let pack = temp.path().join("data/resource_packs/vanilla");
    let blocks = pack.join("textures/blocks");
    std::fs::create_dir_all(&blocks).unwrap();
    std::fs::write(
        pack.join("blocks.json"),
        r#"{"stone":{"textures":"placed","carried_textures":"inventory"}}"#,
    )
    .unwrap();
    std::fs::write(blocks.join("placed.png"), png([0, 255, 0, 255], 16, 16)).unwrap();
    std::fs::write(blocks.join("inventory.png"), png([255, 0, 0, 255], 16, 16)).unwrap();
    let catalog = load_item_catalog(temp.path());
    let pixels = catalog.icon("stone").unwrap().pixels().unwrap();
    assert_eq!(pixels.get_pixel(24, 12).0, [255, 0, 0, 255]);
    let r = catalog.resolver.unwrap();
    assert!(
        r.texture_for("minecraft_stone", [0, 1, 0])
            .unwrap()
            .source_path
            .path()
            .ends_with("placed.png")
    );
}
#[test]
fn cube_side_orientation_and_shading_preserve_real_face_colors() {
    let one = |c| RgbaImage::from_pixel(16, 16, Rgba(c));
    let i = cube(
        &one([255, 0, 0, 255]),
        &one([0, 255, 0, 255]),
        &one([0, 0, 255, 255]),
    );
    assert_eq!(i.get_pixel(24, 12).0, [255, 0, 0, 255]);
    assert_eq!(i.get_pixel(10, 28).0, [0, 209, 0, 255]);
    assert_eq!(i.get_pixel(38, 28).0, [0, 0, 171, 255]);
    assert_eq!(i.get_pixel(0, 0)[3], 0);
}
// No game, real world or user configuration is needed. Opt in only with a local installation.
#[test]
#[ignore = "requires a real Bedrock 26.70 package; no world access"]
fn real_2670_inventory_thumbnails() {
    let instance = std::env::var_os("BMCBL_TEST_ITEM_INSTANCE").unwrap();
    let start = std::time::Instant::now();
    let catalog = load_item_catalog(Path::new(&instance));
    let mut sheet = RgbaImage::new(6 * SIZE, 4 * SIZE);
    let mut missing = Vec::new();
    for (n, id) in QUICK.iter().enumerate() {
        let icon = catalog.icon(id).unwrap();
        match icon.pixels() {
            Ok(p) => {
                let visible = p.pixels().filter(|p| p[3] != 0).count();
                assert!(visible >= 32, "{id} blank");
                let distinct = p
                    .pixels()
                    .filter(|p| p[3] != 0)
                    .map(|p| p.0)
                    .collect::<BTreeSet<_>>()
                    .len();
                assert!(distinct > 1, "{id} invisible/solid");
                println!("{id}: {visible} pixels, {distinct} colors");
                imageops::replace(
                    &mut sheet,
                    &p,
                    i64::from(n as u32 % 6 * SIZE),
                    i64::from(n as u32 / 6 * SIZE),
                );
            }
            Err(e) => missing.push(format!("{id}: {e}")),
        }
    }
    let extra = [
        "golden_sword",
        "wooden_sword",
        "iron_boots",
        "diamond_chestplate",
        "ink_sac",
        "crossbow",
        "redstone",
        "compass",
        "clock",
        "cod_bucket",
        "pufferfish_bucket",
        "white_shulker_box",
        "black_shulker_box",
        "grass_block",
        "tnt",
        "cobblestone",
    ];
    for id in extra {
        let pixels = catalog
            .icon(id)
            .unwrap()
            .pixels()
            .unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(pixels.pixels().any(|p| p[3] > 0), "{id} blank");
    }
    assert_eq!(
        catalog
            .icon("bucket")
            .unwrap()
            .with_damage(Some(2))
            .pixels()
            .unwrap(),
        catalog.icon("water_bucket").unwrap().pixels().unwrap()
    );
    assert_ne!(
        catalog.icon("black_shulker_box").unwrap().pixels().unwrap(),
        catalog.icon("white_shulker_box").unwrap().pixels().unwrap()
    );
    let coverage = |id| {
        catalog
            .icon(id)
            .unwrap()
            .pixels()
            .unwrap()
            .pixels()
            .filter(|p| p[3] > 0)
            .count()
    };
    for id in [
        "grass_block",
        "undyed_shulker_box",
        "white_shulker_box",
        "black_shulker_box",
    ] {
        assert_eq!(
            coverage(id),
            coverage("stone"),
            "{id}: unexpected holes in a closed block"
        );
    }
    println!(
        "{} extra equipment/aliased/colored item thumbnails verified",
        extra.len()
    );
    if let Some(out) = std::env::var_os("BMCBL_TEST_ITEM_SHEET") {
        sheet.save(out).unwrap();
    }
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(catalog.quick.len(), QUICK.len());
    assert_ne!(
        catalog.icon("water_bucket").unwrap().pixels().unwrap(),
        catalog.icon("lava_bucket").unwrap().pixels().unwrap()
    );
    assert!(
        catalog
            .icon("fake_invented_item_1234")
            .unwrap()
            .pixels()
            .is_err()
    );
    println!(
        "{} actual 26.70 icons validated in {:?}",
        catalog.quick.len(),
        start.elapsed()
    );
}

#[test]
fn same_id_shares_in_one_catalog_but_not_between_two_instances() {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for (folder, color) in [
        (a.path(), [200, 10, 20, 255]),
        (b.path(), [20, 10, 200, 255]),
    ] {
        let items = folder.join("data/resource_packs/vanilla/textures/items");
        std::fs::create_dir_all(&items).unwrap();
        std::fs::write(items.join("diamond.png"), png(color, 16, 16)).unwrap();
    }
    let a = load_item_catalog(a.path());
    let b = load_item_catalog(b.path());
    let drag = a
        .quick
        .iter()
        .find(|i| i.id.as_ref() == "minecraft:diamond")
        .unwrap();
    let slot = a.icon("minecraft:diamond").unwrap();
    let other = b.icon("diamond").unwrap();
    let key = |i: &super::ItemIcon| {
        let mut h = DefaultHasher::new();
        i.hash(&mut h);
        h.finish()
    };
    assert_eq!(key(drag), key(&slot));
    assert_ne!(key(&slot), key(&other));
    assert_eq!(
        slot.pixels().unwrap().get_pixel(24, 24).0,
        [200, 10, 20, 255]
    );
    assert_eq!(
        other.pixels().unwrap().get_pixel(24, 24).0,
        [20, 10, 200, 255]
    );
}
