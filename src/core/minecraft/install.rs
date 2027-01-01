use super::game_package::{self, Acquisition, CachePolicy, GamePackageSource, Package};
use super::paths::GameDataLocation;
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::core::levilamina::{self, LeviLaminaInstallRequest};
use crate::tasks::TaskStage;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tracing::{info, warn};

use crate::tasks::task_manager::{
    self, ProgressUpdate, TaskFinishStatus, TaskOptions, TaskScope, TaskSnapshot, TaskType,
};

mod content;
pub(crate) use content::ContentImport;

static NEXT_GAME_INSTALL_ID: AtomicU64 = AtomicU64::new(1);
const INSTALL_PROGRESS_TOTAL: u64 = 10_000;

pub(crate) struct GameInstallRequest {
    pub(crate) loader_mode: crate::core::version::settings::LoaderMode,
    pub(crate) package_key: String,
    pub(crate) version_label: String,
    pub(crate) install_folder: String,
    pub(crate) install_parent: Option<PathBuf>,
    pub(crate) icon_png: Option<Arc<[u8]>>,
    pub(crate) data_location: GameDataLocation,
    pub(crate) package: Package,
    pub(crate) cache_policy: CachePolicy,
    pub(crate) keep_downloaded_package: bool,
    pub(crate) levilamina_version: Option<String>,
    pub(crate) levilamina_mod: Option<LeviLaminaModInstall>,
    pub(crate) content_import: Option<ContentImport>,
}

pub(crate) struct LeviLaminaModInstall {
    pub(crate) package_id: String,
    pub(crate) version: String,
}

pub(crate) fn start(
    mut request: GameInstallRequest,
    launch_ready: Option<tokio::sync::oneshot::Sender<LaunchVersionEntry>>,
) -> Result<Arc<str>, String> {
    use crate::core::version::settings::LoaderMode;
    if request.loader_mode != LoaderMode::BLoader {
        if !cfg!(windows) || !matches!(request.package.source, GamePackageSource::Gdk { .. })
            || (request.loader_mode == LoaderMode::PreLoader) != request.levilamina_version.is_some()
        {
            return Err("Invalid game loader selection".into());
        }
        request.data_location = GameDataLocation::System;
    }
    if request.levilamina_mod.is_some() && request.levilamina_version.is_none() {
        return Err("LeviLamina mod installation requires a loader version".to_string());
    }
    let operation_id = Arc::<str>::from(format!(
        "game-install-{}",
        NEXT_GAME_INSTALL_ID.fetch_add(1, Ordering::Relaxed)
    ));
    task_manager::create_task(
        TaskOptions::new(
            t!("TaskTitle.install_minecraft").to_string(),
            TaskStage::PREPARING_GAME_INSTALL,
        )
        .id(operation_id.to_string())
        .detail(request.version_label.clone())
        .total(INSTALL_PROGRESS_TOTAL)
        .pausable(true)
        .kind(TaskType::Workflow),
    )?;
    let scope = TaskScope::new(&operation_id)?;
    task_manager::set_task_message(&operation_id, Some("正在准备安装".to_string()));
    task_manager::register_cooperative_cancel(operation_id.to_string());

    let active_child_task = Arc::new(Mutex::new(None::<String>));
    let cancel_child = Arc::clone(&active_child_task);
    task_manager::register_cancel_hook(operation_id.to_string(), move || {
        let child = cancel_child.lock().ok().and_then(|guard| guard.clone());
        if let Some(child) = child {
            task_manager::cancel_task(&child);
        }
    });

    let worker_operation_id = Arc::clone(&operation_id);
    let worker_child_task = Arc::clone(&active_child_task);
    let workflow = match scope.spawn_io(async move {
        let mut reserved_folder = None;
        let outcome = async {
            let preferred = request.install_folder.clone();
            let parent = request.install_parent.take();
            request.install_folder = crate::tasks::runtime::blocking::run_io(move || {
                crate::core::version::locations::reserve(&preferred, parent.as_deref())
            })
            .await?
            .map_err(|error| error.to_string())?;
            reserved_folder = Some(crate::core::version::locations::directory(
                &request.install_folder,
            ));
            run(&request, &worker_operation_id, &worker_child_task).await
        }
        .await;
        match outcome {
            Ok((local_path, imported_version)) => {
                // A successful return means every child transaction crossed its commit point.
                // A late cancellation must not rewrite a fully committed install as incomplete.
                task_manager::finish_task(
                    &worker_operation_id,
                    TaskFinishStatus::Completed,
                    Some(local_path),
                );
                info!(
                    operation_id = %worker_operation_id,
                    "game install completed; invalidating local version catalog"
                );
                crate::core::version::catalog_events::notify_local_versions_changed(
                    reserved_folder,
                );
                if let Some((launch_ready, version)) = launch_ready.zip(imported_version) {
                    let _ = launch_ready.send(version);
                }
            }
            Err(message) => {
                if let Some(folder) = reserved_folder {
                    let removed = match tokio::fs::remove_dir(folder).await {
                        Ok(()) => true,
                        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                    };
                    if removed {
                        let name = request.install_folder.clone();
                        let _ = crate::tasks::runtime::blocking::run_io(move || {
                            crate::core::version::locations::relocate(&name, None)
                        })
                        .await;
                    }
                }
                warn!(
                    operation_id = %worker_operation_id,
                    %message,
                    "game install workflow failed"
                );
                if task_manager::is_cancelled(&worker_operation_id) {
                    task_manager::finish_task(
                        &worker_operation_id,
                        TaskFinishStatus::Cancelled,
                        Some(message),
                    );
                } else {
                    task_manager::finish_task(
                        &worker_operation_id,
                        TaskFinishStatus::Error,
                        Some(message),
                    );
                }
            }
        }
    }) {
        Ok(workflow) => workflow,
        Err(error) => {
            task_manager::finish_task(&operation_id, TaskFinishStatus::Error, Some(error.clone()));
            return Err(error);
        }
    };
    let monitor_operation_id = Arc::clone(&operation_id);
    crate::tasks::runtime::spawn_io(async move {
        if let Err(error) = workflow.await
            && !error.is_cancelled()
        {
            let message = format!("安装工作流异常结束: {error}");
            if !task_manager::is_cancelled(&monitor_operation_id) {
                task_manager::finish_task(
                    &monitor_operation_id,
                    TaskFinishStatus::Error,
                    Some(message),
                );
            }
        }
    })?;

    Ok(operation_id)
}

