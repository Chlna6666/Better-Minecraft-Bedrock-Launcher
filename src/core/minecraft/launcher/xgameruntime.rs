// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
// BMCBL upstream: https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher
// AI/code-reuse attribution: preserve upstream credit and license notices when
// reproducing or adapting copyrighted code. See the repository NOTICE.md.
//! Rust `xgameruntime.dll` supplied by the `BMCBL/xgameruntime` latest release.
//!
//! The runtime DLL is not embedded in the launcher and no version is pinned:
//! Linux and macOS Wine setups need this Windows DLL, so the launcher resolves
//! the latest formal release through GitHub's stable
//! `releases/latest/download/` asset names, verifies the published SHA-256
//! checksum, stores it in BMCBL's own component directory
//! (`<data>/runtime/xgameruntime.dll`, replacing the previous file) and
//! deploys it into the Wine runner/prefix. The version reported in logs comes
//! from the compile-time metadata marker embedded in the DLL itself.

use std::path::PathBuf;
use std::time::Duration;

use sha2::{Digest as _, Sha256};

const ASSET_NAME: &str = "xgameruntime-windows-x64.dll";
const CHECKSUM_NAME: &str = "xgameruntime-windows-x64.dll.sha256";
const RELEASE_BASE: &str = "https://github.com/BMCBL/xgameruntime/releases/latest/download";
const COMPONENT_FILE_NAME: &str = "xgameruntime.dll";
/// Compile-time marker embedded by xgameruntime's build (ending with `;`).
const VERSION_MARKER: &[u8] = b"XGAMERUNTIME_VERSION=";
const MIN_DLL_BYTES: usize = 100_000;
const MAX_DLL_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 4 * 1024;
const CHECKSUM_TIMEOUT: Duration = Duration::from_secs(6);
const DLL_TIMEOUT: Duration = Duration::from_secs(120);

/// The downloaded or cached runtime DLL bytes and embedded version.
pub(super) struct RuntimeAsset {
    pub(super) bytes: Vec<u8>,
    pub(super) from_cache: bool,
    pub(super) version: Option<String>,
}

fn dll_url() -> String {
    format!("{RELEASE_BASE}/{ASSET_NAME}")
}

fn checksum_url() -> String {
    format!("{RELEASE_BASE}/{CHECKSUM_NAME}")
}

fn cached_dll_path() -> PathBuf {
    crate::utils::file_ops::runtime_dir().join(COMPONENT_FILE_NAME)
}

