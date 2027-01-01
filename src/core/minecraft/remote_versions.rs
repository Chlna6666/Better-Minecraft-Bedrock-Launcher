use crate::core::minecraft::package_architecture::{self, Compatibility, PackageArchitecture};
use crate::config::settings::read;
use crate::http::proxy::clients::client;
use crate::http::request::{GLOBAL_CLIENT, RequestOptions, send};
use crate::utils::file_ops;
use anyhow::{Context as _, Result};
use futures_util::StreamExt as _;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt as _;
use tokio::time::sleep;
use tracing::debug;

const CACHE_TTL: Duration = Duration::from_secs(60 * 60 * 12);
const CACHE_FILE_NAME: &str = "appx_api_cache.json";
// Version 8 binds the selected package architecture to its source and OS capability profile.
const CACHE_SCHEMA_VERSION: u32 = 8;
static REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const REMOTE_VERSIONS_MAX_ATTEMPTS: usize = 3;
const REMOTE_VERSIONS_RETRY_DELAY_MS: u64 = 250;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMinecraftVersion {
    pub version: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub package_version: Option<String>,
    pub package_id: String,
    pub version_type: i32,
    pub version_type_str: String,
    pub build_type: String,
    pub archival_status: Option<i32>,
    pub meta_present: bool,
    pub md5: Option<String>,
    pub is_gdk: bool,
    #[serde(default)]
    pub architecture: PackageArchitecture,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheFile {
    #[serde(default)]
    schema_version: u32,
    ts_unix_ms: u64,
    source_digest: String,
    creation_time: Option<String>,
    versions: Vec<RemoteMinecraftVersion>,
}

fn cache_path() -> PathBuf {
    file_ops::versions_api_cache_dir().join(CACHE_FILE_NAME)
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn remove_legacy_backup_files() {
    for index in 1..=3 {
        let path = file_ops::versions_api_cache_dir().join(format!("appx_api_cache.{index}.json"));
        if let Err(error) = fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "obsolete remote versions cache removal failed");
        }
    }
}

fn read_cache() -> Option<CacheFile> {
    remove_legacy_backup_files();

    fn read_one(path: &PathBuf) -> Option<CacheFile> {
        let raw = fs::read_to_string(path).ok()?;
        let cache: CacheFile = serde_json::from_str(&raw).ok()?;
        (cache.schema_version == CACHE_SCHEMA_VERSION).then_some(cache)
    }

    let path = cache_path();
    if let Some(v) = read_one(&path) {
        return Some(v);
    }

    None
}

fn write_cache(cache: &CacheFile) {
    let path = cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let Ok(raw) = serde_json::to_string(cache) else {
        return;
    };

    // Best-effort atomic replace on Windows: write tmp, then rename into place.
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, raw).is_ok() {
        let _ = fs::remove_file(&path);
        let _ = fs::rename(tmp, path);
    }
}

async fn read_cache_off_thread() -> Option<CacheFile> {
    match crate::tasks::runtime::blocking::run_io(read_cache).await {
        Ok(cache) => cache,
        Err(error) => {
            tracing::warn!(%error, "remote versions cache read worker failed");
            None
        }
    }
}

async fn write_cache_off_thread(cache: CacheFile) {
    if let Err(error) = crate::tasks::runtime::blocking::run_io(move || write_cache(&cache)).await {
        tracing::warn!(%error, "remote versions cache write worker failed");
    }
}