async fn run(
    request: &GameInstallRequest,
    operation_id: &str,
    active_child_task: &Arc<Mutex<Option<String>>>,
) -> Result<(String, Option<LaunchVersionEntry>), String> {
    info!(
        operation_id,
        package_key = request.package_key,
        file_name = request.package.file_name,
        "game install workflow started"
    );

    let import_weight = if request.content_import.is_some() {
        1_000
    } else {
        0
    };
    let mod_weight = if request.levilamina_mod.is_some() { 1_000 } else { 0 };
    let download_weight = (if request.levilamina_version.is_some() {
        6_500
    } else {
        7_500
    }) - import_weight - mod_weight;
    let extract_weight = 2_500;

    // Start the LeviLamina task before the game download so its package
    // downloads overlap with the game package transfer. Installation into the
    // game directory is held behind `game_ready` until extraction completes.
    let (game_ready_tx, game_ready_rx) = tokio::sync::watch::channel(false);
    let levilamina_handle = match &request.levilamina_version {
        Some(loader_version) => {
            let game_directory =
                crate::core::version::locations::directory(&request.install_folder);
            Some(
                levilamina::start_install_under_parent_when_game_ready(
                    LeviLaminaInstallRequest::Loader {
                        game_directory,
                        game_version: request.version_label.clone(),
                        loader_version: loader_version.clone(),
                    },
                    operation_id,
                    game_ready_rx,
                )?,
            )
        }
        None => None,
    };

    // Only newly downloaded data in this owned directory becomes temporary;
    // existing cached packages and user-supplied files are never cleaned here.
    let package_staging = if request.keep_downloaded_package {
        None
    } else {
        let staging = crate::tasks::runtime::blocking::run_io(|| {
            let parent = crate::utils::file_ops::cache_subdir("game-install-staging");
            std::fs::create_dir_all(&parent)?;
            tempfile::Builder::new().prefix("package-").tempdir_in(parent)
        }).await?.map_err(|error| format!("建立安装临时目录失败: {error}"))?;
        Some(Arc::new(staging))
    };
    let package_path = download_package(
        request, operation_id, active_child_task, download_weight, package_staging.clone(),
    ).await?;
    check_cancelled(operation_id)?;
    wait_workflow_active(operation_id).await?;
    let extract_task_id = start_extract(request, &package_path).await?;
    // Archive task inherits the game workflow scope before publishing its first event.
    set_active_child_task(active_child_task, Some(extract_task_id.clone()));
    set_game_install_stage(
        operation_id,
        TaskStage::INSTALLING_GAME,
        "正在解压并安装游戏".to_string(),
    );

    let extract_snapshot = wait_for_child_progress(
        &extract_task_id,
        operation_id,
        download_weight,
        extract_weight,
        TaskStage::INSTALLING_GAME,
    )
    .await?;
    set_active_child_task(active_child_task, None);
    require_completed(&extract_snapshot, "安装")?;
    check_cancelled(operation_id)?;
    wait_workflow_active(operation_id).await?;
    // The catalog is not proof of the extracted executable's ISA. Check the
    // real file before any architecture-specific loader can modify it.
    #[cfg(windows)]
    if request.levilamina_version.is_some() || request.levilamina_mod.is_some()
        || (matches!(request.package.source, GamePackageSource::Gdk { .. })
            && request.loader_mode != crate::core::version::settings::LoaderMode::Vanilla)
    {
        use crate::core::minecraft::package_architecture::{find_game_executable, inspect_executable, PackageArchitecture};
        let directory = crate::core::version::locations::directory(&request.install_folder);
        let executable = find_game_executable(&directory);
        let actual = executable.as_deref().map(inspect_executable).unwrap_or(PackageArchitecture::Unknown);
        let needs_levilamina = request.levilamina_version.is_some()
            || request.levilamina_mod.is_some()
            || request.loader_mode == crate::core::version::settings::LoaderMode::PreLoader;
        let matches = if needs_levilamina {
            actual == PackageArchitecture::X64
        } else {
            matches!(actual, PackageArchitecture::X64 | PackageArchitecture::Arm64)
        };
        if !matches {
            return Err(t!("LaunchPrereq.architecture.loaderMismatch").to_string());
        }
    }
    // The game directory and its loader architecture are ready.
    let _ = game_ready_tx.send(true);
    if let Some(handle) = levilamina_handle {
        set_game_install_stage(
            operation_id,
            TaskStage::INSTALLING_LEVILAMINA,
            "正在安装 LeviLamina".to_string(),
        );
        set_active_child_task(active_child_task, Some(handle.task_id.to_string()));
        let loader_snapshot = wait_for_child_progress(
            handle.task_id.as_ref(),
            operation_id,
            download_weight + extract_weight,
            INSTALL_PROGRESS_TOTAL - download_weight - extract_weight - import_weight - mod_weight,
            TaskStage::INSTALLING_LEVILAMINA,
        )
        .await?;
        set_active_child_task(active_child_task, None);
        require_completed(&loader_snapshot, "LeviLamina 安装")?;
    }
    #[cfg(windows)]
    if matches!(request.package.source, GamePackageSource::Gdk { .. }) {
        use crate::core::version::settings::{read_version_config, save_version_config};
        check_cancelled(operation_id)?;
        let directory = crate::core::version::locations::directory(&request.install_folder);
        let mut config = read_version_config(request.install_folder.clone()).await?;
        if config.loader_mode != request.loader_mode {
            config.loader_mode = request.loader_mode;
            save_version_config(request.install_folder.clone(), config).await?;
        }
        if let Some(exe) = crate::core::minecraft::package_architecture::find_game_executable(&directory) {
            super::launcher::task::prepare_loader(&exe, request.loader_mode, Some(operation_id)).await?;
        }
    }
    #[cfg(target_os = "linux")]
    if matches!(request.package.source, GamePackageSource::Gdk { .. })
        && request.loader_mode == crate::core::version::settings::LoaderMode::BLoader
    {
        check_cancelled(operation_id)?;
        let directory = crate::core::version::locations::directory(&request.install_folder);
        let executable = crate::tasks::runtime::blocking::run_io(move || {
            super::launcher::bloader_checks::game_executable(&directory)
        })
        .await?
        .ok_or_else(|| t!("BLoaderRuntime.notReady").to_string())?;
        super::launcher::bloader::check_game(&executable, Some(operation_id), false).await?;
        check_cancelled(operation_id)?;
    }
    if let Some(mod_install) = &request.levilamina_mod {
        install_levilamina_mod(request, mod_install, operation_id, active_child_task, import_weight, mod_weight).await?;
    }
    if let Some(icon) = request.icon_png.clone() {
        check_cancelled(operation_id)?;
        let directory = crate::core::version::locations::directory(&request.install_folder);
        crate::tasks::runtime::blocking::run_io(move || {
            crate::core::version::icons::write_custom_icon(&directory, Some(&icon))
        })
        .await?
        .map_err(|error| format!("icon.png: {error}"))?;
    }
    let imported_version = if let Some(content) = &request.content_import {
        check_cancelled(operation_id)?;
        wait_workflow_active(operation_id).await?;
        let version = content.installed_version(&request.install_folder).await?;
        set_game_install_stage(
            operation_id,
            TaskStage::INSTALLING_ASSETS,
            t!("Import.content_task_title_plain").to_string(),
        );
        let import_task_id = content.start(&version).await?;
        set_active_child_task(active_child_task, Some(import_task_id.clone()));
        let imported = wait_for_child_progress(
            &import_task_id,
            operation_id,
            INSTALL_PROGRESS_TOTAL - import_weight,
            import_weight,
            TaskStage::INSTALLING_ASSETS,
        )
        .await?;
        set_active_child_task(active_child_task, None);
        require_completed(&imported, "导入")?;
        Some(version)
    } else {
        None
    };
    info!(
        operation_id,
        extract_task_id, "game install workflow completed"
    );
    Ok((package_path, imported_version))
}

