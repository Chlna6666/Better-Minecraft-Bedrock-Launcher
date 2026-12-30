//! Explicit, read-only check of the selected source's GitHub release channel.
use crate::core::linux_runtime::{ProtonGdkSource, installed_proton_gdk_runner};
use crate::ui::views::settings::state::{ProtonGdkUpdateResult, ProtonGdkUpdateStatus};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use std::{path::PathBuf, time::Duration};

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    published_at: Option<DateTime<FixedOffset>>,
}

async fn release(client: &reqwest::Client, url: &str) -> Option<Release> {
    crate::github::api_request(client, url)
        .header("User-Agent", "BMCBL-Proton-GDK")
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

fn compare(current: &Release, latest: &Release) -> ProtonGdkUpdateStatus {
    if current.tag_name == latest.tag_name {
        return ProtonGdkUpdateStatus::Current;
    }
    match (current.published_at, latest.published_at) {
        (Some(old), Some(new)) if new > old => ProtonGdkUpdateStatus::Available,
        (Some(old), Some(new)) if new < old => ProtonGdkUpdateStatus::InstalledLater,
        _ => ProtonGdkUpdateStatus::Unknown,
    }
}

pub(super) async fn check(source: ProtonGdkSource, runner_path: String) -> ProtonGdkUpdateResult {
    let mut output = ProtonGdkUpdateResult {
        source: source.config_value().to_owned(),
        runner_path: runner_path.clone(),
        installed: None,
        latest: None,
        status: ProtonGdkUpdateStatus::Unknown,
    };
    let install =
        (!runner_path.is_empty()).then(|| installed_proton_gdk_runner(PathBuf::from(&runner_path)));
    if let Some(install) = install.as_ref() {
        if install.source_label() == source.display_name() {
            output.installed = install.release_tag().map(str::to_owned);
        }
    }
    let Ok(client) = crate::http::proxy::clients::download_client() else {
        return output;
    };
    let url = format!(
        "https://api.github.com/repos/{}/releases/latest",
        source.repository()
    );
    let Some(latest) = release(&client, &url).await else {
        return output;
    };
    output.latest = Some(latest.tag_name.clone());
    let Some(current_tag) = output.installed.as_ref() else {
        if install.is_none() {
            output.status = ProtonGdkUpdateStatus::NotInstalled;
        }
        return output;
    };
    if current_tag == &latest.tag_name {
        output.status = ProtonGdkUpdateStatus::Current;
        return output;
    }
    // GitHub tags are not uniformly semver. The GitHub release chronology is
    // authoritative for publication, not a promise of game compatibility.
    let Ok(mut tag_url) = reqwest::Url::parse(&format!(
        "https://api.github.com/repos/{}/releases/tags/",
        source.repository()
    )) else {
        return output;
    };
    let Ok(mut segments) = tag_url.path_segments_mut() else {
        return output;
    };
    segments.pop_if_empty().push(current_tag);
    drop(segments);
    if let Some(current) = release(&client, tag_url.as_str()).await {
        output.status = compare(&current, &latest);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(tag: &str, date: Option<&str>) -> Release {
        Release {
            tag_name: tag.to_owned(),
            published_at: date.map(|s| DateTime::parse_from_rfc3339(s).unwrap()),
        }
    }
    #[test]
    fn compare_uses_publication_dates_not_tag_sorting() {
        let current = fixture("Release10-32", Some("2026-01-01T00:00:00Z"));
        let latest = fixture("Release10-100", Some("2026-02-01T00:00:00Z"));
        assert_eq!(compare(&current, &latest), ProtonGdkUpdateStatus::Available);
        assert_eq!(
            compare(&latest, &current),
            ProtonGdkUpdateStatus::InstalledLater
        );
        assert_eq!(compare(&latest, &latest), ProtonGdkUpdateStatus::Current);
        assert_eq!(
            compare(&current, &fixture("unknown", None)),
            ProtonGdkUpdateStatus::Unknown
        );
    }
}
