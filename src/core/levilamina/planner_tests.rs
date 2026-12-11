use std::collections::HashMap;

use super::*;

#[test]
fn github_tag_feed_provides_lip_versions() -> Result<(), String> {
    let feed = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><title>v1.6.4</title></entry><entry><title>v1.5.4</title></entry></feed>"#;
    assert_eq!(
        parse_github_tags(feed)?,
        ["1.6.4".to_string(), "1.5.4".to_string()]
    );
    Ok(())
}

#[test]
fn exact_dependency_version_does_not_need_version_enumeration() -> Result<(), String> {
    let package = PendingPackage {
        id: PackageId::parse("github.com/LiteLDev/bedrock-runtime-data#client")?,
        requirement: "26.20.4-client.7".to_string(),
        explicit_version: None,
        explicit: false,
        legacy_edge: false,
    };
    assert_eq!(exact_version(&package), Some("26.20.4-client.7"));
    Ok(())
}

fn support_database() -> super::super::support::Database {
    super::super::support::Database {
        format_version: 1,
        versions: HashMap::from([("1.26.20.04".to_string(), vec!["26.20.7".to_string()])]),
    }
}

fn request(path: &str, requirement: &str) -> PendingPackage {
    PendingPackage {
        id: PackageId::parse(path).unwrap(),
        requirement: requirement.to_owned(),
        explicit_version: None,
        explicit: false,
        legacy_edge: false,
    }
}

fn manifest(path: &str, version: &str, deps: &[(&str, &str)]) -> PackageManifest {
    PackageManifest {
        format_version: 4,
        format_uuid: String::new(),
        source_commit: None,
        tooth: path.to_owned(),
        version: version.to_owned(),
        info: Default::default(),
        variants: vec![PackageVariant {
            platform: "win-x64".into(),
            dependencies: deps.iter().map(|(id, range)| (id.to_string(), range.to_string())).collect(),
            ..Default::default()
        }],
    }
}

#[tokio::test]
async fn solver_backtracks_to_shared_compatible_dependency() -> Result<(), String> {
    let root = "github.com/Test/Root";
    let a = "github.com/Test/A";
    let b = "github.com/Test/B";
    let shared = "github.com/Test/Shared";
    let support = support_database();
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &[],
        retained: &[],
        pinned_loader: None,
        support: &support,
        manifests: [
            manifest(root, "1.0.0", &[(a, "1.0.0"), (b, "1.0.0")]),
            manifest(a, "1.0.0", &[(shared, "<2.0.0")]),
            manifest(b, "1.0.0", &[(shared, ">=1.0.0 <3.0.0")]),
            manifest(shared, "2.0.0", &[]),
            manifest(shared, "1.0.0", &[]),
        ].into_iter().map(|manifest| ((manifest.tooth.to_ascii_lowercase(), manifest.version.clone()), Some(manifest))).collect(),
        tags: HashMap::from([(shared.to_ascii_lowercase(), vec!["2.0.0".into(), "1.0.0".into()])]),
        proxy_versions: HashMap::from([(shared.to_ascii_lowercase(), Vec::new())]),
        attempts: 0,
        conflict: String::new(),
    };
    let result = solver.search(vec![request(root, "1.0.0")], Vec::new()).await?
        .ok_or("expected solution")?;
    assert_eq!(result.iter().find(|package| package.id.path == shared).unwrap().manifest.version, "1.0.0");
    assert!(solver.attempts > result.len());
    Ok(())
}

#[test]
fn package_identity_is_case_insensitive() {
    let a = PackageId::parse("github.com/Test/Mod#client").unwrap();
    let b = PackageId::parse("github.com/test/mod#client").unwrap();
    assert_eq!(a, b);
    assert!(HashSet::from([a]).contains(&b));
}

#[test]
fn retained_mod_constraints_reject_incompatible_upgrade() {
    let loader = "github.com/LiteLDev/LeviLamina";
    let resolved = [ResolvedPackage {
        id: PackageId::parse(&format!("{loader}#client")).unwrap(),
        manifest: manifest(loader, "26.60.10", &[]),
        variant: PackageVariant::default(),
        dependencies: Vec::new(),
        explicit: true,
        disposition: PackageDisposition::Install,
    }];
    let retained = [InstalledConstraints {
        owner: PackageId::parse("github.com/Test/InstalledMod").unwrap(),
        manifest_format: Some(4),
        requirements: vec![(PackageId::parse(loader).unwrap(), "<26.60.10".into())],
    }];
    assert!(retained_conflict(&retained, &resolved).is_some());
}

#[tokio::test]
async fn absent_manifest_cache_does_not_request_network() -> Result<(), String> {
    let support = support_database();
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &[],
        retained: &[],
        pinned_loader: None,
        support: &support,
        manifests: HashMap::from([(("github.com/test/mod".to_owned(), "1.0.0".to_owned()), None)]),
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    assert!(solver.manifest("github.com/Test/Mod", "1.0.0").await?.is_none());
    assert!(solver.manifest("github.com/test/mod", "1.0.0").await?.is_none());
    Ok(())
}

