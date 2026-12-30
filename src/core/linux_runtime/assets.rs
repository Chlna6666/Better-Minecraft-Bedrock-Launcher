//! Run verified release-asset transfers as children of the existing install workflow.
use super::ProtonGdkSource;
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{
    TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task, is_cancelled,
    mark_task_queued, mark_task_running, reset_progress,
};
use futures::{StreamExt as _, stream::FuturesUnordered};
use std::path::{Component, Path, PathBuf};

pub(super) struct Asset<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub id: u64,
    pub size: u64,
    pub sha256: &'a str,
    pub path: PathBuf,
}

pub(super) fn safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

pub(super) fn release_url(url: &str, source: ProtonGdkSource) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str() == Some("github.com")
            && u.username().is_empty()
            && u.password().is_none()
            && u.port_or_known_default() == Some(443)
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path()
                .starts_with(&format!("/{}/releases/download/", source.repository()))
    })
}

/// End every registered child if a parallel download fails or the workflow is dropped.
/// A completed or failed child's first terminal status is preserved by the task manager.
#[derive(Default)]
struct Children(Vec<String>);

impl Drop for Children {
    fn drop(&mut self) {
        for id in &self.0 {
            if crate::tasks::task_manager::snapshot_arc(id)
                .is_some_and(|s| !crate::tasks::task_manager::is_terminal_status(&s.status))
            {
                finish_task(id, TaskFinishStatus::Cancelled, None);
            }
        }
    }
}

pub(super) async fn download(
    client: &reqwest::Client,
    source: ProtonGdkSource,
    parent: &str,
    assets: &[Asset<'_>],
) -> Result<(), String> {
    let mut children = Children::default();
    for asset in assets {
        if !release_url(asset.url, source)
            || !safe_filename(asset.name)
            || asset.size == 0
            || asset.id == 0
            || !crate::downloads::verified::valid_sha256(asset.sha256)
        {
            return Err(format!("Invalid release manifest for {}", asset.name));
        }
        let id = create_task(
            TaskOptions::new(asset.name, TaskStage::QUEUED)
                .kind(TaskType::Transfer)
                .parent(parent)
                .total(asset.size),
        )?;
        crate::tasks::task_manager::register_cooperative_cancel(id.clone());
        mark_task_queued(&id);
        children.0.push(id);
    }
    reset_progress(parent, None, Some(TaskStage::DOWNLOADING_PROTON_GDK));
    let slots = tokio::sync::Semaphore::new(2);
    let mut transfers = FuturesUnordered::new();
    for (asset, id) in assets.iter().zip(&children.0) {
        let slots = &slots;
        transfers.push(async move {
            let _slot = slots.acquire().await.map_err(|e| e.to_string())?;
            if is_cancelled(parent) || is_cancelled(id) {
                return Err("Cancelled".to_string());
            }
            mark_task_running(id);
            let urls = [
                asset.url.to_owned(),
                format!(
                    "https://api.github.com/repos/{}/releases/assets/{}",
                    source.repository(),
                    asset.id
                ),
            ];
            let result = crate::downloads::resumable::download(
                client,
                id,
                &urls,
                &asset.path,
                asset.size,
                asset.sha256,
            )
            .await;
            let status = if is_cancelled(id) || is_cancelled(parent) {
                TaskFinishStatus::Cancelled
            } else if result.is_err() {
                TaskFinishStatus::Error
            } else {
                TaskFinishStatus::Completed
            };
            finish_task(id, status, result.as_ref().err().cloned());
            result.map_err(|e| format!("{}: {e}", asset.name))
        });
    }
    // On the first failure, let every in-flight writer observe cancellation and
    // flush its prefix before releasing the destination lock; retain verified siblings.
    let mut first_error = None;
    while let Some(result) = transfers.next().await {
        if let Err(error) = result
            && first_error.is_none()
        {
            first_error = Some(error);
            for child in &children.0 {
                crate::tasks::task_manager::cancel_task(child);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_asset_origin_and_filename_are_scoped() {
        let source = ProtonGdkSource::RoundMcDev;
        for asset in super::super::ROUNDMCDEV_ASSETS {
            assert!(safe_filename(asset.name) && release_url(asset.url, source));
            assert!(crate::downloads::verified::valid_sha256(asset.sha256));
        }
        assert!(!safe_filename("../open.tar.gz"));
        assert!(!safe_filename("a\\b.tar.gz"));
        assert!(!release_url(
            "https://github.com/other/project/releases/download/v1/foo",
            source
        ));
        assert!(!release_url(
            "https://mirror.invalid/RoundMCDev/ProtonGDK-Release/releases/download/v1/foo",
            source
        ));
    }
}
