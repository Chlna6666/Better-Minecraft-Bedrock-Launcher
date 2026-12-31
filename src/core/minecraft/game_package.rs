//! Acquires Minecraft game packages for installation workflows.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use crate::downloads::api::{remove_download_temp, safe_file_name};
use crate::downloads::manager::{DownloadOptions, DownloadRequest, DownloaderManager};
use crate::downloads::verify_download_integrity;
use crate::downloads::wu_client::WuClient;
use crate::http::proxy::clients::download_client;
use crate::result::CoreResult;
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task,
    is_cancelled, register_abort_handle, update_progress,
};
use crate::utils::file_ops::game_downloads_dir;

// Transfers for a cache filename share a temporary file in DownloaderManager.
static RESERVED_PACKAGES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Clone, Debug)]
pub(crate) enum GamePackageSource {
    Appx { update_id: String, revision: String },
    Gdk { url: String },
}

impl GamePackageSource {
    pub(crate) fn catalog(package_id: &str, is_gdk: bool) -> Result<Self, String> {
        if is_gdk {
            let url = reqwest::Url::parse(package_id).map_err(|_| "missing_gdk_source")?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err("missing_gdk_source".into());
            }
            return Ok(Self::Gdk { url: url.into() });
        }

        let (update_id, revision) = package_id.split_once('_').unwrap_or((package_id, "1"));
        if update_id.is_empty() || revision.is_empty() || revision.contains('_') {
            return Err("package_id 格式无效，必须形如 `<id>_<revision>`".into());
        }
        Ok(Self::Appx {
            update_id: update_id.into(),
            revision: revision.into(),
        })
    }

    pub(crate) fn gdk_version(&self) -> Option<String> {
        let Self::Gdk { url } = self else {
            return None;
        };
        let url = reqwest::Url::parse(url).ok()?;
        let package = url.path_segments()?.next_back()?;
        Some(package.split('_').nth(1)?.to_owned())
    }

    async fn candidates(
        &self,
        client: &reqwest::Client,
        task_id: &str,
    ) -> Result<CoreResult<Vec<String>>, String> {
        match self {
            Self::Appx {
                update_id,
                revision,
            } => {
                let files = WuClient::with_client(client.clone())
                    .fetch_download_files(update_id, revision, task_id)
                    .await
                    .map_err(|error| format!("获取下载地址失败: {error:?}"))?;
                Ok(match files {
                    CoreResult::Success(files) => {
                        CoreResult::Success(files.into_iter().map(|file| file.url).collect())
                    }
                    CoreResult::Cancelled => CoreResult::Cancelled,
                    CoreResult::Error(error) => CoreResult::Error(error),
                })
            }
            Self::Gdk { url } => {
                crate::github::configured_download_urls(url).map(CoreResult::Success)
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Package {
    pub(crate) source: GamePackageSource,
    pub(crate) file_name: String,
    pub(crate) md5: Option<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum CachePolicy {
    #[default]
    Reuse,
    Refresh,
}

pub(crate) enum Acquisition {
    Cached(PathBuf),
    Downloading(String),
}

/// Reuses a validated cache file, or starts a scoped transfer for the requested
/// source. A refresh transfers a replacement while leaving the cached package
/// usable until the downloader commits the new file.
pub(crate) async fn acquire(package: &Package, policy: CachePolicy) -> Result<Acquisition, String> {
    acquire_with_staging(package, policy, None).await
}

/// A non-retaining install downloads into its own scratch directory. It can
/// reuse a valid durable package, but never removes or replaces that package.
pub(crate) async fn acquire_with_staging(
    package: &Package,
    policy: CachePolicy,
    staging: Option<Arc<tempfile::TempDir>>,
) -> Result<Acquisition, String> {
    let file_name = safe_file_name(&package.file_name);
    let reservation = Reservation::new(&file_name)?;
    let cache_dir = game_downloads_dir();
    if staging.is_none() {
        tokio::fs::create_dir_all(&cache_dir)
            .await
            .map_err(|error| error.to_string())?;
    }
    let cached = cache_dir.join(&file_name);
    if matches!(policy, CachePolicy::Reuse)
        && tokio::fs::metadata(&cached)
            .await
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() != 0)
    {
        match verify_download_integrity(&cached, package.md5.as_deref()).await {
            Ok(()) => return Ok(Acquisition::Cached(cached)),
            Err(error) => {
                tracing::debug!(path = %cached.display(), %error, "invalid cached game package");
                if staging.is_none() {
                    let _ = remove_cached_file(&cached).await;
                }
            }
        }
    }
    let dest = staging.as_ref().map(|dir| dir.path().join(&file_name)).unwrap_or(cached);

    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.download_game_package").to_string(),
            TaskStage::READY,
        )
        .generic_title()
        .detail(file_name)
        .definition("core.download.http")
        .pausable(true)
        .kind(TaskType::Transfer)
        .in_current_scope(),
    )?;
    let transfer_id = task_id.clone();
    let source = package.source.clone();
    let md5 = package.md5.clone();

    match crate::tasks::runtime::spawn_download_task(task_id.clone(), async move {
        let result = transfer(&transfer_id, &source, dest, md5).await;
        drop(staging);
        drop(reservation);
        let (status, message) = match result {
            Ok(CoreResult::Success(path)) => (
                TaskFinishStatus::Completed,
                path.to_string_lossy().into_owned(),
            ),
            Ok(CoreResult::Cancelled) => (TaskFinishStatus::Cancelled, "取消下载".into()),
            Ok(CoreResult::Error(error)) => (TaskFinishStatus::Error, format!("{error:?}")),
            Err(error) => (TaskFinishStatus::Error, error),
        };
        finish_task(&transfer_id, status, Some(message));
    }) {
        Ok(abort) => register_abort_handle(task_id.clone(), abort),
        Err(error) => finish_task(&task_id, TaskFinishStatus::Error, Some(error)),
    }
    Ok(Acquisition::Downloading(task_id))
}

async fn transfer(
    task_id: &str,
    source: &GamePackageSource,
    dest: PathBuf,
    md5: Option<String>,
) -> Result<CoreResult<PathBuf>, String> {
    let client = download_client().map_err(|error| format!("构建 HTTP 客户端失败: {error}"))?;
    let candidates = match source.candidates(&client, task_id).await? {
        CoreResult::Success(candidates) => candidates,
        CoreResult::Cancelled => return Ok(CoreResult::Cancelled),
        CoreResult::Error(error) => return Ok(CoreResult::Error(error)),
    };
    if is_cancelled(task_id) {
        return Ok(CoreResult::Cancelled);
    }

    update_progress(
        task_id,
        ProgressUpdate::advance(0).stage(TaskStage::STARTING),
    );
    let request = DownloadRequest::new(task_id, candidates, dest).options(DownloadOptions {
        md5_expected: md5,
        ..DownloadOptions::default()
    });
    DownloaderManager::with_client(client)
        .download(&request)
        .await
        .map_err(|error| format!("{error:?}"))
}

pub(crate) async fn delete_cached(file_name: &str) -> Result<(), String> {
    let file_name = safe_file_name(file_name);
    let _reservation = Reservation::new(&file_name)?;
    let dest = game_downloads_dir().join(file_name);
    remove_cached_file(&dest).await
}

async fn remove_cached_file(dest: &Path) -> Result<(), String> {
    match tokio::fs::remove_file(dest).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    remove_download_temp(dest);
    Ok(())
}

pub(in crate::core) struct Reservation(String);

impl Reservation {
    pub(in crate::core) fn new(file_name: &str) -> Result<Self, String> {
        let key = if cfg!(windows) {
            file_name.to_lowercase()
        } else {
            file_name.to_owned()
        };
        if !RESERVED_PACKAGES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone())
        {
            return Err(format!("游戏包正在处理：{file_name}"));
        }
        Ok(Self(key))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        RESERVED_PACKAGES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::{Acquisition, CachePolicy, GamePackageSource, Package, acquire};
    use crate::tasks::task_manager::{TaskSnapshot, remove_task, snapshot_arc};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::Once;
    use std::time::{Duration, Instant};
    use tokio::time::sleep;

    const MC_1_21_93_X64_UPDATE_ID: &str = "9a1e10b3-e8e1-4d01-a2c0-c3ecac48fd13";
    const MC_1_21_93_X64_REVISION: &str = "1";
    const MC_1_21_93_X64_TEST_FILE: &str = "1.21.93-x64-test.appx";

    static LOG_INIT: Once = Once::new();

    fn init_test_logging() {
        LOG_INIT.call_once(|| {
            let _ = tracing_subscriber::fmt().with_test_writer().try_init();
        });
    }

    async fn wait_task_finished_for_test(task_id: &str, timeout: Duration) -> Arc<TaskSnapshot> {
        let started_at = Instant::now();
        let mut last_log_at = Instant::now() - Duration::from_secs(60);

        loop {
            assert!(
                started_at.elapsed() < timeout,
                "download task timed out after {:?}: {task_id}",
                timeout
            );

            if let Some(snapshot) = snapshot_arc(task_id) {
                if last_log_at.elapsed() >= Duration::from_secs(10) {
                    println!(
                        "task={} status={} stage={} done={} total={:?} percent={:?} speed={:.2}B/s message={}",
                        snapshot.id,
                        snapshot.status,
                        snapshot.stage,
                        snapshot.done,
                        snapshot.total,
                        snapshot.percent,
                        snapshot.speed_bytes_per_sec,
                        snapshot.message.as_deref().unwrap_or("")
                    );
                    last_log_at = Instant::now();
                }

                if !matches!(
                    snapshot.status.as_ref(),
                    "running" | "paused" | "pausing" | "cancelling" | "queued"
                ) {
                    return snapshot;
                }
            }

            sleep(Duration::from_millis(250)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "downloads a real 1GB+ Minecraft UWP package from Microsoft"]
    async fn download_minecraft_1_21_93_x64_from_wu_metadata() {
        init_test_logging();
        crate::utils::file_ops::create_initial_directories();

        let package = Package {
            source: GamePackageSource::Appx {
                update_id: MC_1_21_93_X64_UPDATE_ID.into(),
                revision: MC_1_21_93_X64_REVISION.into(),
            },
            file_name: MC_1_21_93_X64_TEST_FILE.into(),
            md5: None,
        };
        let Acquisition::Downloading(task_id) = acquire(&package, CachePolicy::Refresh)
            .await
            .expect("download task should be created")
        else {
            panic!("refresh should start a transfer");
        };

        println!("created download task: {task_id}");
        let snapshot = wait_task_finished_for_test(&task_id, Duration::from_secs(45 * 60)).await;
        let status = snapshot.status.as_ref();
        let message = snapshot.message.as_deref().unwrap_or("");
        assert_eq!(status, "completed", "download task failed: {message}");
        assert!(
            Path::new(message).is_file(),
            "completed task did not return an existing file path: {message}"
        );

        remove_task(&task_id);
    }
}
