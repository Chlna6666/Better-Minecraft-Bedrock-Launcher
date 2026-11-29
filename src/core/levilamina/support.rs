use std::collections::HashMap;
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

use crate::http::proxy::clients::client;

const VERSION_DATABASE_URL: &str =
    "https://raw.githubusercontent.com/LiteLDev/levilamina-client-version-db/refs/heads/main/v2/version-db.json";
const API_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
#[derive(Default)]
struct Cache {
    generation: u64,
    bypass_disk: bool,
    database: Option<Database>,
}

static CACHE: Lazy<Mutex<Cache>> = Lazy::new(|| Mutex::new(Cache::default()));
static REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Database {
    pub format_version: u32,
    #[serde(default)]
    pub versions: HashMap<String, Vec<String>>,
}

impl Database {
    fn validate(&self) -> Result<(), String> {
        // The upstream v2 path currently carries schema format_version 1.
        if self.format_version != 1 || self.versions.is_empty() {
            return Err(format!("不支持或为空的 LeviLamina 版本数据库: {}", self.format_version));
        }
        Ok(())
    }

    /// Returns every loader version published by the compatibility database, sorted newest first.
    #[must_use]
    pub fn all_loader_versions(&self) -> Vec<String> {
        let mut versions = self
            .versions
            .values()
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        versions.sort_by(|left, right| super::compare_version_desc(left, right));
        versions.dedup();
        versions
    }

    #[must_use]
    pub fn loader_versions(&self, game_version: &str) -> Vec<String> {
        loader_versions_for_game(&self.versions, game_version)
    }

    #[must_use]
    pub fn supports_loader(&self, game_version: &str, loader_version: &str) -> bool {
        self.loader_versions(game_version)
            .iter()
            .any(|version| version == loader_version)
    }

    #[must_use]
    pub fn supports_game(&self, game_version: &str) -> bool {
        !self.loader_versions(game_version).is_empty()
    }
}

async fn fetch_support_database() -> Result<Database, String> {
    let client = client().map_err(|error| error.to_string())?;
    let response = crate::github::get(&client, VERSION_DATABASE_URL)
        .await
        .map_err(|error| format!("获取 LeviLamina 版本数据库失败: {error}"))?;
    let mut database = response
        .json::<Database>()
        .await
        .map_err(|error| format!("解析 LeviLamina 版本数据库失败: {error}"))?;
    database.validate()?;
    for versions in database.versions.values_mut() {
        versions.sort_by(|left, right| super::compare_version_desc(left, right));
        versions.dedup();
    }
    Ok(database)
}

fn api_cache_path() -> PathBuf {
    crate::utils::file_ops::levilamina_api_cache_dir().join("version-db.json")
}

async fn read_api_cache() -> Option<Database> {
    let path = api_cache_path();
    match crate::tasks::runtime::blocking::run_io(move || {
        crate::core::api_cache::read_fresh(&path, API_CACHE_TTL)
    })
    .await
    {
        Ok(cache) => cache.filter(|database: &Database| database.validate().is_ok()),
        Err(error) => {
            tracing::warn!(%error, "LeviLamina support API cache read worker failed");
            None
        }
    }
}

async fn write_api_cache(database: Database) {
    let path = api_cache_path();
    if let Err(error) = crate::tasks::runtime::blocking::run_io(move || {
        crate::core::api_cache::write(&path, &database)
    })
    .await
    {
        tracing::warn!(%error, "LeviLamina support API cache write worker failed");
    }
}

/// Invalidate the snapshot without filesystem I/O on the caller's thread.
pub fn clear_cache() {
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    cache.generation = cache.generation.wrapping_add(1);
    cache.bypass_disk = true;
    cache.database = None;
}

/// Coalesce explicit database loads and reject stale publication after refresh.
pub async fn database() -> Result<Database, String> {
    let _request = REQUEST.lock().await;
    loop {
        let (generation, bypass_disk) = {
            let cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(database) = &cache.database {
                return Ok(database.clone());
            }
            (cache.generation, cache.bypass_disk)
        };
        let cached = if bypass_disk {
            let path = api_cache_path();
            match crate::tasks::runtime::blocking::run_io(move || crate::core::api_cache::remove(&path)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "LeviLamina support cache removal failed"),
                Err(error) => tracing::warn!(%error, "LeviLamina support cache worker failed"),
            }
            None
        } else {
            read_api_cache().await
        };
        let fetched = cached.is_none();
        let result = match cached {
            Some(database) => Ok(database),
            None => fetch_support_database().await,
        };
        if CACHE.lock().unwrap_or_else(|error| error.into_inner()).generation != generation {
            continue;
        }
        let database = result?;
        if fetched {
            write_api_cache(database.clone()).await;
        }
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if cache.generation == generation {
            cache.database = Some(database.clone());
            cache.bypass_disk = false;
            return Ok(database);
        }
    }
}

#[must_use]
pub fn loader_versions_for_game(
    versions: &HashMap<String, Vec<String>>,
    game_version: &str,
) -> Vec<String> {
    let Some(mut target) = numeric_version(game_version) else {
        return Vec::new();
    };
    // BMCBL's five-component package version appends a zero to the
    // four-component game build recorded by the official database.
    if target.len() == 5 && target.last() == Some(&0) {
        target.pop();
    }
    if target.len() < 2 || target.len() > 4 {
        return Vec::new();
    }
    let mut matches = versions.iter().filter_map(|(game, loaders)| {
        let supported = numeric_version(game)?;
        if supported.len() != 4 {
            return None;
        }
        let matched = supported == target
            || (target.len() < supported.len() && supported.starts_with(&target))
            || supported.strip_prefix(&[1]).is_some_and(|short| {
                // The abbreviated download/catalog form omits the major 1.
                // Never reinterpret a full four-component build as a prefix.
                target.len() <= 3 && short.starts_with(&target)
            });
        matched.then_some(loaders)
    });
    let Some(loaders) = matches.next() else {
        return Vec::new();
    };
    // An abbreviated version is safe only when it selects exactly one build.
    if matches.next().is_some() {
        return Vec::new();
    }
    let mut loaders = loaders.clone();
    loaders.sort_by(|left, right| super::compare_version_desc(left, right));
    loaders.dedup();
    loaders
}

fn numeric_version(version: &str) -> Option<Vec<u64>> {
    version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect()
}

#[cfg(test)]
#[path = "support_tests.rs"]
mod tests;
