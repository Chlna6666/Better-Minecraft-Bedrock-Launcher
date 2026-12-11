//! LeviMC v4 catalog: compact summaries first, version details on demand.
use std::{collections::HashMap, sync::{Arc, Mutex}};
use once_cell::sync::Lazy;
use serde::Deserialize;
use tokio::sync::OnceCell;

use super::{ClientVariant, LeviLaminaIndexResult, LeviLaminaModEntry, ReadmeDescriptor, compare_version_desc};
use crate::http::proxy::clients::client;

const API: &str = "https://levimc.org/api/v4/mods";
const LOADER: &str = "github.com/LiteLDev/LeviLamina";
const DETAIL_CACHE_LIMIT: usize = 64;
type DetailCell = Arc<OnceCell<Arc<Detail>>>;
static DETAILS: Lazy<Mutex<HashMap<String, DetailCell>>> = Lazy::new(|| Mutex::new(HashMap::new()));

#[derive(Deserialize)]
struct Index {
    mods: Vec<Summary>,
}

#[derive(Deserialize)]
struct Summary {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    logo: String,
    #[serde(default)]
    stars: u32,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    updated: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    side: Vec<String>,
    #[serde(default)]
    platform: Vec<String>,
    #[serde(default, rename = "gameVersions")]
    game_versions: Vec<String>,
    #[serde(default)]
    deps: HashMap<String, String>,
}

#[derive(Clone, Deserialize)]
struct Detail {
    id: String,
    versions: Vec<Release>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    readmes: Vec<Readme>,
}

#[derive(Deserialize)]
struct UpdateDetail {
    id: String,
    #[serde(default)]
    name: String,
    versions: Vec<Release>,
}

#[derive(Clone, Deserialize)]
struct Readme {
    #[serde(flatten)]
    descriptor: ReadmeDescriptor,
    #[serde(default)]
    text: String,
}

#[derive(Clone, Deserialize)]
struct Release {
    version: String,
    #[serde(default, rename = "releaseUrl")]
    release_url: String,
    #[serde(default)]
    format: Option<u32>,
    #[serde(default, rename = "manifestUrl")]
    manifest_url: String,
    #[serde(default)]
    variants: HashMap<String, Vec<Variant>>,
}

#[derive(Clone, Deserialize)]
struct Variant {
    #[serde(default)]
    side: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    deps: HashMap<String, String>,
}

fn windows_platform(platform: &str) -> bool {
    platform.trim().eq_ignore_ascii_case("win-x64")
}

fn summary_entry(summary: Summary) -> Option<LeviLaminaModEntry> {
    if !valid_id(&summary.id)
        || summary.id.eq_ignore_ascii_case(LOADER)
        || ["github.com/LiteLDev/levilamina-loc", "github.com/LiteLDev/CrashLogger"].iter().any(|id| summary.id.eq_ignore_ascii_case(id))
        || !summary.side.iter().any(|side| side.trim().eq_ignore_ascii_case("client"))
        || !summary.platform.iter().any(|p| windows_platform(p))
    {
        return None;
    }
    Some(LeviLaminaModEntry {
        package_id: summary.id,
        name: summary.name,
        description: summary.description,
        avatar_url: summary.logo,
        stargazer_count: summary.stars,
        updated_at: summary.updated.split('T').next().unwrap_or_default().to_owned(),
        tags: summary.tags,
        downloads: summary.downloads,
        game_versions: summary.game_versions,
        index_dependencies: summary.deps,
        ..Default::default()
    })
}

async fn request(url: &str) -> Result<reqwest::Response, String> {
    client().map_err(|e| e.to_string())?.get(url).send().await
        .map_err(|e| format!("LeviMC v4 request failed: {e}"))
}

async fn decode_json<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> Result<T, String> {
    response.error_for_status().map_err(|e| format!("LeviMC v4 HTTP error: {e}"))?
        .json().await.map_err(|e| format!("LeviMC v4 JSON error: {e}"))
}

async fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    decode_json(request(url).await?).await
}

pub(super) async fn fetch_index() -> Result<LeviLaminaIndexResult, String> {
    let index: Index = get_json(&format!("{API}/index.json")).await?;
    let mut seen = std::collections::HashSet::new();
    let mut client_mods = index.mods.into_iter().filter_map(summary_entry)
        .filter(|entry| seen.insert(entry.package_id.to_ascii_lowercase())).collect::<Vec<_>>();
    client_mods.sort_by(|a, b| b.stargazer_count.cmp(&a.stargazer_count).then_with(|| a.name.cmp(&b.name)));
    Ok(LeviLaminaIndexResult {
        // The dedicated client version database remains the authority for loader compatibility.
        loader_versions: Vec::new(),
        client_mods,
    })
}

