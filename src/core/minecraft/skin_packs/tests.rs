use super::*;

#[test]
fn geometry_accepts_pack_comments_and_trailing_commas() {
    let raw = r#"{"geometry.a": {}, //maintenance
        "geometry.b": {"name": "a//b/*c*/", /* rig */ "bones": [1,],}, // end
    }"#;
    let root = parse_geometry(&format!("\u{feff}{raw}")).unwrap();
    assert_eq!(root["geometry.b"]["name"], "a//b/*c*/");
    assert_eq!(root["geometry.b"]["bones"][0], 1);
    let legacy = r#"{"geometry.a": {"bones": []}"#;
    assert!(parse_geometry(legacy).unwrap()["geometry.a"]["bones"].is_array());
    assert!(parse_geometry(r#"{"geometry.a": {"bones": [{"name": "head"}"#).is_err());
    assert!(parse_geometry(r#"{"geometry.a": {broken}}"#).is_err());
}

#[test]
fn geometry_accepts_legacy_model_missing_the_enclosing_brace() {
    // A shipped birthday pack ends its single legacy model with the bone flags and only one
    // closing brace: the model closes, the enclosing object does not.
    let raw = r#"{
  "geometry.2ndBirthday.PartyWitherSkeleton": {
  "bones": [
    {
      "pivot": [0.0, 24.0, 0.0],
      "name": "body"
    }
  ],
  "texturewidth": 64,
  "animationNoHeadBob": false,
  "animationInvertedCrouch": false
}"#;
    let root = parse_geometry(raw).unwrap();
    assert!(root["geometry.2ndBirthday.PartyWitherSkeleton"]["bones"].is_array());
}

#[test]
fn skin_display_name_uses_pack_scoped_localization() {
    let skins_json = SkinsJson {
        serialize_name: None,
        localization_name: Some("alleis".to_string()),
        skins: Vec::new(),
    };
    let skin = SkinJsonEntry {
        localization_name: Some("birthday".to_string()),
        geometry: Some("geometry.humanoid.custom".to_string()),
        texture: Some("birthday.png".to_string()),
        skin_type: Some("free".to_string()),
        cape: None,
        extra: serde_json::Map::new(),
    };
    let lang_map = HashMap::from([(
        "skin.alleis.birthday".to_string(),
        "Birthday Skin".to_string(),
    )]);

    assert_eq!(
        skin_display_name(&skins_json, &skin, &lang_map),
        "Birthday Skin"
    );
}

#[test]
fn full_texture_path_is_separate_from_head_preview_path() {
    let skin = McSkinPackSkinInfo {
        display_name: "Alex".to_string(),
        localization_name: None,
        full_texture_path: Some("packs/alex.png".to_string()),
        preview_path: Some("cache/skin_previews/head.png".to_string()),
        model_label: "Alex".to_string(),
        geometry_path: None,
        geometry_identifier: None,
        base_pose_animation: None,
    };
    let pack = McSkinPackInfo {
        folder_name: "pack".to_string(),
        folder_path: "packs".to_string(),
        display_name: "Pack".to_string(),
        description: None,
        version: None,
        icon_path: None,
        preview_path: skin.preview_path.clone(),
        first_full_skin_texture_path: None,
        skin_count: 1,
        slim_skin_count: 1,
        source: None,
        edition: None,
        source_root: None,
        gdk_user: None,
        skins: vec![skin],
    };

    assert_eq!(pack.first_full_skin_texture_path(), Some("packs/alex.png"));
    assert_ne!(
        pack.first_full_skin_texture_path(),
        pack.preview_path.as_deref()
    );
}

#[test]
fn skins_json_accepts_lossy_utf8_in_strings() {
    let raw = b"{\"skins\":[{\"localization_name\":\"bad\xffname\",\"texture\":\"a.png\"}]}";
    let parsed: SkinsJson = serde_json::from_str(&lossy_text(raw))
        .unwrap_or_else(|error| panic!("lossy skins json should parse: {error}"));

    assert_eq!(parsed.skins.len(), 1);
    assert_eq!(
        parsed.skins[0].localization_name.as_deref(),
        Some("bad\u{fffd}name")
    );
}

#[test]
fn recognizes_only_stock_bedrock_arm_identifiers() {
    assert_eq!(ArmModel::declared("geometry.n0"), None);
    assert_eq!(ArmModel::declared("geometry.mypack.slim.whale"), None);
    assert_eq!(
        ArmModel::declared("geometry.humanoid.custom"),
        Some(ArmModel::Classic)
    );
    assert_eq!(
        ArmModel::declared(" Geometry.Humanoid.CustomSlim "),
        Some(ArmModel::Slim)
    );
    assert_eq!(
        preview_info(None, Some("geometry.humanoid.customSlim")).1,
        "Alex"
    );
}

#[test]
fn shared_skin_scan_skips_incomplete_packs_without_modifying_them() -> Result<()> {
    use crate::core::minecraft::paths::{BuildType, Edition, user_com_mojang_dir};
    let tmp = tempfile::tempdir()?;
    let root = GameDataRoot {
        path: tmp.path().into(),
        build_type: BuildType::Gdk,
        edition: Edition::Release,
    };
    let base = user_com_mojang_dir(tmp.path(), "Shared").join("skin_packs");
    fs::create_dir_all(&base)?;
    for (name, raw) in [
        ("removed", None),
        ("empty", Some("")),
        ("blank", Some("\u{feff}  \r\n")),
        ("placeholder", Some("{}")),
        ("invalid", Some("{broken")),
        ("not-object", Some("[]")),
        ("valid", Some(r#"{"header":{"name":"Visible"}}"#)),
    ] {
        let folder = base.join(name);
        fs::create_dir(&folder)?;
        if let Some(raw) = raw {
            fs::write(folder.join("manifest.json"), raw)?;
        }
    }
    fs::write(base.join("valid/skins.json"), "")?;
    for _ in 0..2 {
        let packs = read_skin_packs_standard("en-US", &root, Some("FixturePlayer"))?;
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].display_name, "Visible");
    }
    assert!(fs::read_dir(base.join("removed"))?.next().is_none());
    assert_eq!(fs::read(base.join("invalid/manifest.json"))?, b"{broken");
    assert!(read_manifest(&base.join("absent"))?.is_none());
    assert!(!base.join("absent").exists());
    assert!(read_manifest(&base.join("invalid")).is_err());
    Ok(())
}
