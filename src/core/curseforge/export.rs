//! Export exactly one pack. Unlike an install request this has no instance
//! target, no manifest inspection/import and no writes to game data.
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::downloads::manager::{DownloadOptions, DownloadRequest, DownloaderManager};
use crate::result::CoreResult;
use crate::tasks::{
    TaskStage,
    task_manager::{
        TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task, is_cancelled,
        register_abort_handle,
    },
};

pub(crate) fn can_export(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

const TASK_PREFIX: &str = "curseforge-export-";

// Only stand-alone transfers are safe to repeat without instance-side effects.
// Keep their request private and bounded; do not serialize signed URLs into task history.
const MAX_RETRY_PLANS: usize = 48;
const RETRY_PLAN_TTL: Duration = Duration::from_secs(3600);
static RETRY_PLANS: Mutex<VecDeque<RetryPlan>> = Mutex::new(VecDeque::new());

struct RetryPlan {
    id: String,
    url: String,
    file_name: String,
    created: Instant,
}

fn remember_retry(plan: RetryPlan) {
    if let Ok(mut plans) = RETRY_PLANS.lock() {
        plans.retain(|old| old.id != plan.id && old.created.elapsed() < RETRY_PLAN_TTL);
        if plans.len() >= MAX_RETRY_PLANS {
            plans.pop_front();
        }
        plans.push_back(plan);
    }
}

fn forget_retry(id: &str) {
    if let Ok(mut plans) = RETRY_PLANS.lock() {
        plans.retain(|plan| plan.id != id);
    }
}

pub(crate) fn can_retry_managed(id: &str) -> bool {
    id.starts_with(TASK_PREFIX)
        && RETRY_PLANS.lock().is_ok_and(|plans| {
            plans
                .iter()
                .any(|plan| plan.id == id && plan.created.elapsed() < RETRY_PLAN_TTL)
        })
}

pub(crate) fn retry_managed(id: &str) -> Result<(), String> {
    use crate::tasks::task_manager::{remove_task, snapshot_arc};
    if !id.starts_with(TASK_PREFIX)
        || snapshot_arc(id)
            .is_none_or(|task| !matches!(task.status.as_ref(), "cancelled" | "error"))
    {
        return Err(t!("Tasks.retry_unavailable").to_string());
    }
    let plan = RETRY_PLANS
        .lock()
        .ok()
        .and_then(|mut plans| {
            let index = plans
                .iter()
                .position(|p| p.id == id && p.created.elapsed() < RETRY_PLAN_TTL)?;
            plans.remove(index)
        })
        .ok_or_else(|| t!("Tasks.retry_unavailable").to_string())?;
    match start_managed(plan.url.clone(), &plan.file_name) {
        Ok(()) => {
            remove_task(id);
            Ok(())
        }
        Err(error) => {
            remember_retry(plan);
            Err(error)
        }
    }
}

pub(crate) fn managed_directory() -> PathBuf {
    crate::utils::file_ops::curseforge_downloads_dir().join("standalone")
}

pub(crate) fn completed_folder(
    task_id: &str,
    status: &str,
    result: Option<&str>,
) -> Option<PathBuf> {
    if status != "completed" || !task_id.starts_with(TASK_PREFIX) {
        return None;
    }
    let file = Path::new(result?);
    let parent = file.parent()?;
    (file.is_absolute() && file.file_name().is_some() && parent == managed_directory())
        .then(|| parent.to_path_buf())
}

fn managed_file_name(file_name: &str) -> String {
    let raw = file_name.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .take(150)
        .collect();
    let safe = safe.trim_matches(['.', ' ']);
    let stem = safe
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    if safe.is_empty() {
        "download.bin".to_owned()
    } else if reserved {
        format!("_{safe}")
    } else {
        safe.to_owned()
    }
}

pub(crate) fn start_managed(url: String, file_name: &str) -> Result<(), String> {
    let client = crate::http::proxy::clients::download_client().map_err(|err| err.to_string())?;
    start_in(url, file_name, managed_directory(), client).map(|_| ())
}

fn start_in(
    url: String,
    file_name: &str,
    parent: PathBuf,
    client: reqwest::Client,
) -> Result<String, String> {
    if !can_export(&url) || !parent.is_absolute() {
        return Err(t!("CurseForge.export_invalid").to_string());
    }

    let label = managed_file_name(file_name);
    let task = create_task(
        TaskOptions::new(
            t!("TaskTitle.download_resource_file").to_string(),
            TaskStage::READY,
        )
        .id(format!("{TASK_PREFIX}{}", uuid::Uuid::new_v4()))
        .generic_title()
        .detail(label.clone())
        .kind(TaskType::Transfer)
        .pausable(true),
    )?;
    let retry_plan = (parent == managed_directory() && url.len() <= 4096).then(|| RetryPlan {
        id: task.clone(),
        url: url.clone(),
        file_name: label.clone(),
        created: Instant::now(),
    });
    let id = task.clone();
    // Cancellation can abort this future before its completion branch runs.
    // Keep the isolated repeat request before registering the abort handle.
    if let Some(plan) = retry_plan {
        remember_retry(plan);
    }
    let handle = match crate::tasks::runtime::spawn_download_task(task.clone(), async move {
        let result = async {
            tokio::fs::create_dir_all(&parent)
                .await
                .map_err(|err| err.to_string())?;
            let stage = tempfile::Builder::new()
                .prefix(".bmcbl-cf-")
                .tempdir_in(&parent)
                .map_err(|err| err.to_string())?;
            let request = DownloadRequest::new(&id, vec![url], stage.path().join("cf-file"))
                .options(DownloadOptions::default());
            let source = match DownloaderManager::with_client(client)
                .download(&request)
                .await
            {
                Ok(CoreResult::Success(path)) => path,
                Ok(CoreResult::Cancelled) => return Err(t!("common.cancel").to_string()),
                Ok(CoreResult::Error(err)) | Err(err) => return Err(err.to_string()),
            };

            let export_task = id.clone();
            // Publish only on success and do not touch any preexisting destination,
            // including one created while the remote transfer was in progress.
            tokio::task::spawn_blocking(move || {
                let _keep_staging_alive = stage;
                publish(&source, &parent, &label, || is_cancelled(&export_task)).map_err(|err| {
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        t!("CurseForge.export_exists").to_string()
                    } else {
                        err.to_string()
                    }
                })
            })
            .await
            .map_err(|err| err.to_string())?
        }
        .await;
        match result {
            Ok(path) => {
                forget_retry(&id);
                finish_task(
                    &id,
                    TaskFinishStatus::Completed,
                    Some(path.to_string_lossy().into_owned()),
                );
            }
            Err(err) if is_cancelled(&id) => {
                finish_task(&id, TaskFinishStatus::Cancelled, Some(err));
            }
            Err(err) => {
                finish_task(&id, TaskFinishStatus::Error, Some(err));
            }
        }
    }) {
        Ok(handle) => handle,
        Err(err) => {
            forget_retry(&task);
            finish_task(&task, TaskFinishStatus::Error, Some(err.clone()));
            return Err(err);
        }
    };
    register_abort_handle(task.clone(), handle);
    Ok(task)
}