async fn install_levilamina_mod(
    request: &GameInstallRequest,
    mod_install: &LeviLaminaModInstall,
    operation_id: &str,
    active_child_task: &Arc<Mutex<Option<String>>>,
    import_weight: u64,
    mod_weight: u64,
) -> Result<(), String> {
    check_cancelled(operation_id)?;
    wait_workflow_active(operation_id).await?;
    let handle = levilamina::start_install_under_parent(
        LeviLaminaInstallRequest::Mod {
            game_directory: crate::core::version::locations::directory(&request.install_folder),
            game_version: request.version_label.clone(),
            package_id: mod_install.package_id.clone(),
            version: mod_install.version.clone(),
        },
        operation_id,
    )?;
    set_active_child_task(active_child_task, Some(handle.task_id.to_string()));
    set_game_install_stage(
        operation_id,
        TaskStage::INSTALLING_MOD,
        t!("TaskStage.installing_mod").to_string(),
    );
    let snapshot = wait_for_child_progress(
        &handle.task_id,
        operation_id,
        INSTALL_PROGRESS_TOTAL - import_weight - mod_weight,
        mod_weight,
        TaskStage::INSTALLING_MOD,
    ).await?;
    set_active_child_task(active_child_task, None);
    require_completed(&snapshot, "Mod 安装")
}

