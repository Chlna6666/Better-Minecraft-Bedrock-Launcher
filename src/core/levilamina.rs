use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

mod archive;
mod identity;
mod install;
mod installation_state;
mod lip;
mod planner;
pub(crate) mod updates;
pub(crate) mod support;

pub use install::{
    LeviLaminaInstallHandle, LeviLaminaInstallRequest, LeviLaminaInstallStage,
    LeviLaminaInstallation, inspect_installation, start_install,
    start_install_under_parent_when_game_ready, start_uninstall,
};
pub(crate) use install::{LeviLaminaInstallSnapshot, start_install_under_parent, start_mod_update};
pub use installation_state::{PackageRegistration, registrations};
pub(crate) use installation_state::{ModRegistrationIndex, ModRemoval, mod_registration_index, remove_registered_mods, set_registered_mod_enabled};

mod registry;
const API_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
#[derive(Default)]
struct IndexCache {
    generation: u64,
    bypass_disk: bool,
    index: Option<LeviLaminaIndexResult>,
}

impl IndexCache {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.bypass_disk = true;
        self.index = None;
    }

    fn publish(&mut self, generation: u64, index: LeviLaminaIndexResult) -> bool {
        if self.generation != generation {
            return false;
        }
        self.index = Some(index);
        self.bypass_disk = false;
        true
    }
}

static INDEX_CACHE: Lazy<Mutex<IndexCache>> = Lazy::new(|| Mutex::new(IndexCache::default()));
static INDEX_REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeviLaminaModEntry {
    pub package_id: String,
    pub name: String,
    pub description: String,
    pub avatar_url: String,
    pub stargazer_count: u32,
    pub updated_at: String,
    pub tags: Vec<String>,
    pub client_versions: Vec<String>,
    pub all_versions: Vec<String>,
    pub version_dependencies: HashMap<String, HashMap<String, String>>,
    pub downloads: u64,
    pub game_versions: Vec<String>,
    pub index_dependencies: HashMap<String, String>,
    pub client_variants: HashMap<String, Vec<ClientVariant>>,
    #[serde(default)]
    pub release_formats: HashMap<String, u32>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub readmes: Vec<ReadmeDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadmeDescriptor {
    pub file: String,
    #[serde(default)]
    pub lang: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientVariant {
    pub label: String,
    pub dependencies: HashMap<String, String>,
}

pub use registry::{mod_detail, mod_readme};

pub fn client_variant_for_loader<'a>(
    entry: &'a LeviLaminaModEntry,
    release: &str,
    loader_version: &str,
) -> Option<&'a ClientVariant> {
    entry.client_variants.get(release)?.iter().find(|variant| {
        dependencies_support_loader(&variant.dependencies, loader_version)
    })
}

fn dependencies_support_loader(deps: &HashMap<String, String>, loader_version: &str) -> bool {
    deps.iter()
        .filter(|(id, _)| id.split('#').next().is_some_and(|id| id.eq_ignore_ascii_case("github.com/LiteLDev/LeviLamina")))
        .all(|(_, requirement)| lip::version_matches(loader_version, requirement))
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeviLaminaIndexResult {
    pub loader_versions: Vec<String>,
    pub client_mods: Vec<LeviLaminaModEntry>,
}

/// Simple semver-aware comparator for version sorting (descending).
pub fn compare_version_desc(a: &str, b: &str) -> std::cmp::Ordering {
    if let (Some(a), Some(b)) = (lip::parse_version(a), lip::parse_version(b)) {
        return b.cmp(&a);
    }
    let parse_v = |v: &str| {
        let clean = v.trim_start_matches('v').split('-').next().unwrap_or(v);
        let parts: Vec<u64> = clean
            .split('.')
            .map(|s| s.parse::<u64>().unwrap_or(0))
            .collect();
        parts
    };
    let va = parse_v(a);
    let vb = parse_v(b);
    vb.cmp(&va).then_with(|| b.cmp(a))
}

async fn fetch_levilamina_index() -> Result<LeviLaminaIndexResult, String> {
    registry::fetch_index().await
}

fn api_cache_path() -> PathBuf {
    crate::utils::file_ops::levilamina_api_cache_dir().join("levimc-mods-v4.json")
}

async fn read_api_cache() -> Option<LeviLaminaIndexResult> {
    let path = api_cache_path();
    match crate::tasks::runtime::blocking::run_io(move || {
        crate::core::api_cache::read_fresh(&path, API_CACHE_TTL)
    })
    .await
    {
        Ok(cache) => cache,
        Err(error) => {
            tracing::warn!(%error, "LeviLamina API cache read worker failed");
            None
        }
    }
}

async fn write_api_cache(index: LeviLaminaIndexResult) {
    let path = api_cache_path();
    if let Err(error) =
        crate::tasks::runtime::blocking::run_io(move || crate::core::api_cache::write(&path, &index))
            .await
    {
        tracing::warn!(%error, "LeviLamina API cache write worker failed");
    }
}

/// Invalidate the current catalog generation. Disk cleanup runs on the
/// next explicit catalog request, not on the UI thread.
pub fn clear_cache() {
    INDEX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .invalidate();
    registry::clear_details();
}

/// Return the current catalog, coalescing concurrent loads. A refresh that
/// arrives during I/O invalidates that result before it can be published.
pub(crate) async fn cached_catalog() -> Option<LeviLaminaIndexResult> {
    let cached = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()).index.clone();
    if cached.is_some() { return cached; }
    read_api_cache().await
}