fn publish(
    source: &Path,
    parent: &Path,
    file_name: &str,
    cancelled: impl Fn() -> bool,
) -> std::io::Result<PathBuf> {
    let mut source = std::fs::File::open(source)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut source, staged.as_file_mut())?;
    staged.flush()?;

    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((file_name, ""));
    for index in 1..=1000 {
        if cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let name = match (index, extension) {
            (1, _) => file_name.to_owned(),
            (_, "") => format!("{stem} ({index})"),
            _ => format!("{stem} ({index}).{extension}"),
        };
        let destination = parent.join(name);
        match staged.persist_noclobber(&destination) {
            Ok(_) => return Ok(destination),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => staged = err.file,
            Err(err) => return Err(err.error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::{can_export, completed_folder, managed_directory, managed_file_name, publish};

    #[test]
    fn export_keeps_an_existing_destination_and_cancellation_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source.mcpack");
        let existing = tmp.path().join("existing.mcpack");
        std::fs::write(&source, b"new pack").unwrap();
        std::fs::write(&existing, b"keep").unwrap();
        let saved = publish(&source, tmp.path(), "existing.mcpack", || false).unwrap();
        assert_eq!(saved, tmp.path().join("existing (2).mcpack"));
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
        assert_eq!(std::fs::read(&saved).unwrap(), b"new pack");
        assert!(publish(&source, tmp.path(), "cancelled.mcpack", || true).is_err());
        assert!(!tmp.path().join("cancelled.mcpack").exists());
    }

    #[test]
    fn only_completed_standalone_tasks_can_open_the_managed_folder() {
        let dir = managed_directory();
        let file = dir.join("example.mcpack");
        let path = Some(file.to_str().unwrap());
        assert_eq!(
            completed_folder("curseforge-export-1", "completed", path),
            dir.is_absolute().then_some(dir)
        );
        assert_eq!(completed_folder("curseforge-export-1", "error", path), None);
        assert_eq!(completed_folder("other-1", "completed", path), None);
        assert_eq!(
            completed_folder(
                "curseforge-export-1",
                "completed",
                Some("other/test.mcpack")
            ),
            None
        );
    }

    #[test]
    fn managed_names_have_no_paths_or_windows_devices() {
        assert_eq!(managed_file_name("../../example.mcpack"), "example.mcpack");
        assert_eq!(
            managed_file_name(r"../sandbox\..\CON.mcpack"),
            "_CON.mcpack"
        );
        assert_eq!(managed_file_name(".."), "download.bin");
        assert_eq!(
            managed_file_name("world:pack.mcworld"),
            "world_pack.mcworld"
        );
    }

    #[tokio::test]
    async fn standalone_download_publishes_file_and_completed_task_path() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        const BODY: &[u8] = b"BMCBL local-only transfer fixture";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/fixture.mcpack", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while request.len() < 8192 && !request.ends_with(b"\r\n\r\n") {
                        let Ok(byte) = conn.read_u8().await else {
                            return;
                        };
                        request.push(byte);
                    }
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    let _ = conn.write_all(header.as_bytes()).await;
                    if !request.starts_with(b"HEAD ") {
                        let _ = conn.write_all(BODY).await;
                    }
                });
            }
        });

        crate::tasks::runtime::initialize_app_runtime().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("standalone");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let id = super::start_in(url, "fixture.mcpack", directory.clone(), client).unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(25),
            crate::tasks::task_manager::wait_for_task(&id),
        )
        .await;
        server.abort();
        let task = result.unwrap().unwrap();
        assert_eq!(task.status.as_ref(), "completed", "{:?}", task.message);
        let saved = directory.join("fixture.mcpack");
        assert_eq!(task.message.as_deref(), saved.to_str());
        assert_eq!(std::fs::read(&saved).unwrap(), BODY);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    }

    #[test]
    fn export_only_accepts_an_http_asset_url_without_embedded_credentials() {
        assert!(can_export("https://edge.forgecdn.net/files/example.mcpack"));
        assert!(!can_export("file:///test.mcpack"));
        assert!(!can_export("https://user:password@example.com/test.mcpack"));
    }
}
