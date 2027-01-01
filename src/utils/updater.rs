#[cfg(any(windows, test))]
mod payload;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use payload::{STAGE_PREFIX, verify_current_image};
#[cfg(windows)]
pub use windows::update;

use crate::config::settings::{GithubSource, read};
use crate::http::proxy::clients::client;
use crate::utils::app_info::{self, BuildChannel};
use anyhow::Result;
use regex::Regex;
use semver::Version;
use serde::Deserialize;
use std::time::Duration;
use tracing::{debug, error, info, warn};

/// Architecture of the launcher executable, not the host or the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WindowsUpdateArchitecture {
    X64,
    Arm64,
}

#[derive(Clone, Debug, serde::Serialize, Deserialize)]
pub struct WindowsUpdate {
    architecture: WindowsUpdateArchitecture,
    asset_name: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize, Debug)]
pub struct UpdateArgs {
    pub url: String,
    pub filename_hint: Option<String>,
    pub windows_update: Option<WindowsUpdate>,
    #[serde(alias = "target_exe_path", alias = "targetExePath")]
    pub target_exe_path: Option<String>,
    #[serde(alias = "timeout_secs", alias = "timeoutSecs")]
    pub timeout_secs: Option<u64>,
    #[serde(alias = "auto_quit", alias = "autoQuit")]
    pub auto_quit: Option<bool>,
    pub task_id: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GitHubAsset {
    browser_download_url: String,
    name: String,
    size: u64,
    #[cfg(any(windows, test))]
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    name: Option<String>,
    prerelease: bool,
    published_at: Option<String>,
    #[cfg(windows)]
    assets: Vec<GitHubAsset>,
    body: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct ReleaseSummary {
    pub tag: String,
    pub name: Option<String>,
    pub prerelease: bool,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    #[serde(default)]
    pub windows_update: Option<WindowsUpdate>,
    #[serde(default)]
    pub release_url: Option<String>,
    pub body: Option<String>,
}

/// 从 tag 中提取第一个可解析的 semver 子串
fn extract_semver_substring(tag: &str) -> Option<String> {
    let t = tag.trim();
    if t.is_empty() {
        return None;
    }
    let mut s = t.trim_start_matches("refs/tags/").trim().to_string();
    s = s.trim_start_matches(|c| c == 'v' || c == 'V').to_string();

    let re = Regex::new(r"(?i)(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.\-]+)?)").unwrap();
    re.captures(&s)
        .and_then(|cap| cap.get(1).map(|m| m.as_str().to_string()))
}

fn nightly_update_available(
    candidate: &Version,
    current: &Version,
    build_channel: BuildChannel,
) -> bool {
    if candidate > current {
        return true;
    }
    if build_channel == BuildChannel::Nightly {
        return false;
    }

    candidate.major == current.major
        && candidate.minor == current.minor
        && candidate.patch == current.patch
        && !candidate.pre.is_empty()
        && current.pre.is_empty()
}

const GITHUB_API_BASE: &str = "https://api.github.com";

pub async fn check_updates(owner: String, repo: String) -> Result<serde_json::Value, String> {
    let config = read().map_err(|e| format!("读取配置失败：{}", e))?;
    let update_channel = config.launcher.update_channel;
    let github_source = config.launcher.download.github.source;
    let channel = match update_channel {
        crate::config::settings::UpdateChannel::Nightly => "nightly".to_string(),
        _ => "stable".to_string(),
    };
    let channel = channel.to_lowercase();

    info!(
        "检查更新：{}/{} (api_base={}, channel={:?}, github_source={:?})",
        owner, repo, GITHUB_API_BASE, update_channel, github_source
    );

    let url = format!("{GITHUB_API_BASE}/repos/{owner}/{repo}/releases");
    let start_time = std::time::Instant::now();

    let client = client().map_err(|e| format!("构建 HTTP 客户端失败：{}", e))?;

    let resp = crate::github::api_request(&client, &url)
        .timeout(Duration::from_secs(15))
        .header("User-Agent", "BMCBL-Updater")
        .header("Accept", "application/vnd.github.v3+json")
        .send()
        .await
        .map_err(|e| format!("HTTP 请求失败 (url={}): {}", url, e))?;
    let duration = start_time.elapsed();

    let status = resp.status();
    debug!("GitHub API 请求 URL: {}", url);
    debug!("GitHub API 响应状态码：{}", status);
    debug!("GitHub API 请求耗时：{:.2?}", duration);

    if !status.is_success() {
        let err_body = resp
            .text()
            .await
            .unwrap_or_else(|_| "无法读取响应体".to_string());
        error!(
            "GitHub API 请求异常详情：Status={}, BodyPreview={:.500}",
            status, err_body
        );
        return Err(format!("GitHub API 返回错误状态：{}", status));
    }

    let raw_body = resp
        .text()
        .await
        .map_err(|e| format!("读取响应内容失败：{}", e))?;
    debug!("GitHub API 响应内容预览：{:.500}...", raw_body);

    let releases: Vec<GitHubRelease> = serde_json::from_str(&raw_body).map_err(|error| {
        warn!(error = %error, "GitHub API 响应不是有效的发布列表 JSON");
        format!("解析 JSON 失败：{}", error)
    })?;

    let current = app_info::version();
    let current_build_channel = app_info::build_channel();
    let current_ver = Version::parse(current).unwrap_or_else(|_| Version::new(0, 0, 0));

    let mut latest_stable: Option<ReleaseSummary> = None;
    let mut latest_prerelease: Option<ReleaseSummary> = None;
    let mut latest_stable_ver: Option<Version> = None;
    let mut latest_prerelease_ver: Option<Version> = None;

    for r in releases {
        if r.draft || r.tag_name.starts_with("windows-downloads-") {
            continue;
        }
        let semver_str = match extract_semver_substring(&r.tag_name) {
            Some(s) => s,
            None => {
                info!("无法从 tag 提取 semver，跳过：{}", r.tag_name);
                continue;
            }
        };
        let parsed_ver = match Version::parse(&semver_str) {
            Ok(v) => v,
            Err(e) => {
                info!("解析 semver 失败，跳过 tag={} err={}", r.tag_name, e);
                continue;
            }
        };

        // Linux installations keep their native package/update path. Never feed a
        // Windows payload to a non-Windows installation.
        #[cfg(windows)]
        let selected = WindowsUpdateArchitecture::current()
            .and_then(|architecture| payload::select(&r.tag_name, &r.assets, architecture));
        #[cfg(not(windows))]
        let selected: Option<(&GitHubAsset, WindowsUpdate)> = None;
        let chosen_asset = selected.as_ref().map(|(asset, _)| *asset);
        let summary = ReleaseSummary {
            tag: r.tag_name.clone(),
            name: r.name.clone(),
            prerelease: r.prerelease,
            published_at: r.published_at.clone(),
            asset_name: chosen_asset.map(|a| a.name.clone()),
            asset_url: chosen_asset.map(|a| a.browser_download_url.clone()),
            asset_size: chosen_asset.map(|a| a.size),
            windows_update: selected.map(|(_, meta)| meta),
            release_url: Some(format!(
                "https://github.com/{owner}/{repo}/releases/tag/{}",
                r.tag_name
            )),
            body: r.body.clone(),
        };

        if r.prerelease {
            let take = match &latest_prerelease_ver {
                Some(prev_v) => parsed_ver > *prev_v,
                None => true,
            };
            if take {
                latest_prerelease = Some(summary);
                latest_prerelease_ver = Some(parsed_ver);
            }
        } else {
            let take = match &latest_stable_ver {
                Some(prev_v) => parsed_ver > *prev_v,
                None => true,
            };
            if take {
                latest_stable = Some(summary);
                latest_stable_ver = Some(parsed_ver);
            }
        }
    }

    let mut update_available = false;
    let mut selected_release: Option<ReleaseSummary> = None;
    if channel == "nightly" {
        if let Some(ref npv) = latest_prerelease_ver {
            if nightly_update_available(npv, &current_ver, current_build_channel) {
                update_available = true;
            }
            selected_release = latest_prerelease.clone();
        } else {
            if let Some(ref ls) = latest_stable_ver {
                if ls > &current_ver {
                    update_available = true;
                }
                selected_release = latest_stable.clone();
            }
        }
    } else {
        if let Some(ref ls) = latest_stable_ver {
            if ls > &current_ver {
                update_available = true;
            }
            selected_release = latest_stable.clone();
        } else {
            if let Some(ref npv) = latest_prerelease_ver {
                if npv > &current_ver {
                    update_available = true;
                }
                selected_release = latest_prerelease.clone();
            }
        }
    }

    let latest_stable_changelog = latest_stable.as_ref().and_then(|s| s.body.clone());
    let latest_prerelease_changelog = latest_prerelease.as_ref().and_then(|s| s.body.clone());

    debug!(
        "当前版本：{} (build_channel={})",
        current,
        current_build_channel.as_str()
    );
    debug!("是否有更新：{} (channel={})", update_available, channel);

    Ok(serde_json::json!({
        "current_version": current,
        "current_semver_parsed": current_ver.to_string(),
        "current_build_channel": current_build_channel.as_str(),
        "selected_channel": channel,
        "selected_release": selected_release,
        "latest_stable": latest_stable,
        "latest_prerelease": latest_prerelease,
        "latest_stable_changelog": latest_stable_changelog,
        "latest_prerelease_changelog": latest_prerelease_changelog,
        "update_available": update_available,
        "is_accelerated": !matches!(github_source, GithubSource::Direct)
    }))
}

#[cfg(not(windows))]
pub async fn update(_args: UpdateArgs) -> Result<serde_json::Value, String> {
    Err("Use the release page or your system package manager to update BMCBL".into())
}

fn block_on_app_runtime<F, T>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    let task = crate::tasks::runtime::spawn_io(future)?;
    futures::executor::block_on(task).map_err(|error| format!("更新任务异常结束: {error}"))?
}

/// Blocking counterparts for update operations, called from the GPUI task pool.
pub mod blocking {
    use super::{UpdateArgs, block_on_app_runtime};