#[tokio::test]
async fn mod_install_does_not_switch_pinned_loader_version() -> Result<(), String> {
    let loader = LEVILAMINA_PACKAGE;
    let support = super::super::support::Database {
        format_version: 1,
        versions: HashMap::from([("1.26.20.04".to_owned(), vec!["26.20.7".to_owned(), "26.20.8".to_owned()])]),
    };
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &[],
        retained: &[],
        pinned_loader: Some("26.20.7"),
        support: &support,
        manifests: HashMap::new(),
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    assert!(solver.search(vec![request(loader, "26.20.8")], Vec::new()).await?.is_none());
    assert_eq!(solver.attempts, 0);
    assert!(solver.conflict.contains("26.20.7"));
    Ok(())
}

#[tokio::test]
async fn recorded_dependency_graph_reuses_installed_packages_without_manifests() -> Result<(), String> {
    let a = "github.com/Test/A";
    let b = "github.com/Test/B";
    let a_id = PackageId::parse(a)?;
    let b_id = PackageId::parse(b)?;
    let installed = [
        InstalledPackage { id: a_id.clone(), version: "1.0.0".into() },
        InstalledPackage { id: b_id.clone(), version: "2.0.0".into() },
    ];
    let retained = [
        InstalledConstraints { owner: a_id, manifest_format: Some(4), requirements: vec![(b_id.clone(), "2.0.0".into())] },
        InstalledConstraints { owner: b_id, manifest_format: Some(4), requirements: Vec::new() },
    ];
    let support = support_database();
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &installed,
        retained: &retained,
        pinned_loader: None,
        support: &support,
        manifests: HashMap::from([
            ((a.to_ascii_lowercase(), "1.0.0".into()), None),
            ((b.to_ascii_lowercase(), "2.0.0".into()), None),
        ]),
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    let plan = solver.search(vec![request(a, "1.0.0")], Vec::new()).await?
        .ok_or("expected recorded dependency graph")?;
    assert_eq!(plan.len(), 2);
    assert!(plan.iter().all(|package| package.disposition == PackageDisposition::Reuse));
    assert_eq!(installation_order(&plan)?[0].id.path, b);
    Ok(())
}

#[test]
fn commit_identity_requires_full_hex_object_name() {
    assert!(valid_commit("0123456789abcdef0123456789abcdef01234567"));
    assert!(!valid_commit("main"));
    assert!(!valid_commit("../v1.0.0"));
    assert!(!valid_commit("0123456789abcdef"));
}

#[tokio::test]
async fn legacy_dependency_binds_to_modern_default_variant() -> Result<(), String> {
    let root = "github.com/Test/Legacy";
    let dependency = "github.com/Test/Shared";
    let mut legacy = manifest(root, "1.0.0", &[("github.com/Test/Shared#client", "2.0.0")]);
    legacy.format_version = 3;
    let support = support_database();
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &[],
        retained: &[],
        pinned_loader: None,
        support: &support,
        manifests: [legacy, manifest(dependency, "2.0.0", &[])]
            .into_iter().map(|m| ((m.tooth.to_ascii_lowercase(), m.version.clone()), Some(m))).collect(),
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    let plan = solver.search(vec![request(root, "1.0.0")], Vec::new()).await?.ok_or("missing solution")?;
    assert_eq!(plan[0].dependencies, [PackageId::parse(dependency)?]);
    assert_eq!(installation_order(&plan)?[0].id.path, dependency);
    assert!(!edge_matches(&PackageId::parse("github.com/Test/Shared#client")?, false, &PackageId::parse(dependency)?, 4));
    Ok(())
}

#[tokio::test]
async fn selected_updates_bind_to_each_other_before_reusing_dependencies() -> Result<(), String> {
    let dependent = "github.com/Test/Dependent";
    let dependency = "github.com/Test/Shared";
    let mut legacy = manifest(dependent, "2.0.0", &[("github.com/Test/Shared#client", ">=1.0.0")]);
    legacy.format_version = 3;
    let installed = [InstalledPackage { id: PackageId::parse(dependency)?, version: "1.0.0".into() }];
    let retained = [InstalledConstraints { owner: installed[0].id.clone(), manifest_format: Some(4), requirements: Vec::new() }];
    let support = support_database();
    let mut solver = Solver {
        game_version: "1.26.20.4",
        installed: &installed,
        retained: &retained,
        pinned_loader: None,
        support: &support,
        manifests: [legacy, manifest(dependency, "2.0.0", &[])].into_iter()
            .map(|m| ((m.tooth.to_ascii_lowercase(), m.version.clone()), Some(m))).collect(),
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    let roots = [dependency, dependent].into_iter().map(|id| PendingPackage {
        explicit: true,
        explicit_version: Some("2.0.0".into()),
        ..request(id, "2.0.0")
    }).collect();
    let plan = solver.search(roots, Vec::new()).await?.ok_or("missing solution")?;
    let ordered = installation_order(&plan)?;
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id.path, dependency);
    assert!(ordered.iter().all(|package| package.disposition == PackageDisposition::Install && package.manifest.version == "2.0.0"));
    Ok(())
}
