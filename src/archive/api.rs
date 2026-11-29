use crate::archive::zip::{ZipConflictPolicy, extract_from_path};
use crate::config::settings::read;
use crate::core::minecraft::appx::utils::{patch_manifest, read_manifest_identity};
use crate::core::minecraft::key_patcher::{PatchResult, patch_path};
use crate::result::CoreResult;
use crate::tasks::TaskStage;
use crate::tasks::runtime::spawn_archive_task;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task,
    update_progress,
};
use crate::utils::file_ops;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, error, info};

fn task_target_name(name: &str, fallback: &str) -> String {
    Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn finish_error(task_id: &str, message: impl Into<String>) {
    let message = message.into();
    error!(task_id, message = %message, "archive task failed");
    finish_task(task_id, TaskFinishStatus::Error, Some(message));
}

fn remove_file_if_exists(path: &Path, context: &str) -> bool {
    if !path.exists() {
        return true;
    }

    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) => {
            error!("{context}: {} ({error})", path.display());
            false
        }
    }
}

pub async fn import_appx(source_path: String, file_name: Option<String>) -> Result<String, String> {
    debug!(
        "import_appx: source_path='{}', file_name='{:?}'",
        source_path, file_name
    );

    let task_label = file_name
        .as_deref()
        .map(|name| task_target_name(name, "导入安装包"))
        .unwrap_or_else(|| task_target_name(&source_path, "导入安装包"));
    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.import_package").to_string(),
            TaskStage::QUEUED,
        )
        .generic_title()
        .detail(task_label)
        .definition("core.install.zip")
        .kind(TaskType::Stage)
        .in_current_scope(),
    )?;

    if let Err(error) = spawn_archive_task(task_id.clone(), {
        let task_id = task_id.clone();
        async move {
            run_import_appx_task(task_id, source_path, file_name).await;
        }
    }) {
        finish_error(&task_id, error);
    }

    Ok(task_id)
}

async fn run_import_appx_task(task_id: String, source_path: String, file_name: Option<String>) {
    update_progress(
        &task_id,
        ProgressUpdate::advance(0).stage(TaskStage::STARTING),
    );

    let source = Path::new(&source_path);
    if !source.exists() || !source.is_file() {
        finish_error(&task_id, format!("源文件不存在或不是文件：{source_path}"));
        return;
    }

    let destination_file_name = file_name.unwrap_or_else(|| {
        source
            .file_name()
            .and_then(|name| name.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "import_unknown.appx".to_string())
    });
    let destination_file_name = if destination_file_name.to_lowercase().ends_with(".appx") {
        destination_file_name
    } else {
        format!("{destination_file_name}.appx")
    };

    let versions_root = file_ops::bmcbl_subdir("versions");
    if let Err(error) = fs::create_dir_all(&versions_root) {
        finish_error(
            &task_id,
            format!(
                "创建 versions 目录失败：{} ({})",
                error,
                versions_root.display()
            ),
        );
        return;
    }

    let stem = Path::new(&destination_file_name)
        .file_stem()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "import_unknown".to_string());
    let extract_to = versions_root.join(stem);

    let extract_to_str = match extract_to.to_str() {
        Some(value) => value.to_string(),
        None => {
            finish_error(
                &task_id,
                format!("invalid extract path (non-utf8): {}", extract_to.display()),
            );
            return;
        }
    };

    match extract_from_path(
        source,
        &extract_to_str,
        ZipConflictPolicy::Replace,
        task_id.clone(),
    )
    .await
    {
        Ok(CoreResult::Success(())) => {
            update_progress(
                &task_id,
                ProgressUpdate::advance(0).stage(TaskStage::PREPARING_FILES),
            );
            let signature_path = extract_to.join("AppxSignature.p7x");
            remove_file_if_exists(&signature_path, "删除 AppxSignature.p7x 失败");
            if let Err(error) = fs::create_dir_all(extract_to.join("mods")) {
                finish_error(&task_id, format!("创建 mods 目录失败：{error}"));
                return;
            }
            finish_task(
                &task_id,
                TaskFinishStatus::Completed,
                Some(format!("已导入到 {}", extract_to.display())),
            );
            crate::core::version::catalog_events::notify_local_versions_changed([
                extract_to.clone()
            ]);
        }
        Ok(CoreResult::Cancelled) => {
            finish_task(
                &task_id,
                TaskFinishStatus::Cancelled,
                Some("user cancelled".into()),
            );
        }
        Ok(CoreResult::Error(error)) => {
            finish_error(&task_id, format!("extract error: {error}"));
        }
        Err(error) => {
            finish_error(&task_id, format!("extract failed: {error}"));
        }
    }
}