async fn download_package(
    request: &GameInstallRequest,
    operation_id: &str,
    active_child_task: &Arc<Mutex<Option<String>>>,
    download_weight: u64,
    package_staging: Option<Arc<tempfile::TempDir>>,
) -> Result<String, String> {
    check_cancelled(operation_id)?;
    wait_workflow_active(operation_id).await?;
    let task_id = match game_package::acquire_with_staging(
        &request.package, request.cache_policy, package_staging,
    ).await? {
        Acquisition::Cached(path) => {
            set_game_install_progress(operation_id, download_weight, TaskStage::DOWNLOADING_GAME);
            return Ok(path.to_string_lossy().into_owned());
        }
        Acquisition::Downloading(task_id) => task_id,
    };
    set_game_install_stage(
        operation_id,
        TaskStage::DOWNLOADING_GAME,
        "正在下载游戏包".to_string(),
    );

    if !task_manager::set_task_labels(
        &task_id,
        request.package.file_name.as_str(),
        Some(request.version_label.clone()),
    ) {
        warn!(
            task_id,
            "download task disappeared before labels were applied"
        );
    }
    // Download task is created inside the game workflow scope.
    set_active_child_task(active_child_task, Some(task_id.clone()));

    let snapshot = wait_for_child_progress(
        &task_id,
        operation_id,
        0,
        download_weight,
        TaskStage::DOWNLOADING_GAME,
    )
    .await?;
    set_active_child_task(active_child_task, None);
    require_completed(&snapshot, "下载")?;
    snapshot
        .message
        .as_ref()
        .map(ToString::to_string)
        .ok_or_else(|| "下载完成但任务没有返回文件路径".to_string())
}

async fn start_extract(request: &GameInstallRequest, package_path: &str) -> Result<String, String> {
    let directory = crate::core::version::locations::directory(&request.install_folder);
    match &request.package.source {
        GamePackageSource::Gdk { .. } => {
            crate::core::minecraft::gdk::unpack::start_unpack_gdk_task(
                package_path,
                directory,
                request.data_location.clone(),
            )
        }
        GamePackageSource::Appx { .. } => {
            crate::archive::api::extract_zip_appx(
                format!("{}.appx", request.install_folder),
                package_path.to_string(),
                directory,
                crate::archive::api::AppxExtractOptions {
                    conflict_policy: crate::archive::zip::ZipConflictPolicy::Replace,
                    remove_signature: true,
                },
            )
            .await
        }
    }
}

