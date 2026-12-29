use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

mod install;
pub(crate) mod releases;

pub use install::{
    NativeModImportItem, NativeModImportRequest, NativeModInstallRequest, start_import,
    start_install,
};

const INDEX_URL: &str = "https://pkg.roundstudio.top/index.json";
const API_CACHE_TTL: Duration = Duration::from_secs(60 * 60);

static INDEX_REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static INDEX_CACHE: Lazy<Mutex<Option<Vec<NativeModEntry>>>> = Lazy::new(|| Mutex::new(None));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeModEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub repository: String,
    pub author: String,
    pub tags: Vec<String>,
    pub files: BTreeMap<String, NativeModFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeModFile {
    pub url: String,
    #[serde(rename = "type")]
    pub file_type: String,
    #[serde(default)]
    pub actions: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct NativeModIndex {
    #[serde(default)]
    packages: Vec<NativeModPackage>,
}

#[derive(Debug, Deserialize)]
struct NativeModPackage {
    id: String,
    #[serde(default)]
    header: NativeModHeader,
    #[serde(default)]
    files: BTreeMap<String, NativeModFile>,
}

#[derive(Debug, Default, Deserialize)]
struct NativeModHeader {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default, alias = "repo", alias = "repository")]
    reop: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// Clears the native-mod catalog and its current disk cache so the next UI load fetches the index.
pub fn clear_cache() {
    let mut cache = INDEX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = None;
    if let Err(error) = crate::core::api_cache::remove(&api_cache_path()) {
        tracing::warn!(%error, "native-mod API cache removal failed");
    }
}

/// Returns the native-mod catalog cached for the lifetime of this process.
///
/// The catalog is independent from the LeviLamina registry. Failed requests are not cached.
pub(crate) async fn cached_catalog() -> Option<Vec<NativeModEntry>> {
    let cached = INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if cached.is_some() { return cached; }
    read_api_cache().await
}

pub(crate) async fn refresh_catalog() -> Result<Vec<NativeModEntry>, String> {
    let _request = INDEX_REQUEST.lock().await;
    let entries = fetch_index().await?;
    write_api_cache(entries.clone()).await;
    *INDEX_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(entries.clone());
    Ok(entries)
}

pub async fn package_index() -> Result<Vec<NativeModEntry>, String> {
    let _request = INDEX_REQUEST.lock().await;
    if let Some(entries) = INDEX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return Ok(entries);
    }

    if let Some(entries) = read_api_cache().await {
        *INDEX_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(entries.clone());
        return Ok(entries);
    }

    let entries = fetch_index().await?;
    write_api_cache(entries.clone()).await;
    *INDEX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(entries.clone());
    Ok(entries)
}

fn api_cache_path() -> PathBuf {
    crate::utils::file_ops::native_mods_api_cache_dir().join("index.json")
}

async fn read_api_cache() -> Option<Vec<NativeModEntry>> {
    let path = api_cache_path();
    match crate::tasks::runtime::blocking::run_io(move || {
        crate::core::api_cache::read_fresh(&path, API_CACHE_TTL)
    })
    .await
    {
        Ok(cache) => cache,
        Err(error) => {
            tracing::warn!(%error, "native-mod API cache read worker failed");
            None
        }
    }
}

async fn write_api_cache(entries: Vec<NativeModEntry>) {
    let path = api_cache_path();
    if let Err(error) = crate::tasks::runtime::blocking::run_io(move || {
        crate::core::api_cache::write(&path, &entries)
    })
    .await
    {
        tracing::warn!(%error, "native-mod API cache write worker failed");
    }
}

async fn fetch_index() -> Result<Vec<NativeModEntry>, String> {
    let client = crate::http::proxy::clients::client().map_err(|error| error.to_string())?;
    let response = client
        .get(INDEX_URL)
        .send()
        .await
        .map_err(|error| format!("请求原生 Mod 索引失败：{error}"))?;
    if !response.status().is_success() {
        return Err(format!("原生 Mod 索引返回错误状态：{}", response.status()));
    }

    let index = response
        .json::<NativeModIndex>()
        .await
        .map_err(|error| format!("解析原生 Mod 索引失败：{error}"))?;
    let mut entries = index
        .packages
        .into_iter()
        .filter(|package| !package.files.is_empty())
        .map(|package| NativeModEntry {
            name: if package.header.name.trim().is_empty() {
                package.id.clone()
            } else {
                package.header.name
            },
            id: package.id,
            description: package.header.description,
            repository: package.header.reop,
            author: package.header.author,
            tags: package.header.tags,
            files: package.files,
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(entries)
}

pub(crate) fn resolve_file_url(
    template: &str,
    release_tag: Option<&str>,
) -> Result<String, String> {
    if !template.contains("{{tag}}") {
        return Ok(template.to_string());
    }
    let tag = release_tag
        .filter(|tag| !tag.trim().is_empty())
        .ok_or_else(|| "请选择原生 Mod 发布版本".to_string())?;
    Ok(template.replace("{{tag}}", tag))
}

fn github_repository(repository: &str) -> Option<String> {
    let url = reqwest::Url::parse(repository).ok()?;
    if url.host_str()? != "github.com" {
        return None;
    }
    let path = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (path.len() >= 2).then(|| format!("{}/{}", path[0], path[1]))
}

#[cfg(test)]
mod tests {
    use super::{NativeModIndex, github_repository, resolve_file_url};

    #[test]
    fn parses_native_mod_index_shape() {
        let index: NativeModIndex = serde_json::from_str(
            r#"{
                "packages": [{
                    "id": "example.Mod",
                    "header": {"name": "Example", "reop": "https://github.com/example/mod"},
                    "files": {"Example.dll": {"url": "https://github.com/example/mod/releases/download/{{tag}}/Example.dll", "type": "native.dll"}}
                }]
            }"#,
        )
        .expect("valid native mod index");
        assert_eq!(index.packages.len(), 1);
        assert_eq!(index.packages[0].files.len(), 1);
    }

    #[test]
    fn extracts_github_repository() {
        assert_eq!(
            github_repository("https://github.com/example/mod"),
            Some("example/mod".into())
        );
        assert_eq!(github_repository("https://example.com/example/mod"), None);
    }

    #[test]
    fn leaves_direct_file_urls_unchanged() {
        let url = resolve_file_url("https://example.com/mod.dll", None)
            .expect("direct URL should not need a release request");
        assert_eq!(url, "https://example.com/mod.dll");
    }

    #[test]
    fn resolves_selected_release_without_falling_back_to_latest() {
        let template = "https://github.com/example/mod/releases/download/{{tag}}/Mod.dll";
        assert_eq!(
            resolve_file_url(template, Some("v1.0")).expect("selected tag"),
            "https://github.com/example/mod/releases/download/v1.0/Mod.dll"
        );
        assert!(resolve_file_url(template, None).is_err());
        assert!(resolve_file_url(template, Some("")).is_err());
    }
}
