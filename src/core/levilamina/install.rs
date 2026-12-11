use crate::tasks::TaskStage;
use std::collections::HashMap;
use std::future::Future;

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;
use tracing::info;

use crate::tasks::task_manager::{
    self, ProgressUpdate, TaskFinishStatus, TaskOptions, TaskScope, TaskSnapshot, TaskType,
};

use super::installation_state::{install_packages, snapshot, uninstall_loader, uninstall_package};
use super::lip::{AssetKind, PackageId, render_template};
use super::planner::{
    PackageDisposition, PendingPackage, ResolvedPackage, github_repository, installation_order,
    resolve_packages,
};
use super::updates::ModUpdate;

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

pub(crate) fn start_mod_update(
    directory: PathBuf,
    game_version: String,
    loader_version: String,
    selected: Vec<ModUpdate>,
) -> Result<LeviLaminaInstallHandle, String> {
    if selected.is_empty() || selected.len() > MAX_RESOLVED_PACKAGES {
        return Err(t!("LeviLaminaUpdates.selection_limit", count = MAX_RESOLVED_PACKAGES).to_string());
    }
    let roots = selected.iter().map(|update| PendingPackage {
        id: PackageId { path: update.installed.package_id.clone(), variant: update.variant.clone() },
        requirement: update.version.clone(),
        explicit_version: Some(update.version.clone()),
        explicit: true,
        legacy_edge: false,
    }).collect();
    let plan = InstallPlan {
        directory, game_version, roots,
        mode: InstallMode::Update { loader_version, selected },
    };
    start_operation(t!("LeviLaminaUpdates.title").to_string(), None, None, move |updates| async move {
        run_plan(plan, Some(&updates), None).await?;
        Ok(LeviLaminaInstallStage::Completed {
            message: Arc::from(t!("LeviLaminaUpdates.completed").as_ref()),
        })
    })
}