    pub fn check_updates(owner: String, repo: String) -> Result<serde_json::Value, String> {
        block_on_app_runtime(super::check_updates(owner, repo))
    }

    pub fn update(args: UpdateArgs) -> Result<serde_json::Value, String> {
        block_on_app_runtime(super::update(args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_nightly_does_not_offer_itself() {
        let current =
            Version::parse("0.2.0-nightly.20260718.60").expect("test nightly version should parse");

        assert!(!nightly_update_available(
            &current,
            &current,
            BuildChannel::Nightly
        ));
    }

    #[test]
    fn newer_nightly_is_available_to_nightly_build() {
        let current = Version::parse("0.2.0-nightly.20260718.60")
            .expect("test current nightly version should parse");
        let candidate = Version::parse("0.2.0-nightly.20260719.61")
            .expect("test candidate nightly version should parse");

        assert!(nightly_update_available(
            &candidate,
            &current,
            BuildChannel::Nightly
        ));
    }

    #[test]
    fn stable_build_can_opt_into_same_core_nightly() {
        let current = Version::parse("0.2.0").expect("test stable version should parse");
        let candidate =
            Version::parse("0.2.0-nightly.20260718.60").expect("test nightly version should parse");

        assert!(nightly_update_available(
            &candidate,
            &current,
            BuildChannel::Stable
        ));
    }
}
