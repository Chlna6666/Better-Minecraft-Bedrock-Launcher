use super::*;
use crate::core::minecraft::paths::Edition;
fn fixture(
    build_type: BuildType,
    version: &str,
    text: &str,
) -> (tempfile::TempDir, Target, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let user = (build_type == BuildType::Gdk).then(|| "111".to_owned());
    let root = GameDataRoot {
        path: Arc::from(dir.path()),
        build_type,
        edition: Edition::Release,
    };
    let base = if user.is_some() {
        dir.path().join("Users/111")
    } else {
        dir.path().to_owned()
    };
    let p = base.join("games/com.mojang/minecraftpe/options.txt");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, text).unwrap();
    (
        dir,
        Target {
            root,
            user,
            version: Version::parse(version),
        },
        p,
    )
}
#[test]
fn roundtrip_preserves_unknown_bom_crlf_and_no_final_newline() {
    let original =
        "\u{feff}gfx_gamma:0.50\r\nnew_key:https://host:88/x\nlast_xuid:111\r\ngfx_vsync:1";
    let (_d, t, p) = fixture(BuildType::Gdk, "1.26.40.5", original);
    let doc = load(t).unwrap();
    let edited = replace(&doc.original, "gfx_vsync", "0").unwrap();
    save_checked(&doc, &edited, || Ok(())).unwrap();
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        original.replace("gfx_vsync:1", "gfx_vsync:0")
    );
    assert_eq!(
        fs::read_to_string(p.with_file_name("options.txt.bmcbl.bak")).unwrap(),
        original
    );
}
#[test]
fn legacy_types_are_not_new_aliases() {
    let (_d, t, p) = fixture(
        BuildType::Uwp,
        "1.18.12",
        "ctrl_autojump:1\ngfx_gamma:1\ngfx_ui_profile:1\nenable_gameplay_subtitles:0\n",
    );
    let d = load(t).unwrap();
    let f = fields(&d.original, d.target.version);
    assert!(f.iter().any(|(k, _)| k.key == "ctrl_autojump"));
    assert!(!f.iter().any(|(k, _)| k.key == "enable_gameplay_subtitles"));
    assert!(validate(&d, &d.original.replace("gfx_gamma:1", "gfx_gamma:0.63")).is_ok());
    assert!(
        validate(
            &d,
            &d.original
                .replace("gfx_ui_profile:1", "gfx_ui_profile:true")
        )
        .is_err()
    );
    assert!(!p.to_string_lossy().contains("Users/111"));
}
#[test]
fn raw_validates_syntax_types_duplicates_and_protected_identity() {
    let (_d, t, _) = fixture(
        BuildType::Gdk,
        "1.26.60.5",
        "last_xuid:111\ngfx_msaa:4\ngfx_gamma:0.5\nfuture:a:b\n",
    );
    let doc = load(t).unwrap();
    for (a, b) in [
        ("last_xuid:111", "last_xuid:222"),
        ("gfx_msaa:4", "gfx_msaa:3"),
        ("future:a:b", "future:a:b\nfuture:b"),
        ("gfx_gamma:0.5", "gfx_gamma:NaN"),
        ("future:a:b", "no separator"),
        ("future:a:b", "gfx_fullscreen:0"),
    ] {
        assert!(validate(&doc, &doc.original.replace(a, b)).is_err());
    }
    assert!(
        validate(
            &doc,
            &doc.original
                .replace("future:a:b", "future:new:value\nopaque_new:010")
        )
        .is_ok()
    );
}
#[test]
fn refuses_running_game_external_changes_and_wrong_scope() {
    let (_d, t, p) = fixture(BuildType::Gdk, "26.60", "gfx_gamma:1\n");
    let doc = load(t.clone()).unwrap();
    assert_eq!(
        save_checked(&doc, "gfx_gamma:0\n", || Err(Error::Busy)),
        Err(Error::Busy)
    );
    fs::write(&p, "gfx_gamma:0.25").unwrap();
    assert_eq!(
        save_checked(&doc, "gfx_gamma:0\n", || Ok(())),
        Err(Error::Changed)
    );
    assert_eq!(fs::read_to_string(&p).unwrap(), "gfx_gamma:0.25");
    assert!(!p.with_file_name("options.txt.bmcbl.bak").exists());
    for user in ["Shared", "..", "../111", "foo/bar", "C:", ""] {
        let mut a = t.clone();
        a.user = Some(user.into());
        assert_eq!(a.path(), Err(Error::Unsafe))
    }
    let named = _d.path().join("Users/多账户/games/com.mojang/minecraftpe");
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join("options.txt"), "gfx_gamma:0.75").unwrap();
    let mut b = t;
    b.user = Some("多账户".into());
    assert_eq!(load(b.clone()).unwrap().original.as_ref(), "gfx_gamma:0.75");
    b.user = Some("222".into());
    assert!(matches!(load(b), Err(Error::Missing)));
}
#[test]
fn schema_uses_exact_keys_existing_values_and_version() {
    let v = Version::parse("1.26.40.5");
    let text =
        "gfx_gamma:1\ngfx_ui_profile:1\ngfx_gamma:0.3\nunknown:1\nenable_gameplay_subtitles:0\n";
    let f = fields(text, v);
    assert_eq!(f.len(), 2);
    assert!(
        f.iter()
            .any(|(f, _)| matches!(f.kind, schema::Kind::Choice(_)))
    );
    assert_eq!(replace(text, "gfx_gamma", "0"), None);
    assert!(replace(text, "unknown", "bad\nline").is_none());
}
#[test]
fn preserved_invalid_unknown_and_duplicate_lines_do_not_block_valid_change() {
    let (_d, t, _) = fixture(
        BuildType::Uwp,
        "1.16.20",
        "not an option\nold:1\nold:2\ngfx_gamma:0.5\n",
    );
    let doc = load(t).unwrap();
    assert!(validate(&doc, &replace(&doc.original, "gfx_gamma", "1").unwrap()).is_ok());
}