fn apply_detail(mut entry: LeviLaminaModEntry, detail: Detail) -> Result<LeviLaminaModEntry, String> {
    if !detail.id.eq_ignore_ascii_case(&entry.package_id) {
        return Err("LeviMC v4 detail ID mismatch".to_string());
    }
    entry.author = detail.owner.filter(|owner| !owner.trim().is_empty())
        .unwrap_or_else(|| entry.package_id.split('/').nth(1).unwrap_or_default().to_owned());
    entry.license = detail.license.unwrap_or_default();
    entry.readmes = detail.readmes.into_iter().map(|readme| readme.descriptor).collect();
    apply_releases(&mut entry, detail.versions);
    Ok(entry)
}

fn apply_releases(entry: &mut LeviLaminaModEntry, releases: Vec<Release>) {
    entry.client_versions.clear();
    entry.all_versions.clear();
    entry.client_variants.clear();
    entry.release_formats.clear();
    for release in releases {
        let format = release.format.unwrap_or_else(|| {
            if release.manifest_url.ends_with("/lip.toml") { 4 } else { 3 }
        });
        entry.release_formats.insert(release.version.clone(), format);
        let mut candidates = Vec::new();
        for (label, assets) in release.variants {
            // Keep dependencies scoped to the selected side and platform, never merge server assets.
            let mut matching = assets.into_iter().filter(|asset| {
                asset.side.eq_ignore_ascii_case("client") && windows_platform(&asset.platform)
            }).peekable();
            if matching.peek().is_none() {
                continue;
            }
            let mut dependencies = HashMap::new();
            let mut conflict = false;
            for asset in matching {
                for (id, requirement) in asset.deps {
                    if dependencies.get(&id).is_some_and(|old| old != &requirement) {
                        conflict = true;
                    }
                    dependencies.insert(id, requirement);
                }
            }
            if !conflict {
                candidates.push(ClientVariant { label, dependencies });
            }
        }
        if !candidates.is_empty() {
            candidates.sort_by(|a, b| (b.label == "client").cmp(&(a.label == "client")).then_with(|| a.label.cmp(&b.label)));
            entry.client_versions.push(release.version.clone());
            entry.client_variants.insert(release.version.clone(), candidates);
        }
        entry.all_versions.push(release.version);
    }
    entry.client_versions.sort_by(|a, b| compare_version_desc(a, b));
    entry.client_versions.dedup();
    entry.all_versions.sort_by(|a, b| compare_version_desc(a, b));
    entry.all_versions.dedup();
}

