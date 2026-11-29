use crate::tasks::TaskStage;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;
use tracing::{info, warn};

use crate::tasks::task_manager::{
    self, ProgressUpdate, TaskFinishStatus, TaskOptions, TaskScope, TaskSnapshot, TaskType,
};

use super::archive::{ZipPlan, install_uncompressed_asset, install_zip_asset, plan_mcmod, plan_zip};
use super::installation_state::{
    prepare_package_install, read_installed_packages, uninstall_loader, update_lock,
    validated_preloader_version, write_preloader_manifest,
};
use super::lip::{AssetKind, PackageId, render_template};
use super::planner::{
    PackageDisposition, PendingPackage, ResolvedPackage, github_repository, installation_order,
    resolve_packages,
};

pub(super) const LEVILAMINA_PACKAGE: &str = "github.com/LiteLDev/LeviLamina";
pub(super) const PRELOADER_PACKAGE: &str = "github.com/LiteLDev/PreLoader";
pub(super) const RUNTIME_DATA_PACKAGE: &str = "github.com/LiteLDev/bedrock-runtime-data";
pub(super) const CRASH_LOGGER_PACKAGE: &str = "github.com/LiteLDev/CrashLogger";
pub(super) const LOCATION_PACKAGE: &str = "github.com/LiteLDev/levilamina-loc";
pub(super) const MAX_RESOLVED_PACKAGES: usize = 64;