fn parse_version_to_vec_simple(v: &str) -> Vec<u64> {
    v.split(|c| c == '.' || c == '-' || c == '+')
        .map(|seg| {
            let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect()
}

fn compare_versions_desc(a: &str, b: &str) -> std::cmp::Ordering {
    let va = parse_version_to_vec_simple(a);
    let vb = parse_version_to_vec_simple(b);
    let n = std::cmp::max(va.len(), vb.len());
    for i in 0..n {
        let ai = *va.get(i).unwrap_or(&0);
        let bi = *vb.get(i).unwrap_or(&0);
        match bi.cmp(&ai) {
            std::cmp::Ordering::Equal => continue,
            non_eq => return non_eq,
        }
    }
    std::cmp::Ordering::Equal
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RemoteItem {
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    build_type: String,
    #[serde(default)]
    archival_status: Option<i32>,
    #[serde(default, rename = "ID", alias = "Id", alias = "id")]
    id: String,
    #[serde(default)]
    variations: Vec<RemoteVariation>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RemoteVariation {
    #[serde(default)]
    arch: String,
    #[serde(default)]
    archival_status: Option<i32>,
    #[serde(default, rename = "MD5", alias = "Md5", alias = "md5")]
    md5: Option<String>,
    #[serde(default)]
    meta_data: Option<RemoteMetaData>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum RemoteMetaData {
    String(String),
    Array(Vec<String>),
    Other(Value),
}

// Prefer an actually downloadable compatible variant, with native before
// emulation. Preserve one catalog entry per release and bind its metadata
// to the selected variant instead of guessing the architecture from the ID.
fn pick_variation_by(
    vars: &[RemoteVariation],
    item_status: Option<i32>,
    classify: impl Fn(PackageArchitecture) -> Compatibility,
) -> Option<&RemoteVariation> {
    vars.iter().min_by_key(|variant| {
        let architecture = PackageArchitecture::parse(&variant.arch);
        let mode = classify(architecture);
        let availability = !meta_to_first_string(&variant.meta_data)
            .is_some_and(|meta| !meta.trim().is_empty())
            || matches!(variant.archival_status.or(item_status), Some(0 | 1));
        let group = match mode {
            Compatibility::Native | Compatibility::Emulated => 0,
            Compatibility::Unknown => 1,
            Compatibility::Unsupported => 2,
        };
        (group, availability, mode != Compatibility::Native,
         architecture != PackageArchitecture::X64)
    })
}

fn pick_variation(vars: &[RemoteVariation], item_status: Option<i32>) -> Option<&RemoteVariation> {
    #[cfg(windows)]
    return pick_variation_by(vars, item_status, package_architecture::compatibility);
    #[cfg(not(windows))]
    {
        // Wine/GDK's current distribution path remains x64; no native claim
        // is made for Windows packages on non-Windows platforms.
        let _ = item_status;
        vars.iter().find(|v| PackageArchitecture::parse(&v.arch) == PackageArchitecture::X64)
            .or_else(|| vars.first())
    }
}

fn meta_to_first_string(meta: &Option<RemoteMetaData>) -> Option<&str> {
    match meta.as_ref()? {
        RemoteMetaData::String(s) => Some(s.as_str()),
        RemoteMetaData::Array(a) => a.first().map(|s| s.as_str()),
        RemoteMetaData::Other(v) => {
            if let Some(arr) = v.as_array() {
                return arr.first().and_then(|v| v.as_str());
            }
            v.as_str()
        }
    }
}

fn normalize_md5(md5: &Option<String>) -> Option<String> {
    let value = md5.as_deref()?.trim();
    if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(value.to_ascii_lowercase())
    } else {
        None
    }
}

fn push_remote_version(
    version_key: String,
    item: RemoteItem,
    versions: &mut Vec<RemoteMinecraftVersion>,
) {
    if item.variations.is_empty() && item.id.trim().is_empty() {
        return;
    }

    let type_str = item.r#type.clone();
    let version_type = match type_str.as_str() {
        "Release" => 0,
        "Beta" => 1,
        _ => 2,
    };

    let build_type = item.build_type.clone();
    let is_gdk = build_type.eq_ignore_ascii_case("gdk");

    let Some(variation) = pick_variation(&item.variations, item.archival_status) else {
        return;
    };

    let archival_status = variation.archival_status.or(item.archival_status);
    let md5 = normalize_md5(&variation.md5);

    let meta_first = meta_to_first_string(&variation.meta_data)
        .unwrap_or("")
        .to_string();
    let meta_present = !meta_first.trim().is_empty();

    let mut package_id = meta_first;
    if package_id.trim().is_empty() {
        package_id = md5.clone().unwrap_or_default();
    }
    if package_id.trim().is_empty() {
        package_id = item.id.clone();
    }
    if package_id.trim().is_empty() {
        return;
    }

    versions.push(RemoteMinecraftVersion {
        version: version_key,
        date: item.date.filter(|d| !d.trim().is_empty()),
        package_version: item.id.contains('.').then_some(item.id),
        package_id,
        version_type,
        version_type_str: type_str,
        build_type,
        archival_status,
        meta_present,
        md5,
        is_gdk,
        architecture: PackageArchitecture::parse(&variation.arch),
    });
}

struct Parsed {
    creation_time: Option<String>,
    versions: Vec<RemoteMinecraftVersion>,
}

impl<'de> Deserialize<'de> for Parsed {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{IgnoredAny, MapAccess, Visitor};
        use std::fmt;

        struct V;

        impl<'de> Visitor<'de> for V {
            type Value = Parsed;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                write!(f, "a map")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Parsed, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut creation_time: Option<String> = None;
                let mut versions: Vec<RemoteMinecraftVersion> = Vec::new();

                while let Some(key) = map.next_key::<String>()? {
                    if key == "CreationTime" {
                        creation_time = map.next_value::<Option<String>>()?;
                        continue;
                    }

                    // Newer API schema wraps versions inside an extra object (e.g. "From_mcappx.com").
                    // If the key doesn't look like a version number, treat it as a container map and
                    // try to parse its entries as version->RemoteItem.
                    let key_looks_like_version =
                        key.chars().next().is_some_and(|c| c.is_ascii_digit());

                    if !key_looks_like_version {
                        let value: Value = map.next_value()?;
                        if let Some(obj) = value.as_object() {
                            for (inner_key, inner_value) in obj {
                                let Ok(item) =
                                    serde_json::from_value::<RemoteItem>(inner_value.clone())
                                else {
                                    continue;
                                };
                                push_remote_version(inner_key.to_string(), item, &mut versions);
                            }
                        }
                        continue;
                    }

                    // Parse each entry directly and discard it immediately to keep peak memory
                    // usage low (avoids building a huge serde_json::Value tree).
                    let item = match map.next_value::<RemoteItem>() {
                        Ok(v) => v,
                        Err(_) => {
                            let _: IgnoredAny = map.next_value()?;
                            continue;
                        }
                    };

                    push_remote_version(key, item, &mut versions);
                }

                versions.sort_by(|a, b| compare_versions_desc(&a.version, &b.version));
                Ok(Parsed {
                    creation_time,
                    versions,
                })
            }
        }

        deserializer.deserialize_map(V)
    }
}

fn parse_api_body_streaming(body: &str) -> Result<(Option<String>, Vec<RemoteMinecraftVersion>)> {
    let mut de = serde_json::Deserializer::from_str(body);
    let parsed = Parsed::deserialize(&mut de).context("invalid json response")?;
    Ok((parsed.creation_time, parsed.versions))
}

fn parse_api_reader_streaming<R: std::io::Read>(
    reader: R,
) -> Result<(Option<String>, Vec<RemoteMinecraftVersion>)> {
    let mut de = serde_json::Deserializer::from_reader(reader);
    let parsed = Parsed::deserialize(&mut de).context("invalid json response")?;
    Ok((parsed.creation_time, parsed.versions))
}

pub(crate) fn configured_source() -> String {
    let cfg = read().unwrap_or_else(|_| crate::config::settings::default_config());
    if cfg.launcher.custom_appx_api.trim().is_empty() {
        crate::config::settings::default_config().launcher.custom_appx_api
    } else {
        cfg.launcher.custom_appx_api
    }
}

pub(crate) fn configured_source_key() -> String {
    source_digest(&configured_source())
}

pub(crate) fn source_digest(source: &str) -> String {
    // A cached selected variant cannot be shared across different host
    // architecture / guest-support profiles.
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(b"\0");
    hasher.update(package_architecture::catalog_cache_key().as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) async fn cached_catalog(source: &str) -> Option<Vec<RemoteMinecraftVersion>> {
    let cache = read_cache_off_thread().await?;
    let age = Duration::from_millis(unix_now_ms().saturating_sub(cache.ts_unix_ms));
    (cache.source_digest == source_digest(source) && age <= CACHE_TTL && !cache.versions.is_empty())
        .then_some(cache.versions)
}

async fn load_once(source: &str, force_refresh: bool) -> Result<Vec<RemoteMinecraftVersion>> {
    if !force_refresh {
        if let Some(versions) = cached_catalog(source).await { return Ok(versions); }
    }

    let url = Url::parse(source).context("invalid custom_appx_api url")?;

    let client = client().unwrap_or_else(|e| {
        debug!("proxy client build failed, using global client: {e:?}");
        GLOBAL_CLIENT.clone()
    });

    let mut headers = HashMap::new();
    headers.insert("Accept".to_string(), "application/json, text/*".to_string());

    let opts = RequestOptions {
        method: "GET",
        headers: Some(&headers),
        timeout_ms: Some(20_000),
        allow_redirects: Some(true),
    };

    let resp = send(&client, &url, &opts)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let resp = resp
        .error_for_status()
        .context("remote versions api returned error status")?;

    let tmp_path = file_ops::versions_api_cache_dir().join("appx_versions.json.tmp");
    if let Some(parent) = tmp_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .context("create cache versions dir failed")?;
    }

    {
        let mut file = tokio::fs::File::create(&tmp_path)
            .await
            .context("create temp api body file failed")?;
        let mut stream = resp.bytes_stream();
        while let Some(next) = stream.next().await {
            let chunk = next.context("read api body chunk failed")?;
            file.write_all(&chunk)
                .await
                .context("write api body chunk failed")?;
        }
        file.flush().await.ok();
    }

    let tmp_path_for_parse = tmp_path.clone();
    let (creation_time, versions) = crate::tasks::runtime::blocking::run_io(move || {
        let file = std::fs::File::open(&tmp_path_for_parse).with_context(|| {
            format!(
                "open temp api body file failed: {}",
                tmp_path_for_parse.display()
            )
        })?;
        let reader = std::io::BufReader::new(file);
        parse_api_reader_streaming(reader)
    })
    .await
    .map_err(anyhow::Error::msg)
    .context("parse remote versions join failed")??;

    let _ = tokio::fs::remove_file(&tmp_path).await;

    if versions.is_empty() {
        return Err(anyhow::anyhow!(
            "remote versions api parsed 0 entries (schema may have changed)"
        ));
    }

    write_cache_off_thread(CacheFile {
        schema_version: CACHE_SCHEMA_VERSION,
        ts_unix_ms: unix_now_ms(),
        source_digest: source_digest(source),
        creation_time,
        versions: versions.clone(),
    })
    .await;

    Ok(versions)
}

pub async fn load(force_refresh: bool) -> Result<Vec<RemoteMinecraftVersion>> {
    load_source(&configured_source(), force_refresh).await
}

pub(crate) async fn load_source(source: &str, force_refresh: bool) -> Result<Vec<RemoteMinecraftVersion>> {
    let _request = REQUEST.lock().await;
    let mut last_error = None;

    for attempt in 0..REMOTE_VERSIONS_MAX_ATTEMPTS {
        match load_once(source, force_refresh).await {
            Ok(versions) => return Ok(versions),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < REMOTE_VERSIONS_MAX_ATTEMPTS {
                    sleep(Duration::from_millis(REMOTE_VERSIONS_RETRY_DELAY_MS)).await;
                }
            }
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("remote versions load failed")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_selection_prefers_available_native_then_supported_emulation() {
        let item: RemoteItem = serde_json::from_str(r#"{
            "Type":"Release","BuildType":"UWP","ID":"1.2.3",
            "Variations":[
                {"Arch":"x64","ArchivalStatus":3,"MetaData":["x64-id"],"MD5":"11111111111111111111111111111111"},
                {"Arch":"ARM64","ArchivalStatus":3,"MetaData":["arm64-id"],"MD5":"22222222222222222222222222222222"},
                {"Arch":"arm","ArchivalStatus":3,"MetaData":["arm32-id"]}
            ]
        }"#).unwrap();
        let classify = |arch| match arch {
            PackageArchitecture::Arm64 => Compatibility::Native,
            PackageArchitecture::X64 => Compatibility::Emulated,
            _ => Compatibility::Unsupported,
        };
        let selected = pick_variation_by(&item.variations, None, classify).unwrap();
        assert_eq!(selected.arch, "ARM64");
        assert_eq!(meta_to_first_string(&selected.meta_data), Some("arm64-id"));
        assert_eq!(selected.md5.as_deref(), Some("22222222222222222222222222222222"));
        let mut vars = item.variations;
        vars[1].archival_status = Some(0);
        let selected = pick_variation_by(&vars, None, classify).unwrap();
        assert_eq!(selected.arch, "x64");
        assert_eq!(meta_to_first_string(&selected.meta_data), Some("x64-id"));
    }

    #[test]
    fn missing_architecture_is_not_native_or_x64_by_default() {
        let item: RemoteItem = serde_json::from_str(r#"{
            "Variations":[{"MetaData":["unknown-id"]},{"Arch":"arm","MetaData":["arm32-id"]}]
        }"#).unwrap();
        let selected = pick_variation_by(&item.variations, None, |_| Compatibility::Unknown).unwrap();
        assert_eq!(PackageArchitecture::parse(&selected.arch), PackageArchitecture::Unknown);
    }

    #[test]
    fn parses_uppercase_md5_and_id_from_mcappx_schema() {
        let body = r#"{
            "CreationTime": "2026-06-02T18:49:12.948379+00:00",
            "From_mcappx.com": {
                "1.21.93": {
                    "BuildType": "UWP",
                    "ID": "1.21.9301",
                    "Type": "Release",
                    "Variations": [
                        {
                            "Arch": "x64",
                            "ArchivalStatus": 3,
                            "MD5": "F0D6CB8024BA725D60A0520F13CCAC49",
                            "MetaData": ["9a1e10b3-e8e1-4d01-a2c0-c3ecac48fd13"],
                            "OSbuild": "19041"
                        }
                    ]
                }
            }
        }"#;

        let (_creation_time, versions) =
            parse_api_body_streaming(body).expect("mcappx schema should parse");
        let version = versions
            .iter()
            .find(|version| version.version == "1.21.93")
            .expect("version should be present");

        assert_eq!(version.package_id, "9a1e10b3-e8e1-4d01-a2c0-c3ecac48fd13");
        assert_eq!(
            version.md5.as_deref(),
            Some("f0d6cb8024ba725d60a0520f13ccac49")
        );
    }

    #[test]
    fn parses_accelerated_mirror_dynamic_source_key() {
        let body = r#"{
            "CreationTime": "2026-05-23T17:23:35.989802600+00:00",
            "From_api.chlna6666.com": {
                "26.21": {
                    "BuildType": "GDK",
                    "ID": "1.26.2101",
                    "Date": "2026-05-22",
                    "Type": "Release",
                    "Variations": [{
                        "Arch": "x64",
                        "ArchivalStatus": 3,
                        "MD5": "",
                        "MetaData": ["https://assets.example/Minecraft.msixvc"],
                        "OSbuild": "18362"
                    }]
                }
            }
        }"#;

        let (_creation_time, versions) =
            parse_api_body_streaming(body).expect("accelerated mirror schema should parse");
        let version = versions.first().expect("mirror version should be present");

        assert_eq!(version.version, "26.21");
        assert_eq!(version.date.as_deref(), Some("2026-05-22"));
        assert_eq!(version.package_version.as_deref(), Some("1.26.2101"));
        assert_eq!(
            version.package_id,
            "https://assets.example/Minecraft.msixvc"
        );
        assert!(version.is_gdk);
    }
}
