use crate::tasks::TaskStage;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::debug;

use crate::downloads::integrity::verify_download_integrity;
use crate::downloads::manager::{DownloadOptions, DownloadRequest, DownloaderManager};
use crate::http::proxy::clients::download_client;
use crate::result::CoreResult;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task,
    is_cancelled, register_abort_handle, update_progress,
};
use crate::utils::file_ops;

pub(super) fn safe_file_name(file_name: &str) -> String {
    Path::new(file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin")
        .to_string()
}

fn sanitize_filename(name: &str) -> String {
    let trimmed = name.trim();
    let mut s = trimmed.replace(['\\', '/', ':', '*', '?', '\"', '<', '>', '|'], "_");
    while s.ends_with('.') {
        s.pop();
    }
    if s.is_empty() {
        "download.bin".to_string()
    } else {
        s
    }
}

fn task_target_name(file_name: &str) -> String {
    Path::new(file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(file_name)
        .to_string()
}

pub(super) fn remove_download_temp(dest: &Path) {
    let temp_dest = crate::downloads::manager::temp_download_path(dest);
    if temp_dest.exists() {
        let _ = fs::remove_file(temp_dest);
    }
}

fn mod_downloads_dir() -> PathBuf {
    file_ops::mod_downloads_dir()
}

pub(super) async fn local_file_ok(dest: &Path, md5: &Option<String>) -> bool {
    if !dest.exists() {
        return false;
    }
    match verify_download_integrity(dest, md5.as_deref()).await {
        Ok(()) => true,
        Err(error) => {
            debug!(
                "local download integrity failed; removing corrupt file path={} error={}",
                dest.to_string_lossy(),
                error
            );
            let _ = fs::remove_file(dest);
            remove_download_temp(dest);
            false
        }
    }
}

/// Delete a completed file from the BMCBL cache using its task-reported path.
///
/// # Errors
///
/// Returns an error when the path is outside the BMCBL cache or cannot be
/// removed.
pub async fn delete_download_path(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !path.starts_with(file_ops::cache_dir()) {
        return Err("只能删除 BMCBL 缓存目录中的下载文件".into());
    }

    if path.exists() {
        if path.is_file() {
            fs::remove_file(&path).map_err(|error| error.to_string())?;
            debug!("Deleted cached download: {}", path.display());
        } else {
            return Err("目标不是文件，无法删除".into());
        }
    }
    remove_download_temp(&path);
    Ok(())
}

pub async fn download_resource(
    url: String,
    file_name: String,
    md5: Option<String>,
    force_download: Option<bool>,
    download_options: Option<DownloadOptions>,
) -> Result<String, String> {
    download_resource_to_dir(
        mod_downloads_dir(),
        url,
        file_name,
        md5,
        force_download,
        download_options,
    )
    .await
}

async fn download_resource_to_dir(
    downloads_dir: PathBuf,
    url: String,
    file_name: String,
    md5: Option<String>,
    force_download: Option<bool>,
    download_options: Option<DownloadOptions>,
) -> Result<String, String> {
    let urls = crate::github::configured_download_urls(&url)?;
    let client = download_client().map_err(|e| format!("构建 HTTP 客户端失败: {}", e))?;

    fs::create_dir_all(&downloads_dir).map_err(|e| e.to_string())?;
    let safe_name = safe_file_name(&file_name);
    let dest = downloads_dir.join(&safe_name);

    let force = force_download.unwrap_or(false);
    if !force && local_file_ok(&dest, &md5).await {
        let task_id = create_task(
            TaskOptions::new(
                t!("TaskTitle.download_resource_file").to_string(),
                TaskStage::READY,
            )
            .generic_title()
            .detail(task_target_name(&safe_name))
            .pausable(true)
            .kind(TaskType::Transfer)
            .in_current_scope(),
        )?;
        let dest_str = dest.to_string_lossy().to_string();
        finish_task(&task_id, TaskFinishStatus::Completed, Some(dest_str));
        return Ok(task_id);
    }
    if force && dest.exists() {
        let _ = fs::remove_file(&dest);
        remove_download_temp(&dest);
    }

    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.download_resource_file").to_string(),
            TaskStage::READY,
        )
        .generic_title()
        .detail(task_target_name(&safe_name))
        .pausable(true)
        .kind(TaskType::Transfer)
        .in_current_scope(),
    )?;

    let manager = DownloaderManager::with_client(client);
    let dest_clone = dest.clone();
    let task_id_clone = task_id.clone();

    let abort_handle =
        match crate::tasks::runtime::spawn_download_task(task_id.clone(), async move {
            if is_cancelled(&task_id_clone) {
                finish_task(
                    &task_id_clone,
                    TaskFinishStatus::Cancelled,
                    Some("cancelled before start".into()),
                );
                return;
            }

            update_progress(
                &task_id_clone,
                ProgressUpdate::advance(0).stage(TaskStage::STARTING),
            );

            let mut options = download_options.unwrap_or_default();
            if options.md5_expected.is_none() {
                options.md5_expected = md5;
            }
            let request = DownloadRequest::new(task_id_clone.clone(), urls, dest_clone.clone())
                .options(options);
            let res = manager.download(&request).await;

            match res {
                Ok(CoreResult::Success(final_path)) => {
                    let dest_str = final_path.to_string_lossy().to_string();
                    finish_task(&task_id_clone, TaskFinishStatus::Completed, Some(dest_str));
                }
                Ok(CoreResult::Cancelled) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Cancelled,
                        Some("user cancelled".into()),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
                Ok(CoreResult::Error(e)) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Error,
                        Some(format!("{:?}", e)),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
                Err(e) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Error,
                        Some(format!("{:?}", e)),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
            }
        }) {
            Ok(abort_handle) => abort_handle,
            Err(error) => {
                finish_task(&task_id, TaskFinishStatus::Error, Some(error));
                return Ok(task_id);
            }
        };
    register_abort_handle(task_id.clone(), abort_handle);

    Ok(task_id)
}