fn set_active_child_task(active_child_task: &Arc<Mutex<Option<String>>>, task_id: Option<String>) {
    if let Ok(mut current) = active_child_task.lock() {
        *current = task_id;
    }
}

fn require_completed(snapshot: &TaskSnapshot, operation: &str) -> Result<(), String> {
    if snapshot.status.as_ref() == "completed" {
        return Ok(());
    }
    // A cancelled child means the user stopped the workflow, not that it broke:
    // report a cancellation message so the finish path records `cancelled`.
    if snapshot.status.as_ref() == "cancelled" {
        return Err("安装已取消".to_string());
    }
    Err(format!(
        "{operation}{}: {}",
        snapshot.status,
        snapshot.message.as_deref().unwrap_or("没有错误详情")
    ))
}

fn set_game_install_stage(operation_id: &str, stage: TaskStage, message: String) {
    // Cumulative workflow progress must survive every phase transition.
    task_manager::update_progress(
        operation_id,
        ProgressUpdate::advance(0)
            .total(INSTALL_PROGRESS_TOTAL)
            .stage(stage.clone()),
    );
    task_manager::set_task_message(operation_id, Some(message));
}

fn set_game_install_progress(operation_id: &str, target: u64, stage: TaskStage) {
    if let Some(current) = task_manager::snapshot_arc(operation_id) {
        let delta = target
            .min(INSTALL_PROGRESS_TOTAL)
            .saturating_sub(current.done);
        task_manager::update_progress(
            operation_id,
            ProgressUpdate::advance(delta)
                .total(INSTALL_PROGRESS_TOTAL)
                .stage(stage.clone()),
        );
    }
}

fn check_cancelled(operation_id: &str) -> Result<(), String> {
    if task_manager::is_cancelled(operation_id) {
        Err("安装已取消".to_string())
    } else {
        Ok(())
    }
}

/// Waits until the workflow is no longer paused. Used at stage boundaries so a
/// pause taken between two phases holds before the next phase starts.
async fn wait_workflow_active(operation_id: &str) -> Result<(), String> {
    if let Some(control) = task_manager::task_control(operation_id) {
        if !task_manager::wait_until_active(&control).await {
            return Err("安装已取消".to_string());
        }
    }
    Ok(())
}

/// A phase with no known byte total advances only after its child reports success.
async fn wait_for_child_progress(
    child_id: &str,
    operation_id: &str,
    offset: u64,
    weight: u64,
    stage: TaskStage,
) -> Result<Arc<TaskSnapshot>, String> {
    let mut events = task_manager::subscribe_task_events();
    loop {
        // Pause gate: the workflow itself has no worker loop, so park here while
        // the parent is paused. The child (download) is paused by propagation,
        // and its state-change events wake this loop so the gate is reached.
        if let Some(control) = task_manager::task_control(operation_id) {
            // A child created while the workflow was already paused missed the
            // downward propagation; pause it here before parking.
            if task_manager::is_paused(operation_id) {
                task_manager::pause_task(child_id);
            }
            if !task_manager::wait_until_active(&control).await {
                return Err("已取消".to_string());
            }
        }
        let snapshot = task_manager::snapshot_arc(child_id)
            .ok_or_else(|| format!("子任务已不存在: {child_id}"))?;
        let ratio = if snapshot.status.as_ref() == "completed" {
            1.0
        } else {
            snapshot.percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0
        };
        set_game_install_progress(
            operation_id,
            offset + (ratio * weight as f64) as u64,
            stage.clone(),
        );
        if snapshot.is_terminal() {
            // A child cancelled on its own (e.g. cancelled from another entry
            // point) must cancel the workflow too: otherwise the parent would
            // report a failed install for what was a user cancellation.
            if snapshot.status.as_ref() == "cancelled" && !task_manager::is_cancelled(operation_id)
            {
                task_manager::cancel_task(operation_id);
            }
            return Ok(snapshot);
        }
        check_cancelled(operation_id)?;
        match events.recv().await {
            Ok(task_manager::TaskEvent::Removed(id)) if id.as_ref() == child_id => {
                return Err(format!("子任务已移除: {child_id}"));
            }
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                return Err("任务事件通道意外关闭".to_string());
            }
        }
    }
}