/// Controls installation-specific behavior while extracting an Appx package.
#[derive(Clone, Copy, Debug)]
pub struct AppxExtractOptions {
    /// Select whether existing paths are replaced or preserved.
    pub conflict_policy: ZipConflictPolicy,
    /// Remove `AppxSignature.p7x` after extraction.
    pub remove_signature: bool,
}

pub async fn extract_zip_appx(
    file_name: String,
    destination: String,
    options: AppxExtractOptions,
) -> Result<String, String> {
    debug!(
        "extract_zip_appx: file_name='{}', destination='{}', conflict_policy={:?}, remove_signature={}",
        file_name, destination, options.conflict_policy, options.remove_signature
    );

    let task_target = task_target_name(&file_name, "游戏版本");
    let task_id = create_task(
        TaskOptions::new(t!("TaskTitle.install_game").to_string(), TaskStage::QUEUED)
            .generic_title()
            .detail(task_target)
            .definition("core.install.minecraft")
            .kind(TaskType::Stage)
            .in_current_scope(),
    )?;

    if let Err(error) = spawn_archive_task(task_id.clone(), {
        let task_id = task_id.clone();
        async move {
            run_extract_zip_appx_task(task_id, file_name, destination, options).await;
        }
    }) {
        finish_error(&task_id, error);
    }

    Ok(task_id)
}

async fn run_extract_zip_appx_task(
    task_id: String,
    file_name: String,
    destination: String,
    options: AppxExtractOptions,
) {
    update_progress(
        &task_id,
        ProgressUpdate::advance(0).stage(TaskStage::STARTING),
    );

    let versions_root = file_ops::bmcbl_subdir("versions");
    if let Err(error) = fs::create_dir_all(&versions_root) {
        finish_error(
            &task_id,
            format!(
                "创建 versions 目录失败：{} ({})",
                error,
                versions_root.display()
            ),
        );
        return;
    }

    let preferred_stem = Path::new(&file_name)
        .file_stem()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_default();

    let stem = if preferred_stem.trim().is_empty() {
        Path::new(&destination)
            .file_stem()
            .and_then(|name| name.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "unknown".to_string())
    } else {
        preferred_stem
    };

    let extract_to: PathBuf = versions_root.join(stem);
    if extract_to.exists() && options.conflict_policy == ZipConflictPolicy::PreserveExisting {
        finish_error(
            &task_id,
            format!("安装目录已存在，请显式选择覆盖：{}", extract_to.display()),
        );
        return;
    }

    let extract_to_str = match extract_to.to_str() {
        Some(value) => value.to_string(),
        None => {
            finish_error(
                &task_id,
                format!("invalid extract path (non-utf8): {}", extract_to.display()),
            );
            return;
        }
    };

    match extract_from_path(
        Path::new(&destination),
        &extract_to_str,
        options.conflict_policy,
        task_id.clone(),
    )
    .await
    {
        Ok(CoreResult::Success(())) => {
            // ZIP has crossed its atomic rename boundary. Finish post-processing coherently even
            // if a cancellation request arrives after commit.
            if !finish_appx_install(&task_id, &extract_to, options.remove_signature).await {
                return;
            }

            finish_task(
                &task_id,
                TaskFinishStatus::Completed,
                Some(format!("已安装到 {}", extract_to.display())),
            );
            crate::core::version::catalog_events::notify_local_versions_changed([
                extract_to.clone()
            ]);
        }
        Ok(CoreResult::Cancelled) => {
            finish_task(
                &task_id,
                TaskFinishStatus::Cancelled,
                Some("user cancelled".into()),
            );
        }
        Ok(CoreResult::Error(error)) => {
            finish_error(&task_id, format!("extract error: {error}"));
        }
        Err(error) => {
            finish_error(&task_id, format!("extract failed: {error}"));
        }
    }
}