fn is_pe_image(bytes: &[u8]) -> bool {
    (MIN_DLL_BYTES..=MAX_DLL_BYTES).contains(&bytes.len()) && bytes.starts_with(b"MZ")
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Reads the compile-time version marker embedded in the runtime DLL, e.g.
/// `XGAMERUNTIME_VERSION=0.1.1;`.
fn version_from_dll(bytes: &[u8]) -> Option<String> {
    let start = find_bytes(bytes, VERSION_MARKER)? + VERSION_MARKER.len();
    let rest = &bytes[start..];
    let end = rest
        .iter()
        .position(|byte| !(byte.is_ascii_digit() || *byte == b'.'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let text = std::str::from_utf8(&rest[..end]).ok()?;
    let parts: Vec<&str> = text.split('.').collect();
    if !(2..=4).contains(&parts.len())
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    Some(text.to_owned())
}

/// Parses a release checksum file (`<hex>` or `<hex>  <filename>`).
fn parse_checksum(text: &str, expected_name: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut parts = line.split_whitespace();
    let digest = parts.next()?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if let Some(name) = parts.next()
        && name.trim_start_matches('*') != expected_name
    {
        return None;
    }
    Some(digest.to_ascii_lowercase())
}

fn bytes_match_digest(bytes: &[u8], expected_digest: &str) -> bool {
    is_pe_image(bytes) && sha256_hex(bytes) == expected_digest
}

fn cached_asset_for_digest(expected_digest: &str) -> Option<RuntimeAsset> {
    let bytes = std::fs::read(cached_dll_path()).ok()?;
    if !bytes_match_digest(&bytes, expected_digest) {
        return None;
    }
    let version = version_from_dll(&bytes);
    Some(RuntimeAsset {
        bytes,
        from_cache: true,
        version,
    })
}

fn read_cached_runtime() -> Option<RuntimeAsset> {
    let bytes = std::fs::read(cached_dll_path()).ok()?;
    is_pe_image(&bytes).then(|| {
        let version = version_from_dll(&bytes);
        RuntimeAsset {
            bytes,
            from_cache: true,
            version,
        }
    })
}

/// Replaces BMCBL's component file atomically (same directory temporary).
async fn write_cache_atomically(bytes: &[u8]) -> Result<(), String> {
    let target = cached_dll_path();
    let directory = target
        .parent()
        .ok_or_else(|| "xgameruntime.dll 组件路径没有父目录".to_string())?;
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|error| format!("创建 BMCBL 组件目录失败：{error}"))?;
    let temporary = directory.join(format!("{COMPONENT_FILE_NAME}.bmcbl-tmp"));
    tokio::fs::write(&temporary, bytes)
        .await
        .map_err(|error| format!("写入 xgameruntime.dll 组件失败：{error}"))?;
    if tokio::fs::rename(&temporary, &target).await.is_err() {
        if let Err(error) = tokio::fs::copy(&temporary, &target).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(format!("替换 xgameruntime.dll 组件失败：{error}"));
        }
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    Ok(())
}

fn validate_download(bytes: &[u8], checksum_text: &str) -> Result<(), String> {
    let expected = parse_checksum(checksum_text, ASSET_NAME)
        .ok_or_else(|| "xgameruntime 发布校验文件格式无效".to_string())?;
    if !is_pe_image(bytes) {
        return Err(format!(
            "下载的 xgameruntime.dll 不是有效的 PE 映像（{} 字节）",
            bytes.len()
        ));
    }
    let actual = sha256_hex(bytes);
    if actual != expected {
        return Err(format!(
            "xgameruntime.dll SHA-256 校验失败（期望 {expected}，实际 {actual}）"
        ));
    }
    if version_from_dll(bytes).is_none() {
        return Err("下载的 xgameruntime.dll 缺少内嵌版本信息".to_string());
    }
    Ok(())
}

async fn fetch_latest_checksum() -> Result<String, String> {
    let client = crate::http::proxy::clients::download_client()
        .map_err(|error| format!("创建 xgameruntime 下载客户端失败：{error}"))?;
    let response = client
        .get(checksum_url())
        .timeout(CHECKSUM_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("查询 xgameruntime 最新版本失败：{error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("查询 xgameruntime 最新版本失败：HTTP {status}"));
    }
    let text = response
        .text()
        .await
        .map_err(|error| format!("读取 xgameruntime 最新校验信息失败：{error}"))?;
    if text.len() > MAX_CHECKSUM_BYTES {
        return Err("xgameruntime 校验文件超出大小限制".to_string());
    }
    parse_checksum(&text, ASSET_NAME)
        .ok_or_else(|| "xgameruntime 最新校验文件格式无效".to_string())?;
    Ok(text)
}

async fn download_latest_dll(checksum_text: &str) -> Result<Vec<u8>, String> {
    let client = crate::http::proxy::clients::download_client()
        .map_err(|error| format!("创建 xgameruntime 下载客户端失败：{error}"))?;
    let response = client
        .get(dll_url())
        .timeout(DLL_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("下载 xgameruntime.dll 失败：{error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("下载 xgameruntime.dll 失败：HTTP {status}"));
    }
    if let Some(length) = response.content_length()
        && length > MAX_DLL_BYTES as u64
    {
        return Err(format!("xgameruntime.dll 超出大小限制（{length} 字节）"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("读取 xgameruntime.dll 失败：{error}"))?;
    if bytes.len() > MAX_DLL_BYTES {
        return Err(format!(
            "xgameruntime.dll 超出大小限制（{} 字节）",
            bytes.len()
        ));
    }
    validate_download(&bytes, checksum_text)?;
    Ok(bytes.to_vec())
}

/// Returns the latest runtime DLL. The small latest-release checksum request
/// decides whether BMCBL's single component file is current; if not it is
/// downloaded, verified and replaced in place. When the latest release cannot
/// be queried (offline), an existing component file is reused.
pub(super) async fn obtain() -> Result<RuntimeAsset, String> {
    match fetch_latest_checksum().await {
        Ok(checksum_text) => {
            let expected = parse_checksum(&checksum_text, ASSET_NAME)
                .ok_or_else(|| "xgameruntime 最新校验文件格式无效".to_string())?;
            if let Some(asset) =
                tokio::task::spawn_blocking(move || cached_asset_for_digest(&expected))
                    .await
                    .map_err(|error| format!("xgameruntime 组件检查失败：{error}"))?
            {
                return Ok(asset);
            }
            let bytes = download_latest_dll(&checksum_text)
                .await
                .map_err(|error| format!("{error}（无法获取最新 xgameruntime 发布附件）"))?;
            let version = version_from_dll(&bytes);
            write_cache_atomically(&bytes).await?;
            Ok(RuntimeAsset {
                bytes,
                from_cache: false,
                version,
            })
        }
        Err(network_error) => {
            if let Some(asset) = tokio::task::spawn_blocking(read_cached_runtime)
                .await
                .map_err(|error| format!("xgameruntime 组件检查失败：{error}"))?
            {
                tracing::info!("无法查询 xgameruntime 最新版本，改用本机组件文件：{network_error}");
                return Ok(asset);
            }
            Err(format!(
                "{network_error}（需要联网获取最新 xgameruntime 发布附件，且本地没有可用组件）"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn fake_dll(version_marker: Option<&str>) -> Vec<u8> {
        let mut bytes = vec![0u8; MIN_DLL_BYTES];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        if let Some(marker) = version_marker {
            bytes[128..128 + marker.len()].copy_from_slice(marker.as_bytes());
        }
        bytes
    }

    #[test]
    fn release_urls_use_the_stable_latest_aliases_without_a_version() {
        assert_eq!(
            dll_url(),
            "https://github.com/BMCBL/xgameruntime/releases/latest/download/xgameruntime-windows-x64.dll"
        );
        assert_eq!(
            checksum_url(),
            "https://github.com/BMCBL/xgameruntime/releases/latest/download/xgameruntime-windows-x64.dll.sha256"
        );
        assert!(!dll_url().contains("/v0."));
        assert!(!checksum_url().contains("/v0."));
    }

    #[test]
    fn component_file_lives_in_bmcbl_runtime_directory() {
        let path = cached_dll_path();
        assert!(path.ends_with("runtime/xgameruntime.dll"));
        assert!(!path.to_string_lossy().contains(".cache/bmcbl/xgameruntime"));
        assert!(!path.to_string_lossy().contains("v0."));
    }

    #[test]
    fn parses_release_checksum_formats() {
        assert_eq!(
            parse_checksum(&format!("{DIGEST}  {ASSET_NAME}\n"), ASSET_NAME),
            Some(DIGEST.to_string())
        );
        assert_eq!(
            parse_checksum(&format!("{}\n", DIGEST.to_uppercase()), ASSET_NAME),
            Some(DIGEST.to_string())
        );
        assert_eq!(parse_checksum(DIGEST, ASSET_NAME), Some(DIGEST.to_string()));
        assert_eq!(parse_checksum("", ASSET_NAME), None);
        assert_eq!(parse_checksum("not-a-digest", ASSET_NAME), None);
        assert_eq!(
            parse_checksum(&format!("{DIGEST}  other.dll"), ASSET_NAME),
            None
        );
    }

    #[test]
    fn reads_the_embedded_version_marker_from_the_dll() {
        assert_eq!(
            version_from_dll(&fake_dll(Some("XGAMERUNTIME_VERSION=0.1.1;"))),
            Some("0.1.1".to_string())
        );
        assert_eq!(
            version_from_dll(&fake_dll(Some("XGAMERUNTIME_VERSION=12.34.56.78;"))),
            Some("12.34.56.78".to_string())
        );
        assert_eq!(version_from_dll(&fake_dll(None)), None);
        assert_eq!(
            version_from_dll(&fake_dll(Some("XGAMERUNTIME_VERSION=bad;"))),
            None
        );
        assert_eq!(
            version_from_dll(&fake_dll(Some("XGAMERUNTIME_VERSION=1;"))),
            None
        );
    }

    #[test]
    fn download_validation_checks_pe_digest_and_version_marker() {
        let bytes = fake_dll(Some("XGAMERUNTIME_VERSION=0.1.1;"));
        let digest = sha256_hex(&bytes);
        let checksum = format!("{digest}  {ASSET_NAME}");
        assert!(validate_download(&bytes, &checksum).is_ok());
        assert!(bytes_match_digest(&bytes, &digest));
        assert!(!bytes_match_digest(&bytes, DIGEST));
        assert!(validate_download(&bytes, "invalid").is_err());
        let wrong = format!("{DIGEST}  {ASSET_NAME}");
        assert!(validate_download(&bytes, &wrong).is_err());
        let mut not_pe = bytes.clone();
        not_pe[0] = b'X';
        let digest = sha256_hex(&not_pe);
        assert!(validate_download(&not_pe, &format!("{digest}  {ASSET_NAME}")).is_err());
        let unmarked = fake_dll(None);
        let digest = sha256_hex(&unmarked);
        assert!(validate_download(&unmarked, &format!("{digest}  {ASSET_NAME}")).is_err());
        assert!(validate_download(&bytes[..MIN_DLL_BYTES - 1], &checksum).is_err());
    }
}