/// Read a new public index even if the process/disk snapshot is still fresh.
/// Keep the prior snapshot (including the disk copy) until success.
pub(crate) async fn refresh_catalog() -> Result<LeviLaminaIndexResult, String> {
    let _request = INDEX_REQUEST.lock().await;
    loop {
        let generation = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()).generation;
        let index = fetch_levilamina_index().await?;
        if INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()).generation != generation { continue; }
        write_api_cache(index.clone()).await;
        if INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()).publish(generation, index.clone()) {
            return Ok(index);
        }
    }
}

pub async fn package_index() -> Result<LeviLaminaIndexResult, String> {
    let _request = INDEX_REQUEST.lock().await;
    loop {
        let (generation, bypass_disk) = {
            let cache = INDEX_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(index) = &cache.index {
                return Ok(index.clone());
            }
            (cache.generation, cache.bypass_disk)
        };
        let cached = if bypass_disk {
            let path = api_cache_path();
            match crate::tasks::runtime::blocking::run_io(move || crate::core::api_cache::remove(&path)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "LeviLamina API cache removal failed"),
                Err(error) => tracing::warn!(%error, "LeviLamina API cache removal worker failed"),
            }
            None
        } else {
            read_api_cache().await
        };
        let from_network = cached.is_none();
        let result = match cached {
            Some(index) => Ok(index),
            None => fetch_levilamina_index().await,
        };
        if INDEX_CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).generation != generation {
            continue;
        }
        let index = result?;
        if from_network {
            write_api_cache(index.clone()).await;
        }
        let published = INDEX_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .publish(generation, index.clone());
        if published {
            return Ok(index);
        }
        // A refresh during the disk write leaves bypass_disk set. The next
        // iteration removes the old generation's disk cache before fetching.
    }
}

pub fn mod_matches_loader_version(
    mod_entry: &LeviLaminaModEntry,
    target_loader: &str,
    target_loader_version: &str,
) -> bool {
    let loader_match = if target_loader.is_empty()
        || target_loader == "全部"
        || target_loader == "全部加载器"
        || target_loader == "All"
    {
        true
    } else if target_loader == "LeviLamina" {
        mod_entry
            .tags
            .iter()
            .any(|t| t.to_lowercase().contains("levilamina"))
            || mod_entry.index_dependencies.keys().any(|id| id.split('#').next().is_some_and(|id| id.eq_ignore_ascii_case("github.com/LiteLDev/LeviLamina")))
            || mod_entry
                .version_dependencies
                .values()
                .any(|deps| deps.keys().any(|k| k.to_lowercase().contains("levilamina")))
    } else {
        let loader_lower = target_loader.to_lowercase();
        mod_entry
            .tags
            .iter()
            .any(|t| t.to_lowercase().contains(&loader_lower))
            || mod_entry.version_dependencies.values().any(|deps| {
                deps.keys()
                    .any(|k| k.to_lowercase().contains(&loader_lower))
            })
    };

    if !loader_match {
        return false;
    }

    if target_loader_version.is_empty()
        || target_loader_version == "全部"
        || target_loader_version == "全部版本"
        || target_loader_version == "All"
    {
        return true;
    }

    mod_entry
        .client_versions
        .iter()
        .any(|release| mod_release_supports_loader(mod_entry, release, target_loader_version))
}