async fn finish_appx_install(task_id: &str, extract_to: &Path, remove_signature: bool) -> bool {
    update_progress(
        task_id,
        ProgressUpdate::advance(0).stage(TaskStage::PREPARING_FILES),
    );

    if remove_signature {
        let signature_path = extract_to.join("AppxSignature.p7x");
        if !remove_file_if_exists(&signature_path, "删除 AppxSignature.p7x 失败") {
            finish_error(task_id, "删除 AppxSignature.p7x 失败");
            return false;
        }
    }

    if let Err(error) = fs::create_dir_all(extract_to.join("mods")) {
        finish_error(task_id, format!("创建 mods 目录失败：{error}"));
        return false;
    }

    if let Ok(config) = read() {
        if config.game.modify_appx_manifest {
            update_progress(
                task_id,
                ProgressUpdate::advance(0).stage(TaskStage::PATCHING),
            );
            match patch_manifest(extract_to) {
                Ok(true) => debug!("Manifest 修改成功: {}", extract_to.display()),
                Ok(false) => debug!("未找到 Manifest，跳过修改: {}", extract_to.display()),
                Err(error) => {
                    finish_error(task_id, format!("patch manifest failed: {error}"));
                    return false;
                }
            }
        }
    }

    let Ok((_identity_name, version)) =
        read_manifest_identity(std::path::Path::new(extract_to)).await
    else {
        debug!(
            "获取 Manifest Identity 失败，跳过旧版本补丁: {}",
            extract_to.display()
        );
        return true;
    };

    let mut version_parts = version
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));
    let major = version_parts.next().unwrap_or(0);
    let minor = version_parts.next().unwrap_or(0);
    let needs_patch = (major < 1) || (major == 1 && minor < 21);
    if !needs_patch {
        return true;
    }

    update_progress(
        task_id,
        ProgressUpdate::advance(0).stage(TaskStage::PATCHING),
    );
    let extract_clone = extract_to.to_path_buf();
    match crate::tasks::runtime::blocking::run_archive(move || patch_path(&extract_clone)).await {
        Ok(Ok(PatchResult::Patched(backup_path))) => {
            info!("旧版补丁应用成功，备份文件：{}", backup_path.display());
            true
        }
        Ok(Ok(PatchResult::NotApplicable)) => {
            debug!("旧版补丁不适用: {}", extract_to.display());
            true
        }
        Ok(Err(error)) => {
            finish_error(task_id, format!("patch error: {error:?}"));
            false
        }
        Err(error) => {
            finish_error(task_id, format!("patch join error: {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AppxExtractOptions, ZipConflictPolicy, extract_zip_appx};
    use crate::tasks::task_manager::{TaskSnapshot, remove_task, snapshot_arc};
    use crate::utils::file_ops;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::time::sleep;

    const CURL_DOWNLOADED_APPX_PATH: &str = "C:\\Users\\Administrator\\Desktop\\BMCBL\\target\\debug\\BMCBL\\downloads\\curl-1.21.100.appx";
    const CURL_DOWNLOADED_APPX_NAME: &str = "curl-1.21.100.appx";
    async fn wait_task_finished_for_test(task_id: &str, timeout: Duration) -> Arc<TaskSnapshot> {
        let started_at = Instant::now();
        let mut last_log_at = Instant::now() - Duration::from_secs(60);

        loop {
            assert!(
                started_at.elapsed() < timeout,
                "archive task timed out after {:?}: {task_id}",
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
    #[ignore = "extracts a locally downloaded Minecraft UWP appx using the archive pipeline"]
    async fn extract_locally_downloaded_valid_uwp_appx() {
        crate::utils::file_ops::create_initial_directories();

        assert!(
            Path::new(CURL_DOWNLOADED_APPX_PATH).is_file(),
            "missing local appx for extraction test: {}",
            CURL_DOWNLOADED_APPX_PATH
        );

        let extracted_dir = file_ops::bmcbl_subdir("versions").join("curl-1.21.100");
        if extracted_dir.exists() {
            std::fs::remove_dir_all(&extracted_dir)
                .expect("failed to remove previous extracted version dir");
        }

        let task_id = extract_zip_appx(
            CURL_DOWNLOADED_APPX_NAME.to_string(),
            CURL_DOWNLOADED_APPX_PATH.to_string(),
            AppxExtractOptions {
                conflict_policy: ZipConflictPolicy::Replace,
                remove_signature: true,
            },
        )
        .await
        .expect("archive task should be created");

        println!("created archive task: {task_id}");
        let snapshot = wait_task_finished_for_test(&task_id, Duration::from_secs(30 * 60)).await;
        let status = snapshot.status.as_ref();
        let message = snapshot.message.as_deref().unwrap_or("");
        assert_eq!(status, "completed", "archive task failed: {message}");
        assert!(
            extracted_dir.is_dir(),
            "archive task completed but extracted dir is missing: {}",
            extracted_dir.display()
        );

        remove_task(&task_id);
    }
}