static NEXT_INSTALL_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub enum LeviLaminaInstallRequest {
    Loader {
        game_directory: PathBuf,
        game_version: String,
        loader_version: String,
    },
    Mod {
        game_directory: PathBuf,
        game_version: String,
        package_id: String,
        version: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeviLaminaInstallStage {
    Resolving,
    Downloading {
        package: Arc<str>,
        task_id: Arc<str>,
    },
    Installing {
        package: Arc<str>,
    },
    Completed {
        message: Arc<str>,
    },
    Failed {
        message: Arc<str>,
    },
}

#[derive(Clone, Debug)]
pub struct LeviLaminaInstallSnapshot {
    pub operation_id: Arc<str>,
    pub stage: LeviLaminaInstallStage,
}

pub struct LeviLaminaInstallHandle {
    /// Visible task that owns the background installation lifecycle.
    pub task_id: Arc<str>,
    /// Stage updates for callers that need to refresh domain state after completion.
    pub updates: watch::Receiver<LeviLaminaInstallSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeviLaminaInstallation {
    pub loader_version: Option<String>,
    pub preloader_version: Option<String>,
    pub has_runtime_data: bool,
}

pub fn start_install(request: LeviLaminaInstallRequest) -> Result<LeviLaminaInstallHandle, String> {
    start_install_with_parent(request, None, None)
}

/// Starts the download phase immediately but holds installation until
/// `game_ready` flips to `true`. Used by the game install workflow so the game
/// package and the LeviLamina components download concurrently, while the
/// components still install only after the game directory exists.
pub fn start_install_under_parent_when_game_ready(
    request: LeviLaminaInstallRequest,
    parent_id: &str,
    game_ready: watch::Receiver<bool>,
) -> Result<LeviLaminaInstallHandle, String> {
    start_install_with_parent(request, Some(parent_id), Some(game_ready))
}

fn start_install_with_parent(
    request: LeviLaminaInstallRequest,
    parent_id: Option<&str>,
    game_ready: Option<watch::Receiver<bool>>,
) -> Result<LeviLaminaInstallHandle, String> {
    let (title, detail) = match &request {
        LeviLaminaInstallRequest::Loader { loader_version, .. } => (
            t!("TaskTitle.install_levilamina").to_string(),
            Some(loader_version.clone()),
        ),
        LeviLaminaInstallRequest::Mod {
            package_id,
            version,
            ..
        } => (
            t!("TaskTitle.install_levilamina_mod").to_string(),
            Some(format!("{package_id} · {version}")),
        ),
    };
    start_operation(title, detail, parent_id, move |updates| async move {
        run_install(request, Some(&updates), game_ready)
            .await
            .map(|_| LeviLaminaInstallStage::Completed {
                message: Arc::from("LeviLamina 组件安装完成"),
            })
    })
}

pub fn start_uninstall(game_directory: PathBuf) -> Result<LeviLaminaInstallHandle, String> {
    start_operation(
        t!("TaskTitle.delete_levilamina").to_string(),
        None,
        None,
        move |_updates| async move {
            uninstall_loader(&game_directory).await?;
            Ok(LeviLaminaInstallStage::Completed {
                message: Arc::from("LeviLamina 已删除"),
            })
        },
    )
}

pub async fn loader(
    game_directory: PathBuf,
    game_version: String,
    loader_version: String,
) -> Result<LeviLaminaInstallation, String> {
    run_install(
        LeviLaminaInstallRequest::Loader {
            game_directory: game_directory.clone(),
            game_version,
            loader_version,
        },
        None,
        None,
    )
    .await?;
    inspect_installation(game_directory).await
}

pub async fn inspect_installation(
    game_directory: PathBuf,
) -> Result<LeviLaminaInstallation, String> {
    super::installation_state::inspect_installation(game_directory).await
}

fn start_operation<F, Fut>(
    title: String,
    detail: Option<String>,
    parent_id: Option<&str>,
    operation: F,
) -> Result<LeviLaminaInstallHandle, String>
where
    F: FnOnce(watch::Sender<LeviLaminaInstallSnapshot>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<LeviLaminaInstallStage, String>> + Send + 'static,
{
    let operation_id = Arc::<str>::from(format!(
        "levilamina-install-{}",
        NEXT_INSTALL_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = TaskOptions::new(title, TaskStage::RESOLVING_LEVILAMINA)
        .id(operation_id.to_string())
        // A determinate placeholder total keeps the card's bar at 0% instead of
        // the indeterminate pill (which reads as "almost full") until the
        // package plan provides the real total.
        .total(1)
        .pausable(true)
        .kind(TaskType::Workflow);
    options.detail = detail;
    if let Some(parent_id) = parent_id {
        options = options.parent(parent_id);
    }
    task_manager::create_task(options)?;
    let scope = TaskScope::new(&operation_id)?;
    let (updates, receiver) = watch::channel(LeviLaminaInstallSnapshot {
        operation_id: Arc::clone(&operation_id),
        stage: LeviLaminaInstallStage::Resolving,
    });
    let monitor_updates = updates.clone();
    let workflow = match scope.spawn_io(async move {
        let stage = operation(updates.clone()).await.unwrap_or_else(|message| {
            LeviLaminaInstallStage::Failed {
                message: Arc::from(message),
            }
        });
        publish_stage(&updates, stage);
    }) {
        Ok(workflow) => workflow,
        Err(error) => {
            task_manager::finish_task(&operation_id, TaskFinishStatus::Error, Some(error.clone()));
            return Err(error);
        }
    };
    task_manager::register_abort_handle(operation_id.to_string(), workflow.abort_handle());
    crate::tasks::runtime::spawn_io(async move {
        if let Err(error) = workflow.await
            && !error.is_cancelled()
        {
            publish_stage(
                &monitor_updates,
                LeviLaminaInstallStage::Failed {
                    message: Arc::from(format!("LeviLamina 工作流异常结束: {error}")),
                },
            );
        }
    })?;
    Ok(LeviLaminaInstallHandle {
        task_id: operation_id,
        updates: receiver,
    })
}

async fn run_install(
    request: LeviLaminaInstallRequest,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
    game_ready: Option<watch::Receiver<bool>>,
) -> Result<(), String> {
    let installing_levilamina = matches!(request, LeviLaminaInstallRequest::Loader { .. });
    let (game_directory, game_version, root) = root_package(&request)?;
    info!(
        directory = %game_directory.display(),
        version = %game_version,
        "开始解析 LeviLamina Lip 安装依赖"
    );
    let installed_packages = read_installed_packages(&game_directory).await?;
    let plan = resolve_packages(root, &game_version, &installed_packages).await?;
    let required_preloader = if installing_levilamina {
        Some(
            plan.iter()
                .find(|package| package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE))
                .ok_or_else(|| {
                    "LeviLamina 安装计划缺少 PreLoader 依赖，已阻止不完整安装".to_string()
                })?
                .manifest
                .version
                .clone(),
        )
    } else {
        None
    };
    let ordered = installation_order(&plan)?;
    // Two progress units per package (download + install), plus the resolve
    // step. A determinate total from the start keeps the card's bar honest:
    // the indeterminate pill reads as "almost full" while nothing is running.
    let progress_total = (ordered.len() as u64).saturating_mul(2).max(1);
    if let Some(updates) = updates {
        task_manager::set_total(&updates.borrow().operation_id, Some(progress_total));
    }

    // Phase 1: download every package asset. This runs while the game package
    // is still downloading/extracting, so the two transfers overlap instead of
    // serializing behind each other.
    let mut downloaded: Vec<(ResolvedPackage, Vec<DownloadedAsset>)> = Vec::new();
    for package in ordered {
        wait_operation_active(updates).await?;
        if package.disposition == PackageDisposition::Reuse {
            if let Some(updates) = updates {
                // Both the download and install units are already satisfied.
                task_manager::update_progress(
                    &updates.borrow().operation_id,
                    ProgressUpdate::advance(2),
                );
            }
            info!(
                package = %package.id.display(),
                version = %package.manifest.version,
                "Lip 依赖文件已验证，复用已安装版本"
            );
            continue;
        }
        info!(
            package = %package.id.display(),
            version = %package.manifest.version,
            "开始下载 Lip 依赖"
        );
        if let Some(updates) = updates {
            publish_stage(
                updates,
                LeviLaminaInstallStage::Downloading {
                    package: Arc::from(package.id.display()),
                    task_id: Arc::from(""),
                },
            );
        }
        let assets = download_package_assets(package, updates).await?;
        if let Some(updates) = updates {
            task_manager::update_progress(
                &updates.borrow().operation_id,
                ProgressUpdate::advance(1),
            );
        }
        downloaded.push((package.clone(), assets));
    }

    // Phase 2 gate: the game directory must exist before anything is written
    // into it. When this install belongs to a game install workflow, that
    // workflow signals readiness after extraction completes.
    if let Some(mut game_ready) = game_ready {
        while !*game_ready.borrow() {
            game_ready
                .changed()
                .await
                .map_err(|_| "游戏安装已结束，LeviLamina 安装取消".to_string())?;
        }
    }
    wait_operation_active(updates).await?;
    validate_game_directory(&game_directory).await?;

    // Phase 3: install the downloaded assets.
    for (package, assets) in downloaded {
        wait_operation_active(updates).await?;
        info!(
            package = %package.id.display(),
            version = %package.manifest.version,
            "开始安装 Lip 依赖"
        );
        if let Some(updates) = updates {
            publish_stage(
                updates,
                LeviLaminaInstallStage::Installing {
                    package: Arc::from(package.id.display()),
                },
            );
        }
        install_downloaded_package(&game_directory, &package, assets).await?;
        if let Some(updates) = updates {
            task_manager::update_progress(
                &updates.borrow().operation_id,
                ProgressUpdate::advance(1),
            );
        }
        info!(
            package = %package.id.display(),
            version = %package.manifest.version,
            "Lip 依赖安装成功"
        );
    }
    if let Some(expected) = required_preloader {
        let installed = validated_preloader_version(&game_directory)?.ok_or_else(|| {
            format!(
                "LeviLamina 安装后未找到 PreLoader.dll 或有效 preloader-bootstrap Manifest: {}",
                game_directory.join("mods/PreLoader").display()
            )
        })?;
        if installed != expected {
            return Err(format!(
                "PreLoader 安装版本校验失败: expected={expected} actual={installed}"
            ));
        }
        info!(
            version = %installed,
            path = %game_directory.join("mods/PreLoader/PreLoader.dll").display(),
            "LeviLamina 依赖 PreLoader 已安装并校验通过"
        );
    }
    Ok(())
}

fn root_package(
    request: &LeviLaminaInstallRequest,
) -> Result<(PathBuf, String, PendingPackage), String> {
    match request {
        LeviLaminaInstallRequest::Loader {
            game_directory,
            game_version,
            loader_version,
        } => Ok((
            game_directory.clone(),
            game_version.clone(),
            PendingPackage {
                id: PackageId::parse(&format!("{LEVILAMINA_PACKAGE}#client"))?,
                requirement: loader_version.clone(),
                explicit_version: Some(loader_version.clone()),
                explicit: true,
            },
        )),
        LeviLaminaInstallRequest::Mod {
            game_directory,
            game_version,
            package_id,
            version,
        } => {
            let client_package = if package_id.contains('#') {
                package_id.clone()
            } else {
                format!("{package_id}#client")
            };
            Ok((
                game_directory.clone(),
                game_version.clone(),
                PendingPackage {
                    id: PackageId::parse(&client_package)?,
                    requirement: version.clone(),
                    explicit_version: Some(version.clone()),
                    explicit: true,
                },
            ))
        }
    }
}

async fn validate_game_directory(game_directory: &Path) -> Result<(), String> {
    let directory = game_directory.to_path_buf();
    crate::tasks::runtime::blocking::run_io(move || {
        if !directory.is_dir() {
            return Err(format!("游戏目录不存在: {}", directory.display()));
        }
        if !directory.join("Minecraft.Windows.exe").is_file() {
            return Err(format!(
                "目标不是有效客户端游戏目录: {}",
                directory.display()
            ));
        }
        Ok(())
    })
    .await?
}

/// One package asset already downloaded to the temp cache. Installation into
/// the game directory happens later, once the game directory exists.
struct DownloadedAsset {
    archive_path: PathBuf,
    strip_root: bool,
    kind: AssetKind,
    placements: Vec<crate::core::levilamina::lip::AssetPlacement>,
}

/// Phase 1 of an install: download every asset of a package without touching
/// the game directory. Safe to run while the game package is still downloading.
async fn download_package_assets(
    package: &ResolvedPackage,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
) -> Result<Vec<DownloadedAsset>, String> {
    let mut assets = Vec::new();
    for (asset_index, asset) in package.variant.assets.iter().enumerate() {
        let archive_path = match asset.kind {
            AssetKind::Self_ => {
                let repository = github_repository(&package.id.path)?;
                let url = format!(
                    "https://github.com/{repository}/archive/refs/tags/v{}.zip",
                    package.manifest.version
                );
                download_asset(&url, package, asset_index, updates).await?
            }
            AssetKind::Zip | AssetKind::Uncompressed | AssetKind::Mcmod => {
                download_asset_urls(&asset.urls, package, asset_index, updates).await?
            }
            AssetKind::Tar | AssetKind::Tgz => {
                return Err(format!(
                    "暂不支持 Lip {} 资产: {}",
                    match asset.kind {
                        AssetKind::Tar => "tar",
                        _ => "tgz",
                    },
                    package.id.display()
                ));
            }
        };
        assets.push(DownloadedAsset {
            archive_path,
            strip_root: matches!(asset.kind, AssetKind::Self_),
            kind: asset.kind,
            placements: asset.placements.clone(),
        });
    }
    Ok(assets)
}

/// Phase 2: install the downloaded assets into the game directory. Requires the
/// game directory to exist (i.e. the game package has been extracted).
async fn install_downloaded_package(
    game_directory: &Path,
    package: &ResolvedPackage,
    assets: Vec<DownloadedAsset>,
) -> Result<(), String> {
    // Validate all archive placements before deleting any files from this package.
    // Keep the compact entry-index plan, not decompressed file buffers.
    let mut prepared = Vec::with_capacity(assets.len());
    for asset in assets {
        let game_directory = game_directory.to_path_buf();
        let format4 = package.manifest.format_version == 4;
        let (asset, plan) = crate::tasks::runtime::blocking::run_archive(move || {
            let plan: Option<ZipPlan> = match asset.kind {
                AssetKind::Uncompressed => None,
                AssetKind::Mcmod => Some(plan_mcmod(&asset.archive_path)?),
                _ => Some(plan_zip(&asset.archive_path, &asset.placements, asset.strip_root, format4)?),
            };
            if let Some(plan) = &plan {
                plan.validate_destinations(&game_directory)?;
            }
            Ok::<_, String>((asset, plan))
        }).await??;
        prepared.push((asset, plan));
    }
    // Do not delete a working PreLoader before downloading its replacement:
    // a network failure previously left LeviLamina without a bootstrap DLL.
    // update_lock() replaces the old lock entry after successful installation.
    if !package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
        prepare_package_install(game_directory, &package.id, &package.variant.preserve_files).await?;
    }
    if !package.variant.scripts.pre_install.is_empty()
        || !package.variant.scripts.install.is_empty()
        || !package.variant.scripts.post_install.is_empty()
    {
        warn!(
            package = %package.id.display(),
            "忽略 Lip 生命周期脚本；BMCBL 不执行第三方清单命令"
        );
    }
    let mut files = Vec::new();
    for (asset, plan) in prepared {
        let game_directory = game_directory.to_path_buf();
        let placements = asset.placements;
        let preserve = package.variant.preserve_files.clone();
        match asset.kind {
            AssetKind::Uncompressed => {
                let source = asset.archive_path;
                let installed = crate::tasks::runtime::blocking::run_archive(move || {
                    install_uncompressed_asset(&source, &game_directory, &placements)
                })
                .await??;
                files.extend(installed);
            }
            _ => {
                let archive_path = asset.archive_path;
                let plan = plan.ok_or_else(|| "Lip ZIP 安装计划缺失".to_string())?;
                files.extend(
                    crate::tasks::runtime::blocking::run_archive(move || {
                        install_zip_asset(&archive_path, &game_directory, plan, &preserve)
                    })
                    .await??,
                );
            }
        }
    }

    if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
        files.push(write_preloader_manifest(game_directory, &package.manifest.version).await?);
    }
    update_lock(game_directory, package, files).await
}

async fn download_asset_urls(
    urls: &[String],
    package: &ResolvedPackage,
    asset_index: usize,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
) -> Result<PathBuf, String> {
    let mut errors = Vec::new();
    for url in urls {
        let rendered = render_template(url, &package.manifest);
        match download_asset(&rendered, package, asset_index, updates).await {
            Ok(path) => return Ok(path),
            Err(error) => errors.push(error),
        }
    }
    Err(format!(
        "下载 Lip 资产失败 {}: {}",
        package.id.display(),
        errors.join("; ")
    ))
}

async fn download_asset(
    url: &str,
    package: &ResolvedPackage,
    asset_index: usize,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
) -> Result<PathBuf, String> {
    let file_name = format!(
        "lip-{}-{}-{asset_index}.zip",
        package
            .id
            .path
            .replace(|character: char| !character.is_ascii_alphanumeric(), "-"),
        package.manifest.version
    );
    let task_id = crate::downloads::api::download_resource(
        url.to_string(),
        file_name,
        None,
        Some(false),
        None,
    )
    .await?;
    task_manager::set_task_labels(
        &task_id,
        package.manifest.info.name.as_str(),
        Some(package.manifest.version.clone()),
    );
    // The download factory inherits the active LeviLamina scope at creation.
    if let Some(updates) = updates {
        publish_stage(
            updates,
            LeviLaminaInstallStage::Downloading {
                package: Arc::from(package.id.display()),
                task_id: Arc::from(task_id.as_str()),
            },
        );
    }
    let snapshot = task_manager::wait_for_task(&task_id).await?;
    require_download_path(&snapshot).map(PathBuf::from)
}

fn require_download_path(snapshot: &TaskSnapshot) -> Result<String, String> {
    if snapshot.status.as_ref() != "completed" {
        return Err(format!(
            "Lip 资产下载{}: {}",
            snapshot.status,
            snapshot.message.as_deref().unwrap_or("没有错误详情")
        ));
    }
    snapshot
        .message
        .as_ref()
        .map(ToString::to_string)
        .ok_or_else(|| "Lip 资产下载完成但没有返回文件路径".to_string())
}

/// Waits until the operation is no longer paused. Used at package boundaries so
/// a pause holds before the next package starts installing.
async fn wait_operation_active(
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
) -> Result<(), String> {
    let Some(updates) = updates else {
        return Ok(());
    };
    let task_id = updates.borrow().operation_id.clone();
    if let Some(control) = task_manager::task_control(&task_id) {
        if !task_manager::wait_until_active(&control).await {
            return Err("已取消".to_string());
        }
    }
    Ok(())
}

fn publish_stage(
    updates: &watch::Sender<LeviLaminaInstallSnapshot>,
    stage: LeviLaminaInstallStage,
) {
    let task_id = updates.borrow().operation_id.clone();
    match &stage {
        LeviLaminaInstallStage::Resolving => {
            task_manager::update_progress(
                &task_id,
                ProgressUpdate::advance(0).stage(TaskStage::RESOLVING_LEVILAMINA),
            );
            task_manager::set_task_message(&task_id, Some("正在解析依赖".to_string()));
        }
        LeviLaminaInstallStage::Downloading { package, .. } => {
            task_manager::update_progress(
                &task_id,
                ProgressUpdate::advance(0).stage(TaskStage::DOWNLOADING_LEVILAMINA),
            );
            task_manager::set_task_message(&task_id, Some(format!("正在下载 {package}")));
        }
        LeviLaminaInstallStage::Installing { package } => {
            task_manager::update_progress(
                &task_id,
                ProgressUpdate::advance(0).stage(TaskStage::INSTALLING_LEVILAMINA),
            );
            task_manager::set_task_message(&task_id, Some(format!("正在安装 {package}")));
        }
        LeviLaminaInstallStage::Completed { message } => {
            task_manager::finish_task(
                &task_id,
                TaskFinishStatus::Completed,
                Some(message.to_string()),
            );
        }
        LeviLaminaInstallStage::Failed { message } => {
            task_manager::finish_task(&task_id, TaskFinishStatus::Error, Some(message.to_string()));
        }
    }
    updates.send_modify(|snapshot| snapshot.stage = stage);
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