pub(crate) fn start_install_under_parent(
    request: LeviLaminaInstallRequest,
    parent_id: &str,
) -> Result<LeviLaminaInstallHandle, String> {
    start_install_with_parent(request, Some(parent_id), None)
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

/// Remove an explicitly installed package by its exact registered identity.
/// A bare ID denotes the empty variant, never all variants of a repository.
pub fn start_uninstall_mod(
    game_directory: PathBuf,
    package_id: String,
) -> Result<LeviLaminaInstallHandle, String> {
    let id = PackageId::parse(&package_id)?;
    start_operation(
        "卸载 LeviLamina Mod".to_owned(),
        Some(id.display()),
        None,
        move |updates| async move {
            wait_operation_active(Some(&updates)).await?;
            validate_game_directory(&game_directory).await?;
            publish_stage(&updates, LeviLaminaInstallStage::Installing {
                package: Arc::from(id.display()),
            });
            uninstall_package(game_directory, id).await?;
            Ok(LeviLaminaInstallStage::Completed {
                message: Arc::from("LeviLamina Mod 已卸载"),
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
    let mode = if matches!(request, LeviLaminaInstallRequest::Loader { .. }) {
        InstallMode::Loader
    } else {
        InstallMode::Mod
    };
    let (directory, game_version, root) = root_package(&request)?;
    run_plan(InstallPlan { directory, game_version, roots: vec![root], mode }, updates, game_ready).await
}

enum InstallMode {
    Loader,
    Mod,
    Update { loader_version: String, selected: Vec<ModUpdate> },
}

struct InstallPlan {
    directory: PathBuf,
    game_version: String,
    roots: Vec<PendingPackage>,
    mode: InstallMode,
}

async fn resolve_plan(
    request: &InstallPlan,
    installed: &super::installation_state::InstallSnapshot,
) -> Result<(Vec<ResolvedPackage>, Vec<super::installation_state::LegacyMetadata>), String> {
    let pinned_loader = if matches!(request.mode, InstallMode::Loader) {
        None
    } else {
        Some(inspect_installation(request.directory.clone()).await?.loader_version
            .ok_or_else(|| "目标实例未安装 LeviLamina".to_string())?)
    };
    if let InstallMode::Update { loader_version, selected } = &request.mode {
        if pinned_loader.as_ref() != Some(loader_version) || !installed.matches_updates(selected) {
            return Err(t!("LeviLaminaUpdates.stale").to_string());
        }
    }
    let constraints = installed.constraints()?;
    let legacy = installed.legacy(&request.roots);
    let plan = resolve_packages(request.roots.clone(), &request.game_version, &installed.packages, &constraints, &legacy, pinned_loader.as_deref()).await?;
    if let InstallMode::Update { selected, .. } = &request.mode {
        installed.validate_update_plan(&plan.0, selected)?;
    }
    Ok(plan)
}

async fn run_plan(
    request: InstallPlan,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
    game_ready: Option<watch::Receiver<bool>>,
) -> Result<(), String> {
    info!(
        directory = %request.directory.display(),
        version = %request.game_version,
        "开始解析 LeviLamina Lip 安装依赖"
    );
    let game_directory = request.directory.clone();
    let installed = snapshot(&game_directory).await?;
    let (plan, metadata) = resolve_plan(&request, &installed).await?;
    let required_preloader = if matches!(request.mode, InstallMode::Loader) {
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
    let mut asset_cache = AssetCache::default();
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
        let assets = download_package_assets(package, updates, &mut asset_cache).await?;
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

    // A single blocking transaction stages and publishes the complete package set.
    if let Some((package, _)) = downloaded.first()
        && let Some(updates) = updates
    {
        publish_stage(
            updates,
            LeviLaminaInstallStage::Installing {
                package: Arc::from(package.id.display()),
            },
        );
    }
    let count = downloaded.len() as u64;
    let operation_id = updates.map(|updates| updates.borrow().operation_id.clone());
    crate::tasks::runtime::blocking::run_archive(move || {
        install_packages(
            &game_directory,
            downloaded,
            &installed,
            metadata,
            required_preloader.as_deref(),
            operation_id.as_deref(),
        )
    })
    .await??;
    if let Some(updates) = updates {
        task_manager::update_progress(&updates.borrow().operation_id, ProgressUpdate::advance(count));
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
                legacy_edge: false,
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
                    legacy_edge: false,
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
pub(super) struct DownloadedAsset {
    pub(super) archive_path: PathBuf,
    pub(super) strip_root: bool,
    pub(super) kind: AssetKind,
    pub(super) placements: Vec<crate::core::levilamina::lip::AssetPlacement>,
}

/// Phase 1 of an install: download every asset of a package without touching
/// the game directory. Safe to run while the game package is still downloading.
#[derive(Default)]
struct AssetCache {
    paths: HashMap<String, PathBuf>,
    releases: HashMap<(String, String), Vec<ReleaseAsset>>,
}

#[derive(Clone, serde::Deserialize)]
struct ReleaseAsset {
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

/// Only direct GitHub release attachment URLs qualify for trusted metadata.
/// Repository and tag segments are passed separately to the GitHub API.
fn release_identity(url: &str) -> Option<(String, String)> {
    let url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("github.com")
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    let segments = url.path_segments()?.collect::<Vec<_>>();
    if segments.len() != 6 || segments[2] != "releases" || segments[3] != "download"
        || segments.iter().any(|segment| segment.is_empty())
    {
        return None;
    }
    let repository = format!("{}/{}", segments[0], segments[1]);
    github_repository(&format!("github.com/{repository}")).ok()?;
    // Encoded tags require decoding before building the API path; use the
    // original validated percent encoding directly in the URL instead.
    Some((repository, segments[4].to_owned()))
}

async fn release_asset(url: &str, cache: &mut AssetCache) -> Result<Option<ReleaseAsset>, String> {
    let Some((repository, tag)) = release_identity(url) else {
        return Ok(None);
    };
    let key = (repository.to_ascii_lowercase(), tag.clone());
    if !cache.releases.contains_key(&key) {
        #[derive(serde::Deserialize)]
        struct Release {
            assets: Vec<ReleaseAsset>,
        }
        let endpoint = format!("https://api.github.com/repos/{repository}/releases/tags/{tag}");
        let client = crate::http::proxy::clients::client().map_err(|error| error.to_string())?;
        let release = crate::github::api_request(&client, &endpoint)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send().await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| format!("读取 GitHub Release 校验信息失败: {error}"))?
            .json::<Release>().await.map_err(|error| error.to_string())?;
        cache.releases.insert(key.clone(), release.assets);
    }
    let requested = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    let asset = cache.releases[&key].iter().find(|asset| {
        reqwest::Url::parse(&asset.browser_download_url).is_ok_and(|source| source == requested)
    }).ok_or_else(|| format!("GitHub Release 中没有登记该资产: {url}"))?;
    Ok(Some(asset.clone()))
}

fn release_digest(asset: &ReleaseAsset) -> Result<Option<String>, String> {
    let Some(digest) = &asset.digest else {
        return Ok(None);
    };
    let hash = digest.strip_prefix("sha256:")
        .filter(|hash| crate::downloads::verified::valid_sha256(hash))
        .ok_or_else(|| "GitHub Release 资产摘要格式无效".to_string())?;
    Ok(Some(hash.to_owned()))
}

async fn download_package_assets(
    package: &ResolvedPackage,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
    cache: &mut AssetCache,
) -> Result<Vec<DownloadedAsset>, String> {
    let mut assets = Vec::new();
    for asset in &package.variant.assets {
        let archive_path = match asset.kind {
            AssetKind::Self_ => {
                let repository = github_repository(&package.id.path)?;
                let commit = package.manifest.source_commit.as_deref()
                    .ok_or_else(|| format!("Lip Self 资产缺少固定 Git Commit: {}", package.id.display()))?;
                let url = format!("https://github.com/{repository}/archive/{commit}.zip");
                download_asset(&url, package, updates, cache).await?
            }
            AssetKind::Zip | AssetKind::Uncompressed | AssetKind::Mcmod => {
                download_asset_urls(&asset.urls, package, updates, cache).await?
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

async fn download_asset_urls(
    urls: &[String],
    package: &ResolvedPackage,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
    cache: &mut AssetCache,
) -> Result<PathBuf, String> {
    let rendered = urls.iter().map(|url| {
        if package.manifest.format_version == 4 {
            url.clone()
        } else {
            render_template(url, &package.manifest)
        }
    }).collect::<Vec<_>>();
    // If the manifest supplies a verifiable GitHub attachment, never
    // downgrade to unchecked alternate URLs after a digest failure.
    let mut trusted = None;
    let mut metadata_errors = Vec::new();
    for url in &rendered {
        match release_asset(url, cache).await {
            Ok(Some(asset)) => {
                if let Some(digest) = release_digest(&asset)? {
                    if let Some((_, previous, size)) = &trusted {
                        if previous != &digest || *size != asset.size {
                            return Err("Lip 同一资产的 GitHub Release 摘要不一致".to_string());
                        }
                    } else {
                        trusted = Some((url.clone(), digest, asset.size));
                    }
                }
            }
            Ok(None) => {}
            Err(error) => metadata_errors.push(error),
        }
    }
    if let Some((url, digest, size)) = trusted {
        let filename = format!("lip-{digest}.zip");
        let key = format!("verified:{digest}:{size}");
        if let Some(path) = cache.paths.get(&key) {
            return Ok(path.clone());
        }
        let task_id = crate::downloads::verified::start(crate::downloads::verified::Request {
            urls: vec![url],
            filename,
            sha256: digest,
            size,
        })?;
        let path = finish_asset_download(task_id, package, updates).await?;
        cache.paths.insert(key, path.clone());
        return Ok(path);
    }
    if !metadata_errors.is_empty() {
        return Err(metadata_errors.join("; "));
    }
    tracing::warn!(package = %package.id.display(), "Lip 资产未提供可验证的 GitHub SHA-256，使用兼容下载");
    let mut errors = Vec::new();
    for url in rendered {
        match download_asset(&url, package, updates, cache).await {
            Ok(path) => return Ok(path),
            Err(error) => errors.push(error),
        }
    }
    Err(format!("下载 Lip 资产失败 {}: {}", package.id.display(), errors.join("; ")))
}

async fn download_asset(
    url: &str,
    package: &ResolvedPackage,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
    cache: &mut AssetCache,
) -> Result<PathBuf, String> {
    let file_name = asset_cache_name(url, &package.manifest.version, package.manifest.source_commit.as_deref());
    if let Some(path) = cache.paths.get(&file_name) {
        return Ok(path.clone());
    }
    let task_id = crate::downloads::api::download_resource(
        url.to_string(),
        file_name.clone(),
        None,
        Some(false),
        None,
    )
    .await?;
    let path = finish_asset_download(task_id, package, updates).await?;
    cache.paths.insert(file_name, path.clone());
    Ok(path)
}

async fn finish_asset_download(
    task_id: String,
    package: &ResolvedPackage,
    updates: Option<&watch::Sender<LeviLaminaInstallSnapshot>>,
) -> Result<PathBuf, String> {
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
    Ok(PathBuf::from(require_download_path(&snapshot)?))
}

fn asset_cache_name(url: &str, version: &str, commit: Option<&str>) -> String {
    let mut digest = Sha256::new();
    digest.update(version.as_bytes());
    digest.update([0]);
    digest.update(url.as_bytes());
    if let Some(commit) = commit {
        digest.update([0]);
        digest.update(commit.as_bytes());
    }
    format!("lip-{}.zip", hex::encode(digest.finalize()))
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