#[must_use]
pub fn mod_release_supports_loader(
    mod_entry: &LeviLaminaModEntry,
    release: &str,
    loader_version: &str,
) -> bool {
    if !mod_entry
        .client_versions
        .iter()
        .any(|version| version == release)
    {
        return false;
    }
    if mod_entry.client_variants.contains_key(release) {
        return client_variant_for_loader(mod_entry, release, loader_version).is_some();
    }
    mod_entry
        .version_dependencies
        .get(release)
        .into_iter()
        .flat_map(std::collections::HashMap::iter)
        .filter(|(package_id, _)| {
            package_id
                .split_once('#')
                .map_or(package_id.as_str(), |(path, _)| path)
                .eq_ignore_ascii_case("github.com/LiteLDev/LeviLamina")
        })
        .all(|(_, requirement)| lip::version_matches(loader_version, requirement))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_index_generation_cannot_publish() {
        let mut cache = IndexCache::default();
        let generation = cache.generation;
        let index = LeviLaminaIndexResult {
            loader_versions: Vec::new(),
            client_mods: Vec::new(),
        };
        cache.invalidate();
        assert!(!cache.publish(generation, index.clone()));
        assert!(cache.index.is_none());
        assert!(cache.bypass_disk);
        assert!(cache.publish(cache.generation, index));
        assert!(!cache.bypass_disk);
    }

    #[test]
    fn test_compare_version_desc() {
        assert_eq!(
            compare_version_desc("26.20.4", "26.10.9"),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_version_desc("1.9.7", "26.10.0"),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn test_mod_matches_loader_version() {
        let mut deps = HashMap::new();
        let mut ver_deps = HashMap::new();
        deps.insert(
            "github.com/LiteLDev/LeviLamina#client".to_string(),
            ">=26.10.0 <26.20.0".to_string(),
        );
        ver_deps.insert("1.0.0".to_string(), deps);

        let mod_entry = LeviLaminaModEntry {
            package_id: "github.com/test/mod".to_string(),
            name: "Test Mod".to_string(),
            description: "A test client mod".to_string(),
            avatar_url: "".to_string(),
            stargazer_count: 5,
            updated_at: "2026-07-23".to_string(),
            tags: vec!["platform:levilamina".to_string(), "type:client".to_string()],
            client_versions: vec!["1.0.0".to_string()],
            all_versions: vec!["1.0.0".to_string()],
            version_dependencies: ver_deps,
            ..Default::default()
        };

        assert!(mod_matches_loader_version(&mod_entry, "全部", "全部版本"));
        assert!(mod_matches_loader_version(
            &mod_entry,
            "LeviLamina",
            "26.10.9"
        ));
        assert!(!mod_matches_loader_version(
            &mod_entry,
            "LeviLamina",
            "1.8.0"
        ));
    }

    #[test]
    fn mod_release_checks_levilamina_dependency_range() {
        let mut version_dependencies = HashMap::new();
        version_dependencies.insert(
            "26.20.0".to_string(),
            HashMap::from([(
                "github.com/LiteLDev/LeviLamina#client".to_string(),
                ">=26.20.0 <26.30.0".to_string(),
            )]),
        );
        let mod_entry = LeviLaminaModEntry {
            package_id: "github.com/example/mod".to_string(),
            name: "Example".to_string(),
            description: String::new(),
            avatar_url: String::new(),
            stargazer_count: 0,
            updated_at: String::new(),
            tags: vec!["type:client".to_string()],
            client_versions: vec!["26.20.0".to_string()],
            all_versions: vec!["26.20.0".to_string()],
            version_dependencies,
            ..Default::default()
        };

        assert!(mod_release_supports_loader(
            &mod_entry, "26.20.0", "26.20.7"
        ));
        assert!(!mod_release_supports_loader(
            &mod_entry, "26.20.0", "26.50.0"
        ));
    }
}
