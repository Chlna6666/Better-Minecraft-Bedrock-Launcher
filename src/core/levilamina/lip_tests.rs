use super::*;

#[test]
fn go_proxy_path_escapes_uppercase_letters() {
    assert_eq!(
        go_proxy_path("github.com/LiteLDev/PreLoader"),
        "github.com/!lite!l!dev/!pre!loader"
    );
}

#[test]
fn version_requirement_accepts_lip_comparator_sequence() {
    assert!(version_matches("26.10.9", ">=26.10.0 <26.20.0"));
}

#[test]
fn version_requirement_rejects_other_minor_series() {
    assert!(!version_matches("26.20.1", "26.10.*"));
}

#[test]
fn package_id_preserves_client_variant() {
    let package =
        PackageId::parse("github.com/LiteLDev/LeviLamina#client").expect("valid package id");

    assert_eq!(package.variant, "client");
}

#[test]
fn format3_resolves_release_placeholder_in_dependencies() -> Result<(), String> {
    let dependency = "github.com/Test/Mod#client_quickjs";
    let manifest = PackageManifest {
        format_version: LIP_FORMAT_VERSION,
        format_uuid: LIP_FORMAT_UUID.into(),
        source_commit: None,
        tooth: "github.com/Test/Mod".into(),
        version: "0.22.4".into(),
        info: PackageInfo::default(),
        variants: vec![PackageVariant {
            label: "client".into(),
            platform: "win-x64".into(),
            dependencies: HashMap::from([(dependency.into(), "{{version}}".into())]),
            ..PackageVariant::default()
        }],
    };
    let variant = manifest.select_variant("client")?;
    assert_eq!(variant.dependencies[dependency], "0.22.4");
    assert!(version_matches("0.22.4", &variant.dependencies[dependency]));
    Ok(())
}

#[test]
fn format4_default_variant_selects_only_client() -> Result<(), String> {
    let manifest = parse_toml(r#"
format = 4
id = "github.com/Test/Mod"
version = "1.2.3"
[[variants.""]]
side = "server"
platform = "win-x64"
[variants."".deps]
"github.com/Test/Server" = "1.0.0"
[[variants.""]]
side = "client"
platform = "win-x64"
[variants."".deps]
"github.com/LiteLDev/LeviLamina" = ">26.60.8 <26.61.0"
[[variants."".assets]]
type = "zip"
urls = ["https://{{id}}/releases/download/v{{version}}/client.zip"]
place = [{ src = "mod/", dest = "mods/mod/" }]
"#)?;
    let variant = manifest.select_variant("")?;
    assert_eq!(variant.dependencies.len(), 1);
    assert_eq!(variant.assets[0].urls[0], "https://github.com/Test/Mod/releases/download/v1.2.3/client.zip");
    assert_eq!(variant.assets[0].placements[0].kind, PlacementKind::Dir);
    assert!(manifest.select_variant("client").is_err());
    Ok(())
}

#[test]
fn format4_rejects_unsafe_placement() {
    assert!(parse_toml(r#"
format = 4
id = "github.com/Test/Mod"
version = "1.0.0"
[[variants.""]]
side = "client"
platform = "win-x64"
[[variants."".assets]]
type = "zip"
urls = ["https://example.com/mod.zip"]
place = [{ src = "mod.dll", dest = "../mod.dll" }]
"#).is_err());
}

#[test]
fn format4_templates_accept_whitespace_without_evaluating_expressions() -> Result<(), String> {
    let source = r#"
format = 4
id = "github.com/Test/Mod"
version = "1.0.0"
[[variants.""]]
side = "client"
platform = "win-x64"
[[variants."".assets]]
type = "zip"
urls = ["https://{{ id }}/releases/download/v{{ version }}/mod.zip"]
place = [{ src = "mod.dll", dest = "mods/mod.dll" }]
"#;
    let manifest = parse_toml(source)?;
    assert_eq!(manifest.select_variant("")?.assets[0].urls[0], "https://github.com/Test/Mod/releases/download/v1.0.0/mod.zip");
    assert!(parse_toml(&source.replace("{{ version }}", "{{ version | string.upcase }}")).is_err());
    Ok(())
}
