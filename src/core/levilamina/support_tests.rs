use std::collections::HashMap;

use super::*;

#[test]
fn loader_versions_match_zero_padded_game_version() {
    let versions = HashMap::from([("1.26.20.04".to_string(), vec!["26.20.7".to_string()])]);

    assert_eq!(
        loader_versions_for_game(&versions, "1.26.20.4"),
        vec!["26.20.7"]
    );
}

#[test]
fn loader_versions_reject_different_game_revision() {
    let versions = HashMap::from([("1.26.51.01".to_string(), vec!["26.51.0".to_string()])]);

    assert!(loader_versions_for_game(&versions, "1.26.51.0").is_empty());
}

#[test]
fn all_loader_versions_include_current_26_51_release() {
    let database = Database {
        format_version: 1,
        versions: HashMap::from([(
            "1.26.51.01".to_string(),
            vec!["26.51.0".to_string(), "26.51.1".to_string()],
        )]),
    };

    assert_eq!(database.all_loader_versions(), vec!["26.51.1", "26.51.0"]);
}

#[test]
fn loader_versions_match_short_download_version_prefix() {
    let versions = HashMap::from([("1.26.20.04".to_string(), vec!["26.20.7".to_string()])]);

    assert_eq!(
        loader_versions_for_game(&versions, "1.26.20"),
        vec!["26.20.7"]
    );
}

#[test]
fn loader_versions_match_download_version_without_major_prefix() {
    let versions = HashMap::from([("1.26.20.04".to_string(), vec!["26.20.7".to_string()])]);

    assert_eq!(
        loader_versions_for_game(&versions, "26.20"),
        vec!["26.20.7"]
    );
}

#[test]
fn loader_versions_keep_supported_legacy_download_versions() {
    let versions = HashMap::from([
        ("1.21.124.02".to_string(), vec!["1.8.0-rc.2".to_string()]),
        ("1.21.132.01".to_string(), vec!["1.9.9".to_string()]),
    ]);

    assert_eq!(
        loader_versions_for_game(&versions, "1.21.124"),
        vec!["1.8.0-rc.2"]
    );
    assert_eq!(
        loader_versions_for_game(&versions, "1.21.132"),
        vec!["1.9.9"]
    );
}

#[test]
fn loader_versions_reject_different_game_version() {
    let versions = HashMap::from([("1.26.20.04".to_string(), vec!["26.20.7".to_string()])]);

    assert!(loader_versions_for_game(&versions, "1.26.10.04").is_empty());
}

#[test]
fn loader_versions_match_package_suffix_but_not_other_builds() {
    let versions = HashMap::from([("1.26.60.05".into(), vec!["26.60.10".into()])]);
    assert_eq!(loader_versions_for_game(&versions, "1.26.60.5.0"), ["26.60.10"]);
    assert!(loader_versions_for_game(&versions, "1.26.60.6.0").is_empty());
    assert!(loader_versions_for_game(&versions, "1.26.60.5.1").is_empty());
}

#[test]
fn ambiguous_short_version_does_not_merge_loader_lists() {
    let versions = HashMap::from([
        ("1.26.60.05".into(), vec!["26.60.10".into()]),
        ("1.26.60.06".into(), vec!["26.60.11".into()]),
    ]);
    assert!(loader_versions_for_game(&versions, "1.26.60").is_empty());
    assert_eq!(loader_versions_for_game(&versions, "1.26.60.5"), ["26.60.10"]);
}

#[test]
fn upstream_v2_path_uses_schema_one() {
    let mut database = Database {
        format_version: 1,
        versions: HashMap::from([("1.26.60.05".into(), vec!["26.60.10".into()])]),
    };
    assert!(database.validate().is_ok());
    database.format_version = 2;
    assert!(database.validate().is_err());
}