#[test]
fn vocabulary_comes_from_selected_version_and_filters_non_game_labels() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("data/resource_packs/vanilla/texts");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("zh_CN.lang"),
        "options.fov=版本内的视野名 ## technical comment\nunknown.key=unknown\n",
    )
    .unwrap();
    fs::write(
        dir.join("languages.json"),
        r#"["zh_CN","en_US","bad / path"]"#,
    )
    .unwrap();
    let v = vocabulary::load(d.path(), "zh-CN");
    assert_eq!(v.labels["gfx_field_of_view"], "版本内的视野名");
    assert_eq!(v.labels.len(), 1);
    assert_eq!(v.languages, ["zh_CN", "en_US"]);
    let empty = vocabulary::load(d.path(), "../other");
    assert!(empty.labels.is_empty());
}
#[test]
fn hardlinked_settings_and_full_size_limits_are_rejected() {
    let (_d, t, p) = fixture(BuildType::Gdk, "26.40", "gfx_gamma:0.5");
    let copy = p.with_file_name("alternate.txt");
    fs::hard_link(&p, &copy).unwrap();
    assert!(matches!(load(t.clone()), Err(Error::Unsafe)));
    fs::remove_file(copy).unwrap();
    fs::write(&p, vec![b'x'; MAX + 1]).unwrap();
    assert!(load(t).is_err());
}

#[test]
fn render_settings_have_distinct_meanings_and_old_profiles_are_not_upgraded() {
    let v = Version::parse("1.26.60.5");
    let s = "graphics_api:0\ngraphics_mode:2\ngfx_vsync:0\ngfx_max_framerate:0\nupscaling_mode:1\ngamma_calibration:1\n";
    let (_d, t, _) = fixture(BuildType::Gdk, "1.26.60.5", s);
    let doc = load(t).unwrap();
    assert_eq!(fields(s, v).len(), 6);
    let api = fields(s, v)
        .into_iter()
        .find(|(f, _)| f.key == "graphics_api")
        .unwrap()
        .0;
    assert!(matches!(api.kind, schema::Kind::Choice(_)));
    for (key, value) in [
        ("graphics_api", "1"),
        ("graphics_mode", "3"),
        ("gfx_max_framerate", "240"),
        ("gamma_calibration", "1.5"),
    ] {
        assert!(validate(&doc, &replace(s, key, value).unwrap()).is_ok());
    }
    for (key, value) in [
        ("graphics_api", "DX12"),
        ("graphics_api", "2"),
        ("graphics_mode", "4"),
        ("upscaling_mode", "3"),
        ("gamma_calibration", "1.75"),
    ] {
        assert!(validate(&doc, &replace(s, key, value).unwrap()).is_err());
    }
    assert!(
        fields(s, Version::parse("1.18.12"))
            .iter()
            .all(|(f, _)| f.key != "graphics_api" && f.key != "graphics_mode")
    );
    let keys: std::collections::HashSet<_> = schema::FIELDS.iter().map(|f| f.key).collect();
    assert_eq!(keys.len(), schema::FIELDS.len());
}
#[test]
fn unclassified_list_is_lossless_and_omits_credentials_duplicates_and_types() {
    let (_dir, t, _) = fixture(
        BuildType::Gdk,
        "1.26.60",
        "gfx_vsync:1\r\nfuture:a:b\r\nlast_title_account_id:xyz\r\nscript_debugger_passcode:secret\r\nother:1\r\nother:2",
    );
    let d = load(t).unwrap();
    assert_eq!(
        other_rows(&d.original, &["gfx_vsync"].into_iter().collect()),
        [("future", "a:b")]
    );
    assert!(validate(&d, &replace(&d.original, "future", "01:x/y").unwrap()).is_ok());
    assert!(
        validate(
            &d,
            &replace(&d.original, "last_title_account_id", "abc").unwrap()
        )
        .is_err()
    );
}
