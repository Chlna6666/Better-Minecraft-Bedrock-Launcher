use super::*;

#[test]
fn unsafe_destination_is_rejected() {
    assert!(validate_relative_path("../Minecraft.Windows.exe").is_err());
}

#[test]
fn wildcard_file_placement_matches_nested_dll() {
    assert!(file_pattern_matches("bin/*.dll", "bin/example.dll"));
}

#[test]
fn unrelated_directory_placement_is_ignored() {
    let placements = vec![AssetPlacement {
        kind: PlacementKind::Dir,
        src: "LeviLamina/".to_string(),
        destination: "mods/LeviLamina/".to_string(),
    }];

    assert!(
        placement_destinations("Other/file.dll", &placements)
            .expect("valid placements")
            .is_empty()
    );
}

#[test]
fn uncompressed_asset_uses_lip_empty_source_key() {
    let placements = vec![AssetPlacement {
        kind: PlacementKind::File,
        src: String::new(),
        destination: "mods/example.dll".to_string(),
    }];

    assert_eq!(
        placement_destinations("", &placements).expect("valid placement"),
        vec![PathBuf::from("mods/example.dll")]
    );
}

#[test]
fn directory_placement_does_not_match_sibling_prefix() {
    let placement = AssetPlacement {
        kind: PlacementKind::Dir,
        src: "mod/".to_string(),
        destination: "mods/mod/".to_string(),
    };
    assert!(placement_destinations("mod-other/a.dll", &[placement]).unwrap().is_empty());
}

#[test]
fn recursive_glob_preserves_relative_directory() {
    let placement = AssetPlacement {
        kind: PlacementKind::Glob,
        src: "bin/**/*.dll".to_string(),
        destination: "mods/".to_string(),
    };
    assert_eq!(placement_destinations("bin/sub/a.dll", &[placement]).unwrap(), vec![PathBuf::from("mods/sub/a.dll")]);
    assert!(is_preserved(Path::new("mods/test/config/a.json"), &["mods/test/config/".into()]));
}

#[test]
fn rejects_reserved_and_windows_device_paths() {
    for path in [".lip/state.json", ".bmcbl-levilamina-lock.json", "mods/CON.dll", "mods/file:stream"] {
        assert!(validate_relative_path(path).is_err(), "{path}");
    }
}

#[test]
fn glob_character_classes_and_negation() {
    assert!(glob_matches("mods/[a-c]/*.dll", "mods/b/test.dll"));
    assert!(!glob_matches("mods/[a-c]/*.dll", "mods/d/test.dll"));
    assert!(glob_matches("mods/[!a-c]/*.dll", "mods/z/test.dll"));
    assert!(!glob_matches("mods/[!a-c]/*.dll", "mods/a/test.dll"));
    assert!(validate_glob("mods/[a-c]/*.dll").is_ok());
    assert!(validate_glob("mods/[a-c/*.dll").is_err());
    assert!(is_preserved(Path::new("mods/A/config1.json"), &["mods/a/config[0-9].json".into()]));
}

#[test]
fn posix_named_classes_and_unicode_single_character() {
    assert!(glob_matches("mods/[[:alpha:]][[:digit:]].dll", "mods/a7.dll"));
    assert!(!glob_matches("mods/[[:alpha:]][[:digit:]].dll", "mods/77.dll"));
    assert!(glob_matches("mods/?.dll", "mods/模.dll"));
    assert!(glob_matches("mods/[![:digit:]].dll", "mods/a.dll"));
    assert!(!glob_matches("mods/[![:digit:]].dll", "mods/9.dll"));
    assert!(validate_glob("mods/[[:xdigit:]].dll").is_ok());
    assert!(validate_glob("mods/[[:unknown:]].dll").is_err());
    assert!(validate_glob("mods/[z-a].dll").is_err());
    assert!(is_preserved(Path::new("Mods/a.dll"), &["mods/[[:upper:]].dll".into()]));
}

#[test]
fn stream_comparison_checks_content_and_length() -> Result<(), String> {
    let root = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = root.path().join("existing");
    fs::write(&path, b"same bytes").map_err(|error| error.to_string())?;
    assert!(reader_matches(&mut &b"same bytes"[..], 10, &path)?);
    assert!(!reader_matches(&mut &b"diff bytes"[..], 10, &path)?);
    assert!(!reader_matches(&mut &b"short"[..], 5, &path)?);
    assert!(reader_matches(&mut &b"short"[..], 10, &path).is_err());
    Ok(())
}

#[test]
fn fanout_comparison_keeps_only_exact_matches() -> Result<(), String> {
    let root = tempfile::tempdir().map_err(|error| error.to_string())?;
    let equal = root.path().join("equal");
    let different = root.path().join("different");
    let short = root.path().join("short");
    fs::write(&equal, b"same bytes").map_err(|error| error.to_string())?;
    fs::write(&different, b"diff bytes").map_err(|error| error.to_string())?;
    fs::write(&short, b"short").map_err(|error| error.to_string())?;
    let mut matches = Vec::new();
    reader_matches_many(
        &mut &b"same bytes"[..], 10,
        &[equal.as_path(), different.as_path(), short.as_path(), equal.as_path()],
        &mut matches,
    )?;
    assert_eq!(matches, [true, false, false, true]);
    Ok(())
}
