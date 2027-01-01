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

pub(crate) const GDK_CDN_BASES: [&str; 10] = [
    "http://assets1.xboxlive.com",
    "http://assets2.xboxlive.com",
    "http://assets1.xboxlive.cn",
    "http://assets2.xboxlive.cn",
    "http://d1.xboxlive.cn",
    "http://d2.xboxlive.cn",
    "http://xvcf1.xboxlive.com",
    "http://xvcf2.xboxlive.com",
    "http://d1.xboxlive.com",
    "http://d2.xboxlive.com",
];

#[derive(Clone, Debug)]
pub(crate) enum GamePackageSource {
    Appx { update_id: String, revision: String },
    Gdk { url: reqwest::Url, automatic: bool },
}

impl GamePackageSource {
    pub(crate) fn catalog(package_id: &str, is_gdk: bool) -> Result<Self, String> {
        if is_gdk {
            let url = reqwest::Url::parse(package_id).map_err(|_| "missing_gdk_source")?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err("missing_gdk_source".into());
            }
            return Ok(Self::Gdk { url, automatic: true });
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

    pub(crate) fn gdk_on_cdn(package_id: &str, base: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(package_id).map_err(|_| "missing_gdk_source")?;
        let (_, url) = cdn_nodes(&url)
            .find(|(node, _)| *node == base)
            .ok_or("missing_gdk_source")?;
        Ok(Self::Gdk { url, automatic: false })
    }

    pub(crate) fn gdk_version(&self) -> Option<String> {
        let Self::Gdk { url, .. } = self else {
            return None;
        };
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
            Self::Gdk { url, automatic } => {
                if !xbox_origin(url) {
                    return crate::github::configured_download_urls(url.as_str()).map(CoreResult::Success);
                }
                if !automatic {
                    return Ok(CoreResult::Success(vec![url.to_string()]));
                }
                let mut nodes = crate::utils::network::probe_nodes(client, cdn_nodes(url)).await;
                nodes.sort_by_key(|node| node.base.strip_prefix("http://") != url.host_str());
                // Proxies can strip Range. Keep ordinary download fallback if no probe worked.
                if nodes.iter().any(|node| node.error.is_none()) {
                    nodes.retain(|node| node.error.is_none());
                }
                let urls = nodes.into_iter().map(|node| node.url).collect();
                Ok(CoreResult::Success(urls))
            }
        }
    }
}

// Only Xbox catalog paths may be sent to another Xbox host. Third-party
// sources, credentials and custom ports must stay with their original origin.
fn xbox_origin(url: &reqwest::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && GDK_CDN_BASES.iter().any(|base| base.strip_prefix("http://") == url.host_str())
}

pub(crate) fn supports_cdn(package_id: &str) -> bool {
    reqwest::Url::parse(package_id).is_ok_and(|url| xbox_origin(&url))
}

pub(crate) fn cdn_nodes(
    original: &reqwest::Url,
) -> impl Iterator<Item = (&'static str, reqwest::Url)> {
    let supported = xbox_origin(original);
    GDK_CDN_BASES.into_iter().filter_map(move |base| {
        if !supported {
            return None;
        }
        let mut url = original.clone();
        url.set_host(Some(base.strip_prefix("http://")?)).ok()?;
        url.set_fragment(None);
        Some((base, url))
    })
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

    #[tokio::test]
    async fn gdk_cdn_manual_selection_pinned() {
        use crate::result::CoreResult;
        let original = "https://assets1.xboxlive.cn/11/game%20build.msixvc?key=a%2Fb";
        let client = reqwest::Client::new();
        let source = GamePackageSource::gdk_on_cdn(original, "http://assets2.xboxlive.cn").unwrap();
        let CoreResult::Success(urls) = source.candidates(&client, "").await.unwrap() else {
            panic!("missing GDK candidates");
        };
        assert_eq!(urls, ["https://assets2.xboxlive.cn/11/game%20build.msixvc?key=a%2Fb"]);
        assert!(!super::supports_cdn("https://example.org/game.msixvc"));
        assert!(!super::supports_cdn("https://assets1.xboxlive.cn:8888/game.msixvc"));
    }

    #[tokio::test]
    async fn gdk_cdn_measures_before_sampling_and_skips_forbidden() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = reqwest::Proxy::http(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let client = reqwest::Client::builder().proxy(proxy).build().unwrap();
        let server = tokio::spawn(async move {
            let count = super::GDK_CDN_BASES.len();
            for index in 0..count * 2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                let line = lines.next_line().await.unwrap().unwrap();
                let mut range = false;
                while let Some(header) = lines.next_line().await.unwrap() {
                    if header.is_empty() { break; }
                    range |= header.eq_ignore_ascii_case("range: bytes=0-65535");
                }
                if index < count {
                    assert!(line.starts_with("HEAD "));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").await.unwrap();
                } else if line.contains("assets1.xboxlive.cn") {
                    socket.write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n").await.unwrap();
                } else {
                    assert!(line.starts_with("GET ") && range);
                    socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-65535/90000\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n").await.unwrap();
                    socket.write_all(&[1; 65536]).await.unwrap();
                }
            }
        });
        let original = "http://d2.xboxlive.com/11/game.msixvc";
        let source = GamePackageSource::catalog(original, true).unwrap();
        let super::CoreResult::Success(urls) = source.candidates(&client, "").await.unwrap() else {
            panic!("missing GDK candidates");
        };
        server.await.unwrap();
        assert_eq!(urls[0], original);
        assert_eq!(urls.len(), super::GDK_CDN_BASES.len() - 1);
        assert!(!urls.iter().any(|url| url.contains("assets1.xboxlive.cn")));
    }

    #[tokio::test]
    async fn gdk_cdn_forbidden_moves_to_next_host_without_retrying() {
        use super::{CoreResult, DownloadOptions, DownloadRequest, DownloaderManager, TaskOptions, TaskStage, create_task};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = reqwest::Proxy::http(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let client = reqwest::Client::builder().proxy(proxy).build().unwrap();
        let original = "http://assets1.xboxlive.cn/11/game.msixvc";
        crate::tasks::runtime::initialize_app_runtime().unwrap();
        let urls = vec![original.to_owned(), original.replace("assets1", "assets2")];
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in [
                "403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut socket).lines();
                requests.push(lines.next_line().await.unwrap().unwrap());
                while lines.next_line().await.unwrap().is_some_and(|line| !line.is_empty()) {}
                socket.write_all(format!("HTTP/1.1 {response}").as_bytes()).await.unwrap();
            }
            requests
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("26.60.msixvc");
        let id = create_task(TaskOptions::new("GDK CDN test", TaskStage::DOWNLOADING)).unwrap();
        let request = DownloadRequest::new(&id, urls.clone(), dest.clone()).options(DownloadOptions {
            threads: Some(1),
            md5_expected: Some("900150983cd24fb0d6963f7d28e17f72".into()),
            ..Default::default()
        });
        let result = DownloaderManager::with_client(client).download(&request).await;
        remove_task(&id);
        assert!(matches!(result.unwrap(), CoreResult::Success(_)));
        assert_eq!(std::fs::read(dest).unwrap(), b"abc");
        assert_eq!(server.await.unwrap(), urls.iter().map(|url| format!("GET {url} HTTP/1.1")).collect::<Vec<_>>());
    }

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