fn valid_id(id: &str) -> bool {
    let parts = id.split('/').collect::<Vec<_>>();
    parts.len() == 3 && parts[0] == "github.com" && parts[1..].iter().all(|part| {
        !part.is_empty() && *part != "." && *part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

pub async fn mod_detail(entry: LeviLaminaModEntry) -> Result<LeviLaminaModEntry, String> {
    let detail = detail(&entry.package_id).await?;
    apply_detail(entry, clone_metadata(&detail))
}

fn clone_metadata(detail: &Detail) -> Detail {
    Detail {
        id: detail.id.clone(), owner: detail.owner.clone(), license: detail.license.clone(),
        versions: detail.versions.clone(),
        readmes: detail.readmes.iter().map(|readme| Readme {
            descriptor: readme.descriptor.clone(), text: String::new(),
        }).collect(),
    }
}

/// An explicit update check reads the current release data without clearing the browsing cache.
pub(super) async fn update_detail(package_id: &str) -> Result<Option<(LeviLaminaModEntry, HashMap<String, String>)>, String> {
    if !valid_id(package_id) {
        return Ok(None);
    }
    let response = request(&format!("{API}/{package_id}/index.json")).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let mut detail: UpdateDetail = decode_json(response).await?;
    if !detail.id.eq_ignore_ascii_case(package_id) {
        return Err("LeviMC v4 detail ID mismatch".to_string());
    }
    let notes = detail.versions.iter_mut().filter_map(|release| {
        let expected = format!("https://{package_id}/releases/tag/v{}", release.version);
        release.release_url.eq_ignore_ascii_case(&expected)
            .then(|| (release.version.clone(), std::mem::take(&mut release.release_url)))
    }).collect();
    let mut entry = LeviLaminaModEntry {
        package_id: package_id.to_owned(),
        name: detail.name,
        ..Default::default()
    };
    apply_releases(&mut entry, detail.versions);
    Ok(Some((entry, notes)))
}

async fn detail(package_id: &str) -> Result<Arc<Detail>, String> {
    if !valid_id(package_id) {
        return Err("Invalid LeviMC package ID".to_string());
    }
    let key = package_id.to_ascii_lowercase();
    loop {
        let cell = {
            let mut cache = DETAILS.lock().unwrap_or_else(|e| e.into_inner());
            if !cache.contains_key(&key) {
                while cache.len() >= DETAIL_CACHE_LIMIT {
                    let Some(evict) = cache.iter().find_map(|(key, cell)| cell.get().is_some().then(|| key.clone())) else {
                        // Never detach an in-flight request solely for capacity.
                        break;
                    };
                    cache.remove(&evict);
                }
            }
            cache.entry(key.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let result = cell.get_or_try_init(|| async {
            let mut detail: Detail = get_json(&format!("{API}/{package_id}/index.json")).await?;
            if !detail.id.eq_ignore_ascii_case(package_id) {
                return Err("LeviMC v4 detail ID mismatch".to_string());
            }
            let mut remaining = 2 * 1024 * 1024_usize;
            for readme in &mut detail.readmes {
                if let Some(bytes) = remaining.checked_sub(readme.text.len()) {
                    remaining = bytes;
                } else {
                    readme.text = String::new();
                }
            }
            Ok(Arc::new(detail))
        }).await;
        let current = {
            let mut cache = DETAILS.lock().unwrap_or_else(|e| e.into_inner());
            let current = cache.get(&key).is_some_and(|current| Arc::ptr_eq(current, &cell));
            if current && result.is_err() {
                // A failed cell must not remain as a permanent empty entry.
                cache.remove(&key);
            }
            current
        };
        if current {
            return result.cloned();
        }
        // Refresh removed the cell while the request was in flight. Retry
        // against the new generation instead of publishing a detached result.
    }
}

/// Reuse the project response for README language switches and reopened details.
pub async fn mod_readme(package_id: &str, filename: &str) -> Result<String, String> {
    let result = detail(package_id).await?;
    let readme = result.readmes.iter().find(|readme| readme.descriptor.file == filename)
        .ok_or("README not found")?;
    if readme.text.trim().is_empty() {
        return Err("README is empty or exceeds the display cache budget".to_string());
    }
    Ok(readme.text.clone())
}

pub(super) fn clear_details() {
    DETAILS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_requires_explicit_client_platform() {
        for platform in ["", "*", "win-*", "win-arm64", "linux-x64"] {
            assert!(!windows_platform(platform));
        }
        assert!(windows_platform("win-x64"));
        let summary: Summary = serde_json::from_str(r#"{"id":"github.com/Test/Mod","side":["client"],"platform":[]}"#).unwrap();
        assert!(summary_entry(summary).is_none());
    }

    #[test]
    fn keeps_only_client_windows_variants_and_their_dependencies() {
        let entry = LeviLaminaModEntry { package_id: "github.com/Test/Mod".into(), ..Default::default() };
        let detail: Detail = serde_json::from_str(r#"{
            "id":"github.com/Test/Mod",
            "versions":[
                {"version":"1.0.0","variants":{"":[{"side":"client","platform":"win-x64"}]}},
                {"version":"2.0.0","variants":{"custom":[
                    {"side":"server","platform":"win-x64","deps":{"github.com/LiteLDev/LeviLamina":"1.0.0"}},
                    {"side":"client","platform":"win-x64","deps":{"github.com/LiteLDev/LeviLamina":">26.60.8 <26.61.0"}},
                    {"side":"client","platform":"linux-x64","deps":{"github.com/LiteLDev/LeviLamina":"1.0.0"}}
                ]}},
                {"version":"3.0.0","variants":{"server":[{"side":"server","platform":"win-x64"}]}}
            ]
        }"#).unwrap();
        let entry = apply_detail(entry, detail).unwrap();
        assert_eq!(entry.client_versions, vec!["2.0.0", "1.0.0"]);
        let variant = super::super::client_variant_for_loader(&entry, "2.0.0", "26.60.10").unwrap();
        assert_eq!(variant.label, "custom");
        assert!(super::super::client_variant_for_loader(&entry, "2.0.0", "1.0.0").is_none());
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;

    #[test]
    fn applies_metadata_without_reusing_stale_catalog_summary() {
        let detail: Detail = serde_json::from_str(r#"{"id":"github.com/Test/Mod","owner":"Test","license":"MIT","readmes":[{"file":"README.md","lang":"en","text":"large body"}],"versions":[]}"#).unwrap();
        let entry = LeviLaminaModEntry {
            package_id: "github.com/test/mod".into(),
            name: "New summary".into(),
            client_versions: vec!["old".into()],
            ..Default::default()
        };
        let entry = apply_detail(entry, detail).unwrap();
        assert_eq!(entry.name, "New summary");
        assert_eq!(entry.author, "Test");
        assert_eq!(entry.license, "MIT");
        assert_eq!(entry.readmes[0].file, "README.md");
        assert!(entry.client_versions.is_empty());
    }
}
