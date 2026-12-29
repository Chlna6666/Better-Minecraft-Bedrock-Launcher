use std::collections::VecDeque;
mod catalog;
pub(crate) use catalog::{Browser, Catalog, Query, Sort, catalog};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::downloads::verified::Request;

const ORIGIN: &str = "https://bmcbl-plugin.chlna6666.com";
const MAX_DETAIL_BYTES: usize = 2 * 1024 * 1024;
type ReadmeKey = (String, String, String, String);
type CachedReadme = (ReadmeKey, Instant, Arc<ProjectPackage>);

#[derive(Debug)]
pub(crate) enum ProjectError {
    ApiVersion(String),
    Unavailable(String),
}

impl From<String> for ProjectError {
    fn from(error: String) -> Self {
        Self::Unavailable(error)
    }
}

pub(crate) struct ProjectPackage {
    pub(crate) manifest: super::manifest::PluginManifest,
    pub(crate) readme: Option<String>,
    pub(crate) filename: String,
    pub(crate) size: u64,
}
static READMES: Mutex<VecDeque<CachedReadme>> = Mutex::new(VecDeque::new());

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Plugin {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) publisher: String,
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) category: Option<String>,
    pub(crate) version: String,
    /// Downloads of .bmcblx plugin packages, excluding platform-specific
    /// native libraries. Preserve the existing registry JSON field name.
    #[serde(default, rename = "github_download_count")]
    pub(crate) package_download_count: Option<u64>,
    /// Stargazers on the plugin's own GitHub repository, if available.
    #[serde(default)]
    pub(crate) github_star_count: Option<u64>,
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    pub(crate) repository: String,
    pub(crate) release_tag: String,
    #[serde(default)]
    pub(crate) icon_url: Option<String>,
    #[serde(skip)]
    pub(crate) revision: String,
}

fn safe_component(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}
fn safe_repository(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(owner, repo)| safe_component(owner) && safe_component(repo))
}
impl Plugin {
    pub(crate) fn icon_url(&self) -> Option<String> {
        let raw = self.icon_url.as_deref()?;
        if !safe_repository(&self.repository) || !safe_component(&self.release_tag) {
            return None;
        }
        let tail = raw.strip_prefix(&format!(
            "https://raw.githubusercontent.com/{}/",
            self.repository
        ))?;
        let (revision, path) = tail.split_once('/')?;
        if revision != self.release_tag
            || path.len() > 512
            || !path.ends_with(".png")
            || !path.split('/').all(safe_component)
        {
            return None;
        }
        Some(raw.to_owned())
    }
}

