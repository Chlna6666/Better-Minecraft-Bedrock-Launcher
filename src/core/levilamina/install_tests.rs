use super::*;

#[test]
fn preloader_placement_preserves_original_mod_directory() {
    let mut variant = super::super::lip::PackageVariant {
        assets: vec![super::super::lip::PackageAsset {
            kind: AssetKind::Zip,
            urls: vec![],
            placements: vec![super::super::lip::AssetPlacement {
                kind: super::super::lip::PlacementKind::File,
                src: "bin/PreLoader.dll".to_string(),
                destination: "PreLoader.dll".to_string(),
            }],
        }],
        ..super::super::lip::PackageVariant::default()
    };

    super::super::planner::redirect_preloader(&mut variant);

    assert_eq!(
        variant.assets[0].placements[0].destination,
        "mods/PreLoader/PreLoader.dll"
    );
}

#[test]
fn preloader_validity_requires_bootstrap_manifest_and_dll() {
    let root = std::env::temp_dir().join(format!("bmcbl-preloader-test-{}", std::process::id()));
    let dir = root.join("mods").join("PreLoader");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("PreLoader.dll"), b"test").unwrap();
    assert_eq!(
        super::super::installation_state::validated_preloader_version(&root).unwrap(),
        None
    );
    std::fs::write(dir.join("bloader.json"), br#"{"name":"PreLoader","entry":"PreLoader.dll","type":"preloader-bootstrap","version":"1.16.8"}"#).unwrap();
    assert_eq!(
        super::super::installation_state::validated_preloader_version(&root).unwrap(),
        Some("1.16.8".to_string())
    );
    std::fs::remove_file(dir.join("PreLoader.dll")).unwrap();
    assert_eq!(
        super::super::installation_state::validated_preloader_version(&root).unwrap(),
        None
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_preloader_descriptor_is_not_mutated_during_inspection() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("mods/PreLoader");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("PreLoader.dll"), b"existing-bootstrap-binary").unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        br#"{"name":"LeviLamina PreLoader","entry":"PreLoader.dll","type":"preload-native","version":"1.16.8"}"#,
    ).unwrap();
    assert_eq!(
        super::super::installation_state::validated_preloader_version(root.path()).unwrap(),
        None
    );
    assert!(dir.join("manifest.json").exists());
    assert!(!dir.join("bloader.json").exists());
}

#[test]
fn locked_path_cannot_escape_game_directory() {
    let game_directory = Path::new("C:/games/test");

    assert!(
        super::super::installation_state::safe_locked_path(game_directory, "../outside.dll")
            .is_err()
    );
}

#[test]
fn peeditor_dependency_is_ignored() {
    assert!(super::super::planner::is_ignored_dependency(
        "github.com/LiteLDev/PeEditor"
    ));
}

#[test]
fn asset_cache_identity_distinguishes_release_urls_and_versions() {
    let url = "https://example.com/client.zip";
    let name = asset_cache_name(url, "1.0.0", None);
    assert_eq!(name, asset_cache_name(url, "1.0.0", None));
    assert_ne!(name, asset_cache_name("https://example.com/server.zip", "1.0.0", None));
    assert_ne!(name, asset_cache_name(url, "1.0.1", None));
    assert_eq!(name.len(), 72);
}

#[test]
fn changed_git_commit_invalidates_cached_release_asset_identity() {
    let url = "https://example.com/mod.zip";
    let a = asset_cache_name(url, "1.0.0", Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    let b = asset_cache_name(url, "1.0.0", Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
    assert_ne!(a, b);
    assert_ne!(a, asset_cache_name(url, "1.0.0", None));
}

#[test]
fn release_metadata_only_uses_direct_github_attachment_urls() {
    assert_eq!(
        release_identity("https://github.com/Test/Mod/releases/download/v1.0.0/mod.zip"),
        Some(("Test/Mod".into(), "v1.0.0".into()))
    );
    for url in [
        "https://mirror.example/Test/Mod/releases/download/v1.0.0/mod.zip",
        "https://github.com.example/Test/Mod/releases/download/v1.0.0/mod.zip",
        "https://github.com/Test/Mod/archive/v1.0.0.zip",
        "https://user@github.com/Test/Mod/releases/download/v1.0.0/mod.zip",
        "https://github.com/Test/Mod/releases/download/v1.0.0/mod.zip?x=1",
    ] {
        assert!(release_identity(url).is_none(), "{url}");
    }
}

#[test]
fn release_digest_rejects_malformed_metadata() {
    let mut asset = ReleaseAsset { browser_download_url: String::new(), size: 42, digest: None };
    assert_eq!(release_digest(&asset).unwrap(), None);
    asset.digest = Some("sha256:invalid".into());
    assert!(release_digest(&asset).is_err());
    asset.digest = Some(format!("sha256:{}", "a".repeat(64)));
    assert_eq!(release_digest(&asset).unwrap(), Some("a".repeat(64)));
}