/// Download a CurseForge package through an already-owned task.
///
/// The caller owns task creation and terminal status. This keeps a multi-stage install
/// (download -> inspect -> import) on one task instead of nesting a second download task.
pub async fn download_for_task(
    task_id: &str,
    url: String,
    file_name: String,
    md5: Option<String>,
    download_options: Option<DownloadOptions>,
) -> Result<PathBuf, String> {
    let urls = crate::github::configured_download_urls(&url)?;
    let client = download_client().map_err(|e| format!("构建 HTTP 客户端失败: {}", e))?;

    let cache_dir = file_ops::curseforge_downloads_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
    let safe_name = sanitize_filename(&file_name);
    let dest = cache_dir.join(&safe_name);

    let mut options = download_options.unwrap_or_default();
    if options.md5_expected.is_none() {
        options.md5_expected = md5;
    }
    let manager = DownloaderManager::with_client(client);
    let request = DownloadRequest::new(task_id, urls, dest.clone()).options(options);
    match manager.download(&request).await {
        Ok(CoreResult::Success(path)) => Ok(path),
        Ok(CoreResult::Cancelled) => Err("下载已取消".to_string()),
        Ok(CoreResult::Error(error)) | Err(error) => {
            let _ = tokio::fs::remove_file(&dest).await;
            remove_download_temp(&dest);
            Err(format!("下载失败: {error:?}"))
        }
    }
}

/// Download a remote file into the categorized CurseForge download cache.
///
/// This mirrors the upstream tauri command `download_resource_to_cache` and integrates with the
/// global task manager so GPUI can display progress.
pub async fn download_resource_to_cache(
    url: String,
    file_name: String,
    md5: Option<String>,
    download_options: Option<DownloadOptions>,
) -> Result<String, String> {
    let urls = crate::github::configured_download_urls(&url)?;
    let client = download_client().map_err(|e| format!("构建 HTTP 客户端失败: {}", e))?;

    let cache_dir = file_ops::curseforge_downloads_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
    let safe_name = sanitize_filename(&file_name);
    let dest = cache_dir.join(&safe_name);

    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.download_cache_file").to_string(),
            TaskStage::READY,
        )
        .generic_title()
        .detail(task_target_name(&safe_name))
        .pausable(true)
        .kind(TaskType::Transfer)
        .in_current_scope(),
    )?;

    let manager = DownloaderManager::with_client(client);
    let dest_clone = dest.clone();
    let task_id_clone = task_id.clone();

    let abort_handle =
        match crate::tasks::runtime::spawn_download_task(task_id.clone(), async move {
            if is_cancelled(&task_id_clone) {
                finish_task(
                    &task_id_clone,
                    TaskFinishStatus::Cancelled,
                    Some("cancelled before start".into()),
                );
                return;
            }

            update_progress(
                &task_id_clone,
                ProgressUpdate::advance(0).stage(TaskStage::STARTING),
            );

            let mut options = download_options.unwrap_or_default();
            if options.md5_expected.is_none() {
                options.md5_expected = md5;
            }
            let request = DownloadRequest::new(task_id_clone.clone(), urls, dest_clone.clone())
                .options(options);
            let res = manager.download(&request).await;

            match res {
                Ok(CoreResult::Success(final_path)) => {
                    let dest_str = final_path.to_string_lossy().to_string();
                    finish_task(&task_id_clone, TaskFinishStatus::Completed, Some(dest_str));
                }
                Ok(CoreResult::Cancelled) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Cancelled,
                        Some("user cancelled".into()),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
                Ok(CoreResult::Error(e)) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Error,
                        Some(format!("{:?}", e)),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
                Err(e) => {
                    finish_task(
                        &task_id_clone,
                        TaskFinishStatus::Error,
                        Some(format!("{:?}", e)),
                    );
                    let _ = tokio::fs::remove_file(&dest_clone).await;
                }
            }
        }) {
            Ok(abort_handle) => abort_handle,
            Err(error) => {
                finish_task(&task_id, TaskFinishStatus::Error, Some(error));
                return Ok(task_id);
            }
        };
    register_abort_handle(task_id.clone(), abort_handle);

    Ok(task_id)
}