#[derive(Deserialize)]
struct Detail {
    schema_version: u32,
    api_version: String,
    repository: String,
    release_tag: String,
    id: String,
    version: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    filename: String,
    sha256: String,
    size: u64,
    sources: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Source {
    Edgeone {
        path: String,
    },
    Github {
        url: String,
    },
    #[serde(other)]
    Other,
}

pub(crate) async fn project(
    id: String,
    version: String,
    locale: String,
    revision: String,
) -> Result<Arc<ProjectPackage>, ProjectError> {
    let mut key = (
        id.clone(),
        version.clone(),
        locale.clone(),
        revision.clone(),
    );
    {
        let mut cache = READMES.lock().unwrap_or_else(|error| error.into_inner());
        cache.retain(|(_, time, _)| time.elapsed() < Duration::from_secs(600));
        if let Some((_, _, document)) = cache.iter().find(|(cached, _, _)| cached == &key) {
            return Ok(document.clone());
        }
    }
    let (request, resolved_revision) = checked_package(&id, &version, &revision).await?;
    key.3 = resolved_revision;
    let filename = request.filename.clone();
    let size = request.size;
    let path = crate::downloads::verified::fetch(request).await?;
    let (manifest, readme) = crate::tasks::runtime::blocking::run_io(move || {
        super::manifest::read_catalog_project(&path, &id, &version, &locale)
            .map_err(|error| error.to_string())
    })
    .await??;
    let project = Arc::new(ProjectPackage {
        manifest,
        readme,
        filename,
        size,
    });
    let mut cache = READMES.lock().unwrap_or_else(|error| error.into_inner());
    cache.retain(|(cached, _, _)| cached != &key);
    if cache.len() >= 16 {
        cache.pop_front();
    }
    cache.push_back((key, Instant::now(), project.clone()));
    Ok(project)
}

pub(crate) async fn package(id: &str, version: &str, revision: &str) -> Result<Request, String> {
    checked_package(id, version, revision)
        .await
        .map(|(request, _)| request)
        .map_err(|error| match error {
            ProjectError::ApiVersion(version) => format!("插件 API {version} 不兼容"),
            ProjectError::Unavailable(error) => error,
        })
}

async fn checked_package(
    id: &str,
    version: &str,
    revision: &str,
) -> Result<(Request, String), ProjectError> {
    super::manifest::validate_plugin_id(id).map_err(|error| error.to_string())?;
    if !crate::downloads::verified::valid_sha256(revision) {
        return Err("插件目录修订号无效".to_owned().into());
    }
    let (bytes, revision) = catalog::detail(id, revision).await?;
    Ok((request_for_detail(id, version, decode(&bytes)?)?, revision))
}

fn request_for_detail(id: &str, version: &str, detail: Detail) -> Result<Request, ProjectError> {
    if detail.schema_version != 1 || detail.id != id || detail.version != version {
        return Err(ProjectError::Unavailable("目录已更新，请刷新后重试".into()));
    }
    if detail.api_version != crate::plugins::manifest::CURRENT_API_VERSION {
        return Err(ProjectError::ApiVersion(detail.api_version));
    }
    let asset = detail
        .assets
        .into_iter()
        .find(|asset| asset.filename.ends_with(".bmcblx"))
        .ok_or_else(|| ProjectError::Unavailable("该版本未发布插件包".into()))?;
    if !safe_repository(&detail.repository)
        || !safe_component(&detail.release_tag)
        || !safe_component(&asset.filename)
        || !crate::downloads::verified::valid_sha256(&asset.sha256)
        || asset.size == 0
    {
        return Err("插件目录包描述无效".to_owned().into());
    }
    let expected = format!(
        "https://github.com/{}/releases/download/{}/{}",
        detail.repository, detail.release_tag, asset.filename
    );
    let mut urls = Vec::new();
    for source in asset.sources {
        match source {
            Source::Edgeone { path }
                if path == format!("/downloads/official/{id}/{}.bmcblx", asset.sha256) =>
            {
                urls.push(format!("{ORIGIN}{path}"));
            }
            Source::Github { url } if url == expected => urls.push(url),
            _ => {}
        }
    }
    if urls.is_empty() {
        return Err("插件包没有可信的下载来源".to_owned().into());
    }
    Ok(Request {
        urls,
        filename: asset.filename,
        sha256: asset.sha256,
        size: asset.size,
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn decode<T: serde::de::DeserializeOwned>(data: &[u8]) -> Result<T, String> {
    serde_json::from_slice(data).map_err(|error| format!("插件目录 JSON 无效：{error}"))
}

#[cfg(test)]
mod tests {
    use super::{Detail, Plugin, request_for_detail};

    #[test]
    fn registry_summary_accepts_optional_tags_and_package_downloads() {
        let mut summary = serde_json::json!({
            "id": "test-tools",
            "name": "Test Tools",
            "publisher": "BMCBL",
            "status": "official",
            "description": "",
            "version": "0.1.0", "repository":"BMCBL/Test", "release_tag":"v0.1.0",
        });
        let previous = serde_json::from_value::<Plugin>(summary.clone()).unwrap();
        assert!(previous.tags.is_empty());
        assert_eq!(previous.package_download_count, None);
        assert_eq!(previous.github_star_count, None);
        summary["tags"] = serde_json::json!(["networking", "p2p"]);
        summary["github_download_count"] = serde_json::json!(0);
        summary["github_star_count"] = serde_json::json!(17);
        let plugin = serde_json::from_value::<Plugin>(summary).unwrap();
        assert_eq!(plugin.tags, ["networking", "p2p"]);
        assert_eq!(plugin.package_download_count, Some(0));
        assert_eq!(plugin.github_star_count, Some(17));
    }
    #[test]
    fn icon_is_pinned_to_its_advertised_release_and_repository() {
        let mut plugin: Plugin = serde_json::from_value(serde_json::json!({
            "id":"tool","name":"Tool","description":"","publisher":"Example","status":"community",
            "repository":"Example/Tool","release_tag":"v1.0.0","version":"1.0.0"
        }))
        .unwrap();
        for (url, valid) in [
            (
                "https://raw.githubusercontent.com/Example/Tool/v1.0.0/art/icon.png",
                true,
            ),
            (
                "https://raw.githubusercontent.com/Other/Tool/v1.0.0/icon.png",
                false,
            ),
            (
                "https://raw.githubusercontent.com/Example/Tool/main/icon.png",
                false,
            ),
            (
                "https://raw.githubusercontent.com/Example/Tool/v1.0.0/../other/icon.png",
                false,
            ),
            (
                "https://raw.githubusercontent.com/Example/Tool/v1.0.0/icon.png?name=a.png",
                false,
            ),
            ("http://127.0.0.1/icon.png", false),
            ("data:image/png;base64,AA", false),
        ] {
            plugin.icon_url = Some(url.into());
            assert_eq!(plugin.icon_url().is_some(), valid, "{url}");
        }
    }

    #[test]
    fn refreshed_detail_cannot_select_another_version_or_plugin() {
        let data = serde_json::json!({
            "id":"a","version":"1.0.1","api_version":crate::plugins::manifest::CURRENT_API_VERSION,
            "schema_version":1,"repository":"BMCBL/Example","release_tag":"v1.0.1","assets":[
                {"filename":"test.bmcblx","sha256":"b".repeat(64),"size":123,
                 "sources":[{"type":"github","url":"https://github.com/BMCBL/Example/releases/download/v1.0.1/test.bmcblx"}]}
            ]
        });
        for (id, version) in [("a", "1.0.0"), ("b", "1.0.1")] {
            assert!(
                request_for_detail(
                    id,
                    version,
                    serde_json::from_value::<Detail>(data.clone()).unwrap()
                )
                .is_err()
            );
        }
        assert!(request_for_detail("a", "1.0.1", serde_json::from_value(data).unwrap()).is_ok());
    }
}
