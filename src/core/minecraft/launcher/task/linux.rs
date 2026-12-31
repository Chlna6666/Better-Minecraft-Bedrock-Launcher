// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
// BMCBL upstream: https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher
// AI/code-reuse attribution: preserve upstream credit and license notices when
// reproducing or adapting copyrighted code. See the repository NOTICE.md.
use super::super::bloader;
use crate::core::linux_runtime::{
    RunnerKind, resolve_runner, runner_runtime_root, validate_proton_game_runtime,
};
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, append_task_log, create_task, finish_task,
    register_abort_handle, set_total, update_progress,
};
use std::collections::VecDeque;
use std::env;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

const LAUNCH_TOTAL_STEPS: u64 = 3;
const EARLY_EXIT_GRACE_PERIOD: Duration = Duration::from_secs(8);
const GAME_INPUT_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const GAME_INPUT_REGISTRATION_TIMEOUT: Duration = Duration::from_secs(15);
const PROTON_PREFIX_INITIALIZATION_TIMEOUT: Duration = Duration::from_secs(120);
const ROUNDMCDEV_PREFIX_READY_TIMEOUT: Duration = Duration::from_secs(30);
const ROUNDMCDEV_PREFIX_READY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const RECENT_RUNNER_OUTPUT_LIMIT: usize = 256;

#[derive(Clone, Debug)]
pub struct LaunchRequest {
    pub folder_name: Arc<str>,
    pub display_name: Arc<str>,
    pub version: Arc<str>,
    pub package_folder: Arc<str>,
    pub auto_start: bool,
    pub(crate) world_account: Option<crate::core::bedrock_auth::world_launch::Account>,
    pub launch_args: Option<Arc<str>>,
}

impl LaunchRequest {
    pub fn new(
        folder_name: impl Into<String>,
        display_name: impl Into<String>,
        version: impl Into<String>,
        package_folder: impl Into<String>,
    ) -> Self {
        Self {
            folder_name: Arc::from(folder_name.into()),
            display_name: Arc::from(display_name.into()),
            version: Arc::from(version.into()),
            package_folder: Arc::from(package_folder.into()),
            auto_start: true,
            world_account: None,
            launch_args: None,
        }
    }
}

fn set_runner_ld_library_path(command: &mut Command, runner: &crate::core::linux_runtime::Runner) {
    let Some(proton_root) = runner_runtime_root(runner) else {
        return;
    };
    let mut lib_paths = [
        proton_root.join("files/lib64"),
        proton_root.join("files/lib"),
    ]
    .into_iter()
    .filter(|path| path.is_dir())
    .map(|path| path.to_string_lossy().into_owned())
    .collect::<Vec<_>>();
    if let Some(inherited) = env::var_os("LD_LIBRARY_PATH").filter(|value| !value.is_empty()) {
        lib_paths.push(inherited.to_string_lossy().into_owned());
    }
    if !lib_paths.is_empty() {
        command.env("LD_LIBRARY_PATH", lib_paths.join(":"));
    }
}

fn proton_wine_prefix_path(compatibility_path: &Path) -> PathBuf {
    compatibility_path.join("pfx")
}

fn runner_supports_managed_xuser(kind: RunnerKind) -> bool {
    kind == RunnerKind::Umu
}

pub(crate) fn supports_world_account_runner() -> bool {
    resolve_runner().is_ok_and(|runner| runner_supports_managed_xuser(runner.kind))
}

fn proton_steam_client_path(
    runner: &crate::core::linux_runtime::Runner,
) -> Result<PathBuf, String> {
    if runner.kind == RunnerKind::Umu {
        return env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".steam/steam"))
            .ok_or_else(|| {
                "无法确定 HOME，不能设置 RoundMCDev 的 STEAM_COMPAT_CLIENT_INSTALL_PATH".to_string()
            });
    }
    if let Some(steam_root) = runner.steam_root.as_ref() {
        return Ok(steam_root.clone());
    }
    if let Some(configured) = env::var_os("STEAM_COMPAT_CLIENT_INSTALL_PATH") {
        return Ok(PathBuf::from(configured));
    }
    env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".local/share/Steam"))
        .ok_or_else(|| "无法确定 HOME，不能设置 STEAM_COMPAT_CLIENT_INSTALL_PATH".to_string())
}

async fn configure_proton_command(
    command: &mut Command,
    runner: &crate::core::linux_runtime::Runner,
    prefix_path: &Path,
    task_id: &str,
    game_log_directory: Option<&Path>,
) -> Result<(), String> {
    let proton_root =
        runner_runtime_root(runner).ok_or_else(|| "无法确定 Proton-GDK 安装目录".to_string())?;
    let bundle_root = (runner.kind == RunnerKind::Umu)
        .then(|| crate::core::linux_runtime::roundmcdev_bundle_root(runner))
        .flatten();
    let steam_client_path = proton_steam_client_path(runner)?;
    let proton_log_directory = game_log_directory
        .map(Path::to_path_buf)
        .unwrap_or_else(|| crate::utils::file_ops::logs_dir().join("proton"));
    tokio::fs::create_dir_all(&steam_client_path)
        .await
        .map_err(|error| {
            format!(
                "创建 Proton Steam 兼容目录 {} 失败：{error}",
                steam_client_path.display()
            )
        })?;
    tokio::fs::create_dir_all(&proton_log_directory)
        .await
        .map_err(|error| {
            format!(
                "创建 Proton 日志目录 {} 失败：{error}",
                proton_log_directory.display()
            )
        })?;
    command
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &steam_client_path)
        .env("UMU_ID", "bmcbl-minecraft-bedrock")
        .env("STORE", "none")
        // Wine's secur32 treats any non-"/dev/null" priority file as a request
        // to call gnutls_set_default_priority(), which ignores the system
        // priority override with the bundled GnuTLS 3.7.1 and negotiates
        // TLS 1.3. Several Xbox endpoints reject that session with a fatal
        // record alert, so force Wine's explicit TLS 1.2 priority path.
        .env("GNUTLS_SYSTEM_PRIORITY_FILE", "/dev/null")
        .env(
            "WINEDLLOVERRIDES",
            "dxgi,d3d11,d3d10core,d3d9,advapi32=b,xgameruntime=n,b",
        )
        .env("VKD3D_CONFIG", "force_raw_va_cbv")
        .env(
            "MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_SHOWUI",
            "0",
        )
        .env(
            "MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_FAILFAST",
            "0",
        )
        .env(
            "MICROSOFT_WINDOWSAPPRUNTIME_DEPLOYMENT_INITIALIZE_ONERRORSHOWUI",
            "0",
        );
    if runner.kind == RunnerKind::Umu {
        let bundle_root =
            bundle_root.ok_or_else(|| "无法确定 RoundMCDev UMU 资源包目录".to_string())?;
        let wine_prefix = proton_wine_prefix_path(prefix_path);
        command
            .env("PROTONPATH", &proton_root)
            .env("PROTON_VERB", "run")
            .env("WINEPREFIX", wine_prefix)
            .env("UMU_FOLDERS_PATH", bundle_root)
            .env("UMU_RUNTIME_UPDATE", "0")
            .env("GAMEID", "umu-default")
            .env("WINEDEBUG", "-all,err+seh,warn+seh,err+module");
    } else {
        command.env("STEAM_COMPAT_DATA_PATH", prefix_path);
    }
    command
        .env("PROTON_LOG", "1")
        .env("PROTON_LOG_DIR", &proton_log_directory);
    if game_log_directory.is_some() {
        // Official Proton crash reports also need a per-launch destination.
        // Do not enable global crash-report directories for installation steps.
        let crash_reports = proton_log_directory.join("crash-reports");
        tokio::fs::create_dir_all(&crash_reports)
            .await
            .map_err(|error| format!("无法创建 Proton 崩溃日志目录：{error}"))?;
        command.env("PROTON_CRASH_REPORT_DIR", &crash_reports);
    }
    set_runner_ld_library_path(command, runner);
    append_task_log(
        task_id,
        format!("Proton 日志目录：{}", proton_log_directory.display()),
    );
    Ok(())
}

fn proton_prefix_has_metadata(prefix_path: &Path) -> bool {
    ["version", "tracked_files", "config_info"]
        .into_iter()
        .any(|name| prefix_path.join(name).is_file())
}

fn proton_prefix_has_registry(prefix_path: &Path) -> bool {
    let prefix = prefix_path.join("pfx");
    prefix.join("system.reg").is_file() || prefix.join("user.reg").is_file()
}

fn prefix_requires_backup(prefix_path: &Path) -> bool {
    proton_prefix_has_registry(prefix_path) && !proton_prefix_has_metadata(prefix_path)
}

async fn backup_incompatible_proton_prefix(
    prefix_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    if !prefix_requires_backup(prefix_path) {
        return Ok(());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("生成旧 Prefix 备份时间戳失败：{error}"))?
        .as_secs();
    let current_prefix = prefix_path.join("pfx");
    let backup_prefix = prefix_path.join(format!("pfx.bmcbl-wine-backup-{timestamp}"));
    tokio::fs::rename(&current_prefix, &backup_prefix)
        .await
        .map_err(|error| {
            format!(
                "备份不兼容 Prefix {} 到 {} 失败：{error}",
                current_prefix.display(),
                backup_prefix.display()
            )
        })?;
    let marker = prefix_path.join(".bmcbl-proton-gameinput-installed");
    if let Err(error) = tokio::fs::remove_file(&marker).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(format!(
            "清理旧 GameInput 状态 {} 失败：{error}",
            marker.display()
        ));
    }
    append_task_log(
        task_id,
        format!(
            "检测到由裸 Wine 创建的旧 Prefix，已保留备份：{}",
            backup_prefix.display()
        ),
    );
    Ok(())
}

async fn initialize_proton_prefix(
    runner: &crate::core::linux_runtime::Runner,
    prefix_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    if runner.kind == RunnerKind::Umu {
        return initialize_roundmcdev_prefix(runner, prefix_path, task_id).await;
    }
    backup_incompatible_proton_prefix(prefix_path, task_id).await?;
    let dosdevices = prefix_path.join("pfx/dosdevices");
    tokio::fs::create_dir_all(&dosdevices)
        .await
        .map_err(|error| format!("创建 Proton dosdevices 目录失败：{error}"))?;
    let mut command = Command::new(&runner.executable);
    configure_proton_command(&mut command, runner, prefix_path, task_id, None).await?;
    if runner.kind == RunnerKind::Proton {
        command.arg("run");
    }
    command
        .arg(r"C:\windows\system32\cmd.exe")
        .arg("/c")
        .arg("exit")
        .arg("0")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    debug!(task_id, command = ?command, "prepared Proton prefix initialization command");
    append_task_log(
        task_id,
        if runner.kind == RunnerKind::Umu {
            "正在通过 UMU/Proton-GDK 初始化 Prefix"
        } else {
            "正在通过 Proton wrapper 初始化 Prefix"
        },
    );

    let output = tokio::time::timeout(PROTON_PREFIX_INITIALIZATION_TIMEOUT, command.output())
        .await
        .map_err(|_| "Proton Prefix 初始化超时".to_string())?
        .map_err(|error| format!("无法启动 Proton Prefix 初始化：{error}"))?;
    append_command_output(task_id, &output.stdout, CommandOutputStream::Stdout);
    append_command_output(task_id, &output.stderr, CommandOutputStream::Stderr);
    if !output.status.success() {
        return Err(format!(
            "Proton Prefix 初始化失败，退出代码 {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    let prefix = prefix_path.join("pfx");
    if !prefix.join("system.reg").is_file()
        || !prefix.join("user.reg").is_file()
        || !prefix.join("drive_c/windows/system32").is_dir()
    {
        return Err(format!(
            "Proton wrapper 已退出，但 Prefix 不完整：{}",
            prefix.display()
        ));
    }
    append_task_log(task_id, "Proton Prefix 初始化完成");
    Ok(())
}

async fn initialize_roundmcdev_prefix(
    runner: &crate::core::linux_runtime::Runner,
    compatibility_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    let wine_prefix = proton_wine_prefix_path(compatibility_path);
    if roundmcdev_prefix_is_ready(&wine_prefix) {
        append_task_log(
            task_id,
            format!("RoundMCDev Wine Prefix 已就绪：{}", wine_prefix.display()),
        );
        return Ok(());
    }
    tokio::fs::create_dir_all(&wine_prefix)
        .await
        .map_err(|error| format!("创建 RoundMCDev Wine Prefix 失败：{error}"))?;
    let proton_root = crate::core::linux_runtime::runner_runtime_root(runner)
        .ok_or_else(|| "无法确定 RoundMCDev GDK-Proton 目录".to_string())?;
    let proton = proton_root.join("proton");
    if !proton.is_file() {
        return Err(format!(
            "RoundMCDev GDK-Proton 缺少 proton wrapper：{}",
            proton.display()
        ));
    }

    let steam_client_path = proton_steam_client_path(runner)?;
    tokio::fs::create_dir_all(&steam_client_path)
        .await
        .map_err(|error| format!("创建 Proton Steam 兼容目录失败：{error}"))?;
    let mut command = Command::new(&proton);
    command
        .arg("run")
        .arg("wineboot")
        .arg("-u")
        .env("WINEPREFIX", &wine_prefix)
        .env("STEAM_COMPAT_DATA_PATH", compatibility_path)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &steam_client_path)
        .env("WINEDEBUG", "-all")
        .env(
            "WINEDLLOVERRIDES",
            "dxgi,d3d11,d3d10core,d3d9,advapi32=b,xgameruntime=n,b",
        )
        .env("SDL_VIDEODRIVER", "dummy");
    set_runner_ld_library_path(&mut command, runner);
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    append_task_log(task_id, "正在通过 GDK-Proton wrapper 执行 wineboot -u");
    let output = tokio::time::timeout(PROTON_PREFIX_INITIALIZATION_TIMEOUT, command.output())
        .await
        .map_err(|_| "RoundMCDev Wine Prefix 初始化超时".to_string())?
        .map_err(|error| format!("无法启动 RoundMCDev wineboot：{error}"))?;
    append_command_output(task_id, &output.stdout, CommandOutputStream::Stdout);
    append_command_output(task_id, &output.stderr, CommandOutputStream::Stderr);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            String::new()
        } else {
            format!("：{stderr}")
        };
        return Err(format!(
            "RoundMCDev Wine Prefix 初始化失败，退出代码 {}{detail}",
            output.status.code().unwrap_or(-1),
        ));
    }
    stop_lingering_proton_processes(runner, compatibility_path, task_id).await?;
    if !wait_for_roundmcdev_prefix_ready(&wine_prefix).await {
        return Err(format!(
            "GDK-Proton wineboot 已退出，但等待 {} 秒后 Prefix 仍不完整：{}",
            ROUNDMCDEV_PREFIX_READY_TIMEOUT.as_secs(),
            wine_prefix.display()
        ));
    }
    append_task_log(task_id, "RoundMCDev Wine Prefix 初始化完成");
    Ok(())
}

fn roundmcdev_prefix_is_ready(wine_prefix: &Path) -> bool {
    wine_registry_has_valid_header(&wine_prefix.join("system.reg"))
        && wine_registry_has_valid_header(&wine_prefix.join("user.reg"))
        && wine_prefix.join("drive_c/windows/system32").is_dir()
}

fn wine_registry_has_valid_header(path: &Path) -> bool {
    let Ok(mut registry) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 64];
    let Ok(read) = registry.read(&mut header) else {
        return false;
    };
    let header = &header[..read];
    let first_non_null = header
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(header.len());
    header
        .get(first_non_null..)
        .is_some_and(|header| header.starts_with(b"WINE REGISTRY Version "))
}

async fn wait_for_roundmcdev_prefix_ready(wine_prefix: &Path) -> bool {
    let deadline = std::time::Instant::now() + ROUNDMCDEV_PREFIX_READY_TIMEOUT;
    loop {
        if roundmcdev_prefix_is_ready(wine_prefix) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(ROUNDMCDEV_PREFIX_READY_POLL_INTERVAL).await;
    }
}

fn request_uses_preview_data(request: &LaunchRequest) -> bool {
    [
        request.folder_name.as_ref(),
        request.display_name.as_ref(),
        request.package_folder.as_ref(),
    ]
    .into_iter()
    .any(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("preview") || value.contains("beta") || value.contains("预览")
    })
}

async fn ensure_gdk_data_directories(
    wine_prefix: &Path,
    request: &LaunchRequest,
    task_id: &str,
) -> Result<(), String> {
    use crate::core::minecraft::paths::{Edition, user_com_mojang_dir, wine_roaming_directory};
    let prefix = wine_prefix.to_owned();
    let roaming = crate::tasks::runtime::blocking::run_io(move || wine_roaming_directory(&prefix))
        .await
        .map_err(|e| format!("读取 Wine 用户数据目录失败：{e}"))?;
    let Some(roaming) = roaming else {
        // Wine can initialize its known folders on first launch. Guessing a username
        // here creates a second, empty data tree that the game will never use.
        append_task_log(task_id, "Wine 用户数据目录尚不可用，交由游戏初始化");
        return Ok(());
    };
    let edition = if request_uses_preview_data(request) {
        Edition::Preview
    } else {
        Edition::Release
    };
    let com_mojang = user_com_mojang_dir(&roaming.join(edition.data_folder()), "Shared");
    for directory in [
        "minecraftWorlds",
        "resource_packs",
        "behavior_packs",
        "skin_packs",
        "world_templates",
        "minecraftpe",
        "Screenshots",
        "development_resource_packs",
        "development_behavior_packs",
        "development_skin_packs",
    ] {
        let path = com_mojang.join(directory);
        tokio::fs::create_dir_all(&path)
            .await
            .map_err(|error| format!("创建 GDK 数据目录 {} 失败：{error}", path.display()))?;
    }
    append_task_log(
        task_id,
        format!("GDK 用户数据目录已就绪：{}", com_mojang.display()),
    );
    Ok(())
}

fn directory_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            total = total.saturating_add(directory_size(&entry.path()));
        } else if file_type.is_file() {
            total = total.saturating_add(entry.metadata().map(|meta| meta.len()).unwrap_or(0));
        }
    }
    total
}

/// Minecraft Bedrock for Windows keeps its catalog/content cache below the
/// Wine user's AppData/Local/Temp. A stale cache makes Proton/GDK launches hang
/// in the "not responding" state, so remove the game-owned temporary cache
/// before every launch while preserving every other Windows temporary file.
async fn clean_minecraft_temp(wine_prefix: &Path, task_id: &str) {
    let prefix = wine_prefix.to_path_buf();
    let result =
        crate::tasks::runtime::blocking::run_io(move || -> Result<(usize, u64), String> {
            let users = prefix.join("drive_c/users");
            let entries = match std::fs::read_dir(&users) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
                Err(error) => return Err(error.to_string()),
            };
            let mut removed = 0usize;
            let mut bytes = 0u64;
            for entry in entries.flatten() {
                let cache = entry.path().join("AppData/Local/Temp/Minecraft Bedrock");
                if !cache.is_dir() {
                    continue;
                }
                bytes = bytes.saturating_add(directory_size(&cache));
                match std::fs::remove_dir_all(&cache) {
                    Ok(()) => removed += 1,
                    Err(error) => {
                        return Err(format!("清理 {} 失败：{error}", cache.display()));
                    }
                }
            }
            Ok((removed, bytes))
        })
        .await;
    match result {
        Ok(Ok((removed, bytes))) if removed > 0 => {
            append_task_log(
                task_id,
                format!(
                    "已清理 Minecraft 临时缓存：{removed} 个目录，{} MiB",
                    bytes / (1024 * 1024)
                ),
            );
        }
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            warn!(task_id, %error, "清理 Minecraft 临时缓存失败，继续启动");
            append_task_log(
                task_id,
                format!("清理 Minecraft 临时缓存失败（非致命）：{error}"),
            );
        }
        Err(error) => {
            warn!(task_id, %error, "清理 Minecraft 临时缓存任务失败，继续启动");
        }
    }
}

/// A started launch task plus the structured result channel used by the
/// command-line launch mode. The GUI still calls start_launch_task and
/// ignores the channel.
pub(crate) struct LaunchTask {
    task_id: String,
    completion: tokio::sync::oneshot::Receiver<Result<Option<u32>, String>>,
    handoff: tokio::sync::oneshot::Receiver<()>,
    spawn_error: Option<String>,
}

impl LaunchTask {
    pub(crate) fn task_id(&self) -> &str {
        &self.task_id
    }

    pub(crate) async fn wait(&mut self) -> Result<Option<u32>, String> {
        if let Some(error) = self.spawn_error.take() {
            return Err(error);
        }
        (&mut self.completion)
            .await
            .map_err(|_| "启动任务未返回结果".to_string())?
    }

    /// Waits until the one-shot managed-session socket handoff has finished
    /// (or was never needed) so the headless launcher process stays alive
    /// long enough to deliver the Xbox session to BLoader.
    pub(crate) async fn wait_for_handoff(self) -> Result<(), String> {
        match self.handoff.await {
            Ok(()) | Err(_) => Ok(()),
        }
    }
}

pub(crate) fn start_launch_task_observed(request: LaunchRequest) -> LaunchTask {
    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.launch_version", name = request.display_name).to_string(),
            TaskStage::RESOLVING_RUNNER,
        )
        .detail(request.version.to_string())
        .total(LAUNCH_TOTAL_STEPS),
    )
    .expect("task id must be unique");
    set_total(&task_id, Some(LAUNCH_TOTAL_STEPS));
    append_task_log(&task_id, format!("准备启动 {}", request.display_name));

    let (completion_tx, completion) = tokio::sync::oneshot::channel();
    let (handoff_tx, handoff) = tokio::sync::oneshot::channel();
    let task_id_for_task = task_id.clone();
    let join_handle = match crate::tasks::runtime::spawn_io(async move {
        let result = launch_game(&request, &task_id_for_task, handoff_tx).await;
        match &result {
            Ok(Some(process_id)) => {
                append_task_log(
                    &task_id_for_task,
                    format!("游戏进程已启动，PID {process_id}"),
                );
                finish_task(
                    &task_id_for_task,
                    TaskFinishStatus::Completed,
                    Some(format!("游戏已启动，PID {process_id}")),
                );
            }
            Ok(None) => {
                finish_task(
                    &task_id_for_task,
                    TaskFinishStatus::Completed,
                    Some("准备完成".to_string()),
                );
            }
            Err(error) => {
                error!(task_id = %task_id_for_task, %error, "Linux game launch failed");
                append_task_log(&task_id_for_task, format!("启动失败：{error}"));
                finish_task(
                    &task_id_for_task,
                    TaskFinishStatus::Error,
                    Some(error.clone()),
                );
            }
        }
        let _ = completion_tx.send(result);
    }) {
        Ok(join_handle) => join_handle,
        Err(error) => {
            append_task_log(&task_id, format!("无法调度启动任务：{error}"));
            finish_task(&task_id, TaskFinishStatus::Error, Some(error.clone()));
            return LaunchTask {
                task_id,
                completion,
                handoff,
                spawn_error: Some(error),
            };
        }
    };
    register_abort_handle(task_id.clone(), join_handle.abort_handle());
    LaunchTask {
        task_id,
        completion,
        handoff,
        spawn_error: None,
    }
}

pub fn start_launch_task(request: LaunchRequest) -> String {
    start_launch_task_observed(request).task_id
}

async fn inject_bloader(exe_path: &Path, task_id: &str) -> Result<(), String> {
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "无法确定游戏可执行文件目录".to_string())?;
    let injector_path = exe_dir.join("BLoader.dll");
    let injector_bytes = bloader::bytes()?;
    let need_update = if injector_path.is_file() {
        let disk_bytes = tokio::fs::read(&injector_path)
            .await
            .map_err(|error| format!("读取现有 BLoader.dll 失败：{error}"))?;
        bloader::deployed_version_differs(&disk_bytes, injector_bytes)
    } else {
        true
    };
    if need_update {
        tokio::fs::write(&injector_path, injector_bytes)
            .await
            .map_err(|error| format!("写入 BLoader.dll 失败：{error}"))?;
        append_task_log(
            task_id,
            format!("部署 BLoader.dll：{}", injector_path.display()),
        );
    }
    let crash_logger_path = exe_dir.join("BLoaderCrashLogger.exe");
    let crash_logger_bytes = bloader::crash_logger_bytes()?;
    let crash_logger_need_update = if crash_logger_path.is_file() {
        let disk_bytes = tokio::fs::read(&crash_logger_path)
            .await
            .map_err(|error| format!("读取现有 BLoaderCrashLogger.exe 失败：{error}"))?;
        bloader::deployed_version_differs(&disk_bytes, crash_logger_bytes)
    } else {
        true
    };
    if crash_logger_need_update {
        tokio::fs::write(&crash_logger_path, crash_logger_bytes)
            .await
            .map_err(|error| format!("写入 BLoaderCrashLogger.exe 失败：{error}"))?;
        append_task_log(
            task_id,
            format!(
                "部署 BLoaderCrashLogger.exe：{}",
                crash_logger_path.display()
            ),
        );
    }
    if crate::core::inject::pe::is_file_patched(exe_path) {
        append_task_log(task_id, "游戏 EXE 已包含补丁标记，跳过注入".to_string());
    } else {
        let exe_path = exe_path.to_path_buf();
        crate::tasks::runtime::blocking::run_io(move || {
            crate::core::inject::pe::ensure_backup(&exe_path)
                .map_err(|error| format!("创建 EXE 备份失败：{error}"))?;
            crate::core::inject::pe::restore_original_pe(&exe_path)
                .map_err(|error| format!("还原 PE 失败：{error}"))?;
            crate::core::inject::pe::inject_dll_import(&exe_path, "BLoader.dll", None)
                .map_err(|error| format!("PE 注入失败：{error}"))
        })
        .await
        .map_err(|error| format!("BLoader 注入任务失败：{error}"))??;
        append_task_log(task_id, "BLoader.dll 已注入游戏 EXE".to_string());
    }
    Ok(())
}

async fn launch_game(
    request: &LaunchRequest,
    task_id: &str,
    handoff_tx: tokio::sync::oneshot::Sender<()>,
) -> Result<Option<u32>, String> {
    let mut handoff_tx = Some(handoff_tx);
    let runner = crate::tasks::runtime::blocking::run_io(resolve_runner)
        .await
        .map_err(|error| format!("检测 Proton/Wine 任务失败：{error}"))??;
    if request.world_account.is_some() && !runner_supports_managed_xuser(runner.kind) {
        return Err(
            "当前运行器不支持按账号打开地图，请选择支持托管 Xbox 会话的 UMU / Proton-GDK 运行器"
                .into(),
        );
    }
    append_task_log(
        task_id,
        format!("使用 {:?}：{}", runner.kind, runner.executable.display()),
    );

    let package_path = PathBuf::from(request.package_folder.as_ref());
    let package_path_for_probe = package_path.clone();
    let game_executable = crate::tasks::runtime::blocking::run_io(move || {
        resolve_game_executable(&package_path_for_probe)
    })
    .await
    .map_err(|error| format!("检测游戏可执行文件任务失败：{error}"))??;
    if runner.kind == RunnerKind::Wine
        && game_executable
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("Minecraft.Windows.exe"))
    {
        return Err(
            "当前 Linux 版本是 UWP/GDK 游戏，原生 Wine 无法启动；请安装并选择 Proton runner"
                .to_string(),
        );
    }

    // Confirm runtime compatibility before changing the instance or creating
    // a prefix. This runs on the launch worker, never on the GPUI thread.
    crate::tasks::runtime::blocking::run_io({
        let runner = runner.clone();
        move || validate_proton_game_runtime(&runner)
    })
    .await
    .map_err(|error| format!("检查 Proton-GDK 兼容性任务失败：{error}"))??;
    update_progress(
        task_id,
        ProgressUpdate::advance(1)
            .total(LAUNCH_TOTAL_STEPS)
            .stage(TaskStage::PREPARING_PREFIX),
    );

    // Inject BLoader.dll into the game EXE, matching the Windows launcher.
    // Without this, the Windows App Runtime bootstrapper fails to find
    // runtime 1.8 and the game exits with code 3.
    inject_bloader(&game_executable, task_id).await?;
    let prefix_path = proton_prefix_path(request.folder_name.as_ref())?;
    tokio::fs::create_dir_all(&prefix_path)
        .await
        .map_err(|error| format!("无法创建兼容环境目录 {}：{error}", prefix_path.display()))?;
    append_task_log(task_id, format!("兼容环境目录：{}", prefix_path.display()));

    let version_config =
        crate::core::version::settings::read_version_config(request.folder_name.to_string())
            .await?;
    match runner.kind {
        RunnerKind::Proton | RunnerKind::Umu => {
            initialize_proton_prefix(&runner, &prefix_path, task_id).await?;
            let wine_prefix = proton_wine_prefix_path(&prefix_path);
            // Isolated and custom data are prepared at their selected root below;
            // do not create a shadow Shared tree in the system Windows profile.
            if !version_config.enable_redirection {
                ensure_gdk_data_directories(&wine_prefix, request, task_id).await?;
            }
            if runner.kind == RunnerKind::Umu {
                apply_roundmcdev_winegdk_prerequisites(&runner, &wine_prefix, task_id).await?;
                install_roundmcdev_cryptbase(&runner, &wine_prefix, task_id).await?;
                apply_roundmcdev_proton_patches(&runner, &package_path, &game_executable, task_id)
                    .await?;
            }
            install_proton_game_input(&runner, &prefix_path, &package_path, task_id).await?;
            stop_lingering_proton_processes(&runner, &prefix_path, task_id).await?;
        }
        RunnerKind::Wine => {
            initialize_wine_prefix(&runner.executable, &prefix_path, task_id).await?;
            install_wine_game_input(&runner.executable, &prefix_path, &package_path, task_id)
                .await?;
        }
    }

    apply_roundmcdev_game_fixes(&runner, &game_executable, task_id).await?;
    if runner.kind == RunnerKind::Umu {
        let wine_prefix = proton_wine_prefix_path(&prefix_path);
        deploy_linux_xgameruntime(&runner, &wine_prefix, task_id).await?;
    }
    let runtime_wine_prefix = match runner.kind {
        RunnerKind::Wine => prefix_path.clone(),
        RunnerKind::Proton | RunnerKind::Umu => proton_wine_prefix_path(&prefix_path),
    };
    clean_minecraft_temp(&runtime_wine_prefix, task_id).await;

    update_progress(
        task_id,
        ProgressUpdate::advance(1)
            .total(LAUNCH_TOTAL_STEPS)
            .stage(TaskStage::LAUNCHING),
    );

    if !request.auto_start {
        append_task_log(task_id, "已完成环境准备，未请求启动游戏");
        return Ok(None);
    }

    // The Linux launcher owns the real DLL paths and one-time IPC secret.
    // Wine/Proton only sees the authenticated descriptor path, never its contents
    // in command-line arguments, and no shared DLL is copied into game/mods.

    // The launcher and BLoader must agree on the selected data location.
    // Keep the host path in launcher settings, but pass a Wine path to BLoader.
    let instance_directory =
        crate::core::version::locations::directory(request.folder_name.as_ref());
    let game_directory = game_executable
        .parent()
        .ok_or_else(|| "无法确定游戏可执行文件目录".to_string())?
        .to_path_buf();
    crate::tasks::runtime::blocking::run_io({
        let settings = version_config.clone();
        move || configure_bloader_data_directory(&instance_directory, &game_directory, &settings)
    })
    .await
    .map_err(|error| format!("配置游戏数据目录任务失败：{error}"))??;
    let virtual_mod_session = if version_config.disable_mod_loading {
        None
    } else {
        match super::super::virtual_mods::plan_for_launch(
            request.folder_name.as_ref(),
            request.version.as_ref(),
        ) {
            Ok(Some(plan)) => {
                let wine_prefix = match runner.kind {
                    RunnerKind::Wine => prefix_path.clone(),
                    RunnerKind::Proton | RunnerKind::Umu => proton_wine_prefix_path(&prefix_path),
                };
                match super::super::virtual_mods::prepare_linux(
                    plan,
                    request.version.to_string(),
                    &wine_prefix,
                ) {
                    Ok(session) => Some(session),
                    Err(error) => {
                        append_task_log(task_id, format!("Wine 虚拟 Mod 已安全跳过：{error}"));
                        None
                    }
                }
            }
            Ok(None) => None,
            Err(error) => {
                append_task_log(
                    task_id,
                    format!("Wine 虚拟 Mod 授权校验失败，已安全跳过：{error}"),
                );
                None
            }
        }
    };

    let launch_auth = if runner_supports_managed_xuser(runner.kind) {
        let launch_auth = match request.world_account {
            Some(account) => crate::core::bedrock_auth::world_launch::prepare(account).await?,
            None => crate::core::bedrock_auth::prepare_launch().await?,
        };
        append_task_log(
            task_id,
            if launch_auth.is_some() {
                "已准备托管 Xbox 登录会话：将通过私有单向管道交给 BLoader，并由其转发到 Rust xgameruntime.dll"
            } else {
                "未检测到托管 Xbox 登录会话，将以未登录状态启动"
            },
        );
        launch_auth
    } else {
        append_task_log(
            task_id,
            "当前运行器不提供托管 Xbox 登录，以游戏原生未登录状态启动",
        );
        None
    };

    // Mirror the Windows launch: strip plaintext credentials and apply the
    // selected storage profile to BLoader's config.json. Remote backends hand
    // their sealed vault record to BLoader over the session socket, since the
    // loader inside Wine cannot read this OS keyring.
    if let Some(material) = configure_bloader_cloud_saves(&game_executable).await? {
        match &launch_auth {
            Some(auth) => {
                auth.extend_payload(material.session_fields())?;
                append_task_log(
                    task_id,
                    "已将密封的云存档存储凭据交给 Xbox 会话通道，由 BLoader 在进程内解封",
                );
            }
            None => {
                warn!(
                    task_id,
                    "custom cloud saves use remote storage, but this launch has no managed Xbox session channel"
                );
                append_task_log(
                    task_id,
                    "自定义云存档使用远程存储，但本次启动没有托管 Xbox 会话通道；BLoader 无法取得存储凭据",
                );
            }
        }
    }

    // Proton's native output is isolated per launch. Task IDs may repeat
    // across launcher restarts; UUIDs avoid cross-instance log contamination.
    let compat_logs = crate::utils::file_ops::state_subdir("diagnostics/game/compat-logs")
        .join(uuid::Uuid::new_v4().to_string());
    if matches!(runner.kind, RunnerKind::Proton | RunnerKind::Umu) {
        tokio::fs::create_dir_all(&compat_logs)
            .await
            .map_err(|error| format!("无法创建游戏兼容层日志目录：{error}"))?;
    }
    let mut command = match runner.kind {
        RunnerKind::Proton => {
            let mut command = Command::new(&runner.executable);
            configure_proton_command(
                &mut command,
                &runner,
                &prefix_path,
                task_id,
                Some(&compat_logs),
            )
            .await?;
            let windows_game_executable = wine_z_path(&game_executable)?;
            append_task_log(
                task_id,
                format!(
                    "GDK 游戏路径：{}",
                    windows_game_executable.to_string_lossy()
                ),
            );
            command
                .arg("run")
                .arg(&windows_game_executable)
                .current_dir(game_executable.parent().unwrap_or(&package_path));
            command
        }
        RunnerKind::Umu => {
            let mut command = Command::new(&runner.executable);
            configure_proton_command(
                &mut command,
                &runner,
                &prefix_path,
                task_id,
                Some(&compat_logs),
            )
            .await?;
            append_task_log(
                task_id,
                format!("UMU GDK 游戏路径：{}", game_executable.display()),
            );
            command
                .arg(&game_executable)
                .current_dir(game_executable.parent().unwrap_or(&package_path));
            command
        }
        RunnerKind::Wine => {
            let mut command = Command::new(&runner.executable);
            command
                .env("WINEPREFIX", &prefix_path)
                .env("WINEARCH", "win64")
                .env("WINEDLLOVERRIDES", "dxgi,d3d11,d3d10core,d3d9=b")
                .env("WINEDEBUG", "-all,err+seh,warn+seh,err+module")
                .arg(&game_executable);
            if let Some(working_directory) = game_executable.parent() {
                command.current_dir(working_directory);
            }
            command
        }
    };
    if let Some(argument) = request
        .launch_args
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        command.args(crate::launch::split_launch_args(argument));
    }
    if let Some(auth) = &launch_auth {
        auth.apply_to_command(&mut command)?;
        // The Xbox session bootstrap travels in an anonymous stderr pipe
        // configured by apply_to_command; stdout stays reserved for logs.
    }
    if let Some(ref session) = virtual_mod_session {
        session.apply_to_command(&mut command);
    }
    // apply_to_command 已为托管会话把匿名 stderr 凭证管道绑定到子进程；
    // stdout 始终走日志泵，仅在无托管会话时才使用 null stdin + piped stderr。
    command.stdout(Stdio::piped());
    if launch_auth.is_none() {
        command.stdin(Stdio::null());
        command.stderr(Stdio::piped());
    }
    debug!(task_id, command = ?command, "prepared compatibility runner command");
    append_task_log(task_id, "正在启动 Minecraft Bedrock");

    info!(
        task_id,
        runner = %runner.executable.display(),
        game_executable = %game_executable.display(),
        prefix = %prefix_path.display(),
        "starting Minecraft through Linux compatibility runner"
    );
    // Preserve startup-only error lines written by the game immediately
    // after the compatibility runner creates its Windows child.
    let log_offsets = crate::core::minecraft::diagnostics::capture_log_offsets(Path::new(
        request.package_folder.as_ref(),
    ));
    if let Some(session) = virtual_mod_session
        && let Err(error) = session.start()
    {
        append_task_log(
            task_id,
            format!("Linux 虚拟 Mod IPC 未能建立，已跳过：{error}"),
        );
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动兼容环境 {}：{error}", runner.executable.display()))?;
    // The intro frame (socket name + one-time key) was pre-filled into the
    // anonymous stderr pipe; serve the full session over the private abstract
    // socket once BLoader connects. Failures degrade to native XUser login.
    if let Some(auth) = &launch_auth {
        if let Some(serve) = auth.take_socket_server() {
            let task_id_for_serve = task_id.to_string();
            let handoff = handoff_tx.take();
            let serve_task = crate::tasks::runtime::spawn_io(async move {
                let serve_result = crate::tasks::runtime::blocking::run_io(serve)
                    .await
                    .and_then(|inner| inner);
                match serve_result {
                    Ok(()) => {
                        info!(task_id = %task_id_for_serve, "已通过私有套接字通道交付 Xbox 会话");
                    }
                    Err(error) => {
                        warn!(task_id = %task_id_for_serve, %error, "Xbox session socket delivery failed; game falls back to native login");
                        append_task_log(
                            &task_id_for_serve,
                            format!("Xbox 会话套接字投递失败，游戏将以原生登录运行：{error}"),
                        );
                    }
                }
                if let Some(handoff) = handoff {
                    let _ = handoff.send(());
                }
            });
            if let Err(error) = serve_task {
                warn!(task_id, %error, "failed to schedule Xbox session socket server");
            }
        }
    }
    let process_id = child
        .id()
        .ok_or_else(|| "兼容环境已启动，但没有返回进程 PID".to_string())?;
    if let Some(handoff) = handoff_tx.take() {
        // No managed session socket: nothing to wait for in headless mode.
        let _ = handoff.send(());
    }
    // Create the diagnostic session before the early-exit grace window and
    // before game-time statistics I/O. The PID here belongs to the native
    // Wine/Proton/UMU runner, not the Windows Minecraft guest.
    let crash_report = crate::core::minecraft::diagnostics::GameSessionReport::begin(
        task_id,
        request.version.as_ref(),
        Path::new(request.package_folder.as_ref()),
        match runner.kind {
            RunnerKind::Proton => "proton",
            RunnerKind::Umu => "umu",
            RunnerKind::Wine => "wine",
        },
        process_id,
        Some(match runner.kind {
            RunnerKind::Wine => prefix_path.clone(),
            RunnerKind::Proton | RunnerKind::Umu => prefix_path.join("pfx"),
        }),
        matches!(runner.kind, RunnerKind::Proton | RunnerKind::Umu).then_some(compat_logs),
        log_offsets,
    );

    let recent_output = Arc::new(Mutex::new(VecDeque::new()));
    let first_fault = Arc::new(Mutex::new(None));
    let publish_startup_output = Arc::new(AtomicBool::new(true));
    let mut stdout_pump = child
        .stdout
        .take()
        .map(|stdout| {
            spawn_output_pump(
                task_id.to_string(),
                stdout,
                CommandOutputStream::Stdout,
                recent_output.clone(),
                None,
                Some(publish_startup_output.clone()),
                Some(first_fault.clone()),
            )
        })
        .transpose()?;
    let mut stderr_pump = child
        .stderr
        .take()
        .map(|stderr| {
            spawn_output_pump(
                task_id.to_string(),
                stderr,
                CommandOutputStream::Stderr,
                recent_output.clone(),
                None,
                Some(publish_startup_output.clone()),
                Some(first_fault.clone()),
            )
        })
        .transpose()?;

    tokio::time::sleep(EARLY_EXIT_GRACE_PERIOD).await;
    match child.try_wait() {
        Ok(Some(status)) => {
            finish_output_pumps(task_id, stdout_pump.take(), stderr_pump.take()).await;
            let output = recent_runner_output(&recent_output);
            let detail = if output.is_empty() {
                "\n运行器没有输出；请检查会话诊断报告".to_string()
            } else {
                format!("\n{output}")
            };
            use std::os::unix::process::ExitStatusExt as _;
            let mut report = crash_report;
            report.exit_signal = status.signal();
            report.compatibility_fault = *first_fault
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let code = status.code().map_or(u32::MAX, |exit_code| exit_code as u32);
            match crate::tasks::runtime::blocking::run_io(move || {
                report.finish_compatibility(Ok(code), &output, true)
            })
            .await
            {
                Ok(report) => {
                    append_task_log(task_id, format!("已保存启动期兼容层诊断：{}", report.id));
                }
                Err(error) => warn!(task_id, %error, "启动期诊断记录失败"),
            }
            return Err(format!("兼容运行器在启动检测期内退出（{status}）{detail}"));
        }
        Ok(None) => {}
        Err(error) => {
            // Keep tracking an uncertain child instead of abandoning an
            // active process with a permanently Running diagnostics record.
            spawn_process_monitor(
                task_id.to_string(),
                crash_report,
                child,
                stdout_pump,
                stderr_pump,
                recent_output,
                first_fault,
                launch_auth,
                None,
            );
            return Err(format!("检查兼容运行器进程状态失败：{error}"));
        }
    }
    publish_startup_output.store(false, Ordering::Release);
    let session = crate::core::version::game_info::GameSession::start(
        PathBuf::from(request.package_folder.as_ref()),
        process_id,
    )
    .await
    .map_err(|error| {
        append_task_log(task_id, format!("记录游戏启动统计失败：{error}"));
        error
    })
    .ok()
    .flatten();
    spawn_process_monitor(
        task_id.to_string(),
        crash_report,
        child,
        stdout_pump,
        stderr_pump,
        recent_output,
        first_fault,
        launch_auth,
        session,
    );
    update_progress(
        task_id,
        ProgressUpdate::advance(1)
            .total(LAUNCH_TOTAL_STEPS)
            .stage(TaskStage::LAUNCHING),
    );
    update_progress(
        task_id,
        ProgressUpdate::advance(0)
            .total(LAUNCH_TOTAL_STEPS)
            .stage(TaskStage::RUNNING_GAME),
    );
    Ok(Some(process_id))
}

async fn write_deployed_xgameruntime(target: &Path, bytes: &[u8]) -> Result<bool, String> {
    if tokio::fs::read(target)
        .await
        .is_ok_and(|current| current == bytes)
    {
        return Ok(false);
    }
    let parent = target
        .parent()
        .ok_or_else(|| "xgameruntime.dll 目标路径没有父目录".to_string())?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| format!("创建 xgameruntime.dll 目录失败：{error}"))?;
    let temporary = target.with_extension("dll.bmcbl-tmp");
    tokio::fs::write(&temporary, bytes)
        .await
        .map_err(|error| format!("写入 Rust xgameruntime.dll 失败：{error}"))?;
    if tokio::fs::rename(&temporary, target).await.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
        tokio::fs::write(target, bytes)
            .await
            .map_err(|error| format!("保存 Rust xgameruntime.dll 失败：{error}"))?;
    }
    Ok(true)
}

async fn deploy_linux_xgameruntime(
    runner: &crate::core::linux_runtime::Runner,
    wine_prefix: &Path,
    task_id: &str,
) -> Result<(), String> {
    let proton_root =
        runner_runtime_root(runner).ok_or_else(|| "无法确定 GDK-Proton 安装目录".to_string())?;
    let asset = super::super::xgameruntime::obtain().await?;
    let version = asset.version.as_deref().unwrap_or("未知版本");
    if asset.from_cache {
        append_task_log(
            task_id,
            format!("使用已缓存的 Rust xgameruntime.dll（版本 {version}）"),
        );
    } else {
        append_task_log(
            task_id,
            format!(
                "已从 GitHub Release 下载并校验 Rust xgameruntime.dll（版本 {version}，{} 字节）",
                asset.bytes.len()
            ),
        );
    }
    let bytes = asset.bytes.as_slice();
    // Proton/UMU copies its runtime DLLs from the runner into the prefix on
    // every launch, so the runner copy must be replaced as well; otherwise the
    // original WineGDK xgameruntime.dll overwrites the prefix copy.
    let runner_target = proton_root.join("files/lib/wine/x86_64-windows/xgameruntime.dll");
    let prefix_target = wine_prefix.join("drive_c/windows/system32/xgameruntime.dll");
    let runner_changed = write_deployed_xgameruntime(&runner_target, bytes).await?;
    let prefix_changed = write_deployed_xgameruntime(&prefix_target, bytes).await?;
    if runner_changed || prefix_changed {
        append_task_log(
            task_id,
            format!(
                "已部署 Rust xgameruntime.dll：{}（Prefix：{}）",
                runner_target.display(),
                prefix_target.display()
            ),
        );
    } else {
        append_task_log(task_id, "Rust xgameruntime.dll 已是最新版本");
    }
    Ok(())
}

fn registry_file_contains_value(path: &Path, section: &str, value: &str) -> bool {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return false;
    };
    let mut current_section = "";
    for line in contents.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            current_section = &rest[..end];
            continue;
        }
        if current_section == section && line.trim() == value {
            return true;
        }
    }
    false
}

fn winegdk_prerequisites_present(wine_prefix: &Path) -> bool {
    let system = wine_prefix.join("system.reg");
    let user = wine_prefix.join("user.reg");
    [
        (
            &system,
            r"Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM",
            r#""ConsoleMode"=dword:00000008"#,
        ),
        (
            &system,
            r"Software\\Microsoft\\WindowsRuntime\\ActivatableClassId\\Microsoft.Windows.Storage.Pickers.FileOpenPicker",
            r#""DllPath"="C:\\windows\\system32\\windows.storage.dll""#,
        ),
        (
            &system,
            r"Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\\WinHttp",
            r#""DefaultSecureProtocols"=dword:00000a00"#,
        ),
        (
            &system,
            r"Software\\Microsoft\\SchannelTLS\\Protocols\\TLS 1.3\\Client",
            r#""DisabledByDefault"=dword:00000001"#,
        ),
        (
            &user,
            "Environment",
            r#""MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_SHOWUI"="0""#,
        ),
        (
            &user,
            "Environment",
            r#""MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_FAILFAST"="0""#,
        ),
        (
            &user,
            "Environment",
            r#""MICROSOFT_WINDOWSAPPRUNTIME_DEPLOYMENT_INITIALIZE_ONERRORSHOWUI"="0""#,
        ),
    ]
    .iter()
    .all(|(path, section, value)| registry_file_contains_value(path, section, value))
}

async fn apply_roundmcdev_winegdk_prerequisites(
    runner: &crate::core::linux_runtime::Runner,
    wine_prefix: &Path,
    task_id: &str,
) -> Result<(), String> {
    let proton_root = crate::core::linux_runtime::runner_runtime_root(runner)
        .ok_or_else(|| "无法确定 RoundMCDev GDK-Proton 目录".to_string())?;
    let wine = proton_root.join("files/bin/wine");
    if !wine.is_file() {
        return Err(format!("RoundMCDev 缺少 wine：{}", wine.display()));
    }
    // Each `wine reg add` cold-starts wineserver and takes 10-14 seconds in
    // the bundled runner. These prerequisites are static per prefix, so skip
    // the seven Wine invocations when the prefix registry already has them.
    if winegdk_prerequisites_present(wine_prefix) {
        append_task_log(
            task_id,
            "已检测到 BedrockBoot WineGDK 注册表前置项，跳过重复写入",
        );
        return Ok(());
    }
    let registry_values = [
        (
            "HKLM\\Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM",
            "ConsoleMode",
            "REG_DWORD",
            "8",
        ),
        (
            "HKLM\\Software\\Microsoft\\WindowsRuntime\\ActivatableClassId\\Microsoft.Windows.Storage.Pickers.FileOpenPicker",
            "DllPath",
            "REG_SZ",
            r"C:\windows\system32\windows.storage.dll",
        ),
        (
            "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\\WinHttp",
            "DefaultSecureProtocols",
            "REG_DWORD",
            "2560",
        ),
        (
            "HKLM\\Software\\Microsoft\\SchannelTLS\\Protocols\\TLS 1.3\\Client",
            "DisabledByDefault",
            "REG_DWORD",
            "1",
        ),
        (
            "HKCU\\Environment",
            "MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_SHOWUI",
            "REG_SZ",
            "0",
        ),
        (
            "HKCU\\Environment",
            "MICROSOFT_WINDOWSAPPRUNTIME_BOOTSTRAP_INITIALIZE_FAILFAST",
            "REG_SZ",
            "0",
        ),
        (
            "HKCU\\Environment",
            "MICROSOFT_WINDOWSAPPRUNTIME_DEPLOYMENT_INITIALIZE_ONERRORSHOWUI",
            "REG_SZ",
            "0",
        ),
    ];
    for (key, value_name, value_type, value) in registry_values {
        let mut command = Command::new(&wine);
        command
            .args([
                "reg", "add", key, "/v", value_name, "/t", value_type, "/d", value, "/f",
            ])
            .env("WINEPREFIX", wine_prefix)
            .env("WINEDEBUG", "-all");
        set_runner_ld_library_path(&mut command, runner);
        let output = command
            .output()
            .await
            .map_err(|error| format!("执行 RoundMCDev WineGDK 注册表配置失败：{error}"))?;
        if !output.status.success() {
            return Err(format!(
                "RoundMCDev WineGDK 注册表配置失败：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    append_task_log(task_id, "已应用 BedrockBoot WineGDK 注册表前置项");
    Ok(())
}

async fn install_roundmcdev_cryptbase(
    runner: &crate::core::linux_runtime::Runner,
    wine_prefix: &Path,
    task_id: &str,
) -> Result<(), String> {
    let Some(proton_root) = crate::core::linux_runtime::runner_runtime_root(runner) else {
        return Err("无法确定 RoundMCDev GDK-Proton 目录".to_string());
    };
    let source = proton_root.join("files/lib/wine/x86_64-windows/cryptbase.dll");
    let destination = wine_prefix.join("drive_c/windows/system32/cryptbase.dll");
    let copied = crate::tasks::runtime::blocking::run_io(move || {
        if !source.is_file() || destination.is_file() {
            return Ok(false);
        }
        let parent = destination
            .parent()
            .ok_or_else(|| "cryptbase.dll 目标路径没有父目录".to_string())?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建 cryptbase.dll 目录失败：{error}"))?;
        std::fs::copy(&source, &destination)
            .map_err(|error| format!("复制 cryptbase.dll 失败：{error}"))?;
        Ok::<bool, String>(true)
    })
    .await
    .map_err(|error| format!("安装 cryptbase.dll 任务失败：{error}"))??;
    if copied {
        append_task_log(task_id, "已将 Proton-GDK cryptbase.dll 写入 Prefix");
    }
    Ok(())
}

async fn apply_roundmcdev_proton_patches(
    runner: &crate::core::linux_runtime::Runner,
    package_path: &Path,
    game_executable: &Path,
    task_id: &str,
) -> Result<(), String> {
    let proton_root = crate::core::linux_runtime::runner_runtime_root(runner)
        .ok_or_else(|| "无法确定 RoundMCDev GDK-Proton 目录".to_string())?;
    let proton_root_for_task = proton_root.clone();
    let package_path = package_path.to_path_buf();
    let game_executable = game_executable.to_path_buf();
    let report = crate::tasks::runtime::blocking::run_io(move || {
        let mut changes = Vec::new();
        let wine_directory = proton_root_for_task.join("files/lib/wine/x86_64-windows");
        if patch_roundmcdev_combase(&wine_directory.join("combase.dll"))? {
            changes.push("combase.RoOriginateErrorW");
        }
        if patch_roundmcdev_ntdll(&wine_directory.join("ntdll.dll"))? {
            changes.push("ntdll exception stubs");
        }
        let http_client = package_path.join("libHttpClient.GDK.dll");
        if patch_roundmcdev_lhc_xcurl_gate(&http_client)? {
            changes.push("libHttpClient XCurl gate");
        }
        if patch_roundmcdev_stack_reserve(&game_executable)? {
            changes.push("game stack reserve");
        }
        Ok::<Vec<&'static str>, String>(changes)
    })
    .await
    .map_err(|error| format!("执行 RoundMCDev patch 任务失败：{error}"))??;
    if report.is_empty() {
        append_task_log(task_id, "BedrockBoot patch 已存在或当前版本无需修改");
    } else {
        append_task_log(
            task_id,
            format!("已应用 BedrockBoot patch：{}", report.join("、")),
        );
    }
    Ok(())
}

fn patch_roundmcdev_combase(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut data =
        std::fs::read(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let Some(offset) = pe_export_file_offset(&data, "RoOriginateErrorW") else {
        return Ok(false);
    };
    let patch = [0x31, 0xC0, 0xC3, 0x90];
    if data.get(offset..offset + patch.len()) == Some(patch.as_slice()) {
        return Ok(false);
    }
    let end = offset
        .checked_add(patch.len())
        .ok_or_else(|| "combase patch 偏移溢出".to_string())?;
    if end > data.len() {
        return Err("combase patch 偏移超出文件范围".to_string());
    }
    data[offset..end].copy_from_slice(&patch);
    std::fs::write(path, data).map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    Ok(true)
}

fn patch_roundmcdev_ntdll(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut data =
        std::fs::read(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let signature = [
        0x55, 0x53, 0x48, 0x81, 0xEC, 0xC8, 0x00, 0x00, 0x00, 0x48, 0x8D, 0xAC, 0x24, 0xC0, 0x00,
        0x00, 0x00,
    ];
    let new_stub = [0xB8, 0x02, 0x00, 0x00, 0xC0, 0xC3, 0x90, 0x90];
    let mut changed = false;
    let mut cursor = 0;
    while let Some(offset) = find_bytes(&data, &signature, cursor) {
        let call_offset = offset + signature.len();
        let matches_funnel = data.get(call_offset..call_offset + 9).is_some_and(|bytes| {
            bytes.starts_with(&[0x48, 0x89, 0xD9, 0xE8]) && bytes.get(7..9) == Some(&[0xEB, 0xF6])
        });
        if matches_funnel {
            let end = offset + new_stub.len();
            if end > data.len() {
                return Err("ntdll patch 偏移超出文件范围".to_string());
            }
            if data[offset..end] != new_stub {
                data[offset..end].copy_from_slice(&new_stub);
                changed = true;
            }
        }
        cursor = offset + signature.len();
    }
    if changed {
        std::fs::write(path, data)
            .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    }
    Ok(changed)
}

fn patch_roundmcdev_lhc_xcurl_gate(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut data =
        std::fs::read(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let gate = [
        0x83, 0xC0, 0xFE, 0xBA, 0x04, 0x00, 0x00, 0x00, 0x48, 0x8D, 0x0D,
    ];
    let compare = [0x83, 0xF8, 0x06];
    let Some(gate_offset) = find_bytes(&data, &gate, 0) else {
        return Ok(false);
    };
    let Some(compare_offset) = find_bytes(&data, &compare, gate_offset + gate.len()) else {
        return Ok(false);
    };
    let patch_offset = compare_offset + compare.len();
    let end = patch_offset + 6;
    if end > data.len() {
        return Err("libHttpClient patch 偏移超出文件范围".to_string());
    }
    if data[patch_offset..end] == [0x90; 6] {
        return Ok(false);
    }
    data[patch_offset..end].fill(0x90);
    std::fs::write(path, data).map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    Ok(true)
}

fn patch_roundmcdev_stack_reserve(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut data =
        std::fs::read(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let Some(nt_offset) = pe_nt_offset(&data) else {
        return Ok(false);
    };
    let optional_offset = nt_offset + 4 + 20;
    if read_u16(&data, optional_offset) != Some(0x20B) {
        return Ok(false);
    }
    let field_offset = optional_offset + 72;
    let Some(current) = read_u64(&data, field_offset) else {
        return Ok(false);
    };
    const TARGET_STACK_RESERVE: u64 = 0x1000000;
    if current >= TARGET_STACK_RESERVE {
        return Ok(false);
    }
    let end = field_offset + 8;
    if end > data.len() {
        return Err("游戏 stack reserve 偏移超出文件范围".to_string());
    }
    data[field_offset..end].copy_from_slice(&TARGET_STACK_RESERVE.to_le_bytes());
    std::fs::write(path, data).map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    Ok(true)
}

fn find_bytes(data: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start >= data.len() || needle.len() > data.len() {
        return None;
    }
    data[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| start + offset)
}

fn pe_nt_offset(data: &[u8]) -> Option<usize> {
    let nt_offset = usize::try_from(read_u32(data, 0x3C)?).ok()?;
    (read_u32(data, nt_offset) == Some(0x0000_4550)).then_some(nt_offset)
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    data.get(offset..offset + 8).map(|bytes| {
        u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
    })
}

fn pe_rva_to_file_offset(data: &[u8], rva: u32) -> Option<usize> {
    let nt_offset = pe_nt_offset(data)?;
    let section_count = usize::from(read_u16(data, nt_offset + 6)?);
    let optional_size = usize::from(read_u16(data, nt_offset + 20)?);
    let section_table = nt_offset.checked_add(24)?.checked_add(optional_size)?;
    for index in 0..section_count {
        let offset = section_table.checked_add(index.checked_mul(40)?)?;
        let virtual_size = read_u32(data, offset + 8)?;
        let virtual_address = read_u32(data, offset + 12)?;
        let raw_size = read_u32(data, offset + 16)?;
        let raw_pointer = read_u32(data, offset + 20)?;
        let section_size = virtual_size.max(raw_size);
        if rva >= virtual_address && rva - virtual_address < section_size {
            let file_offset =
                usize::try_from(raw_pointer.checked_add(rva - virtual_address)?).ok()?;
            return (file_offset < data.len()).then_some(file_offset);
        }
    }
    None
}

fn pe_export_file_offset(data: &[u8], export_name: &str) -> Option<usize> {
    let nt_offset = pe_nt_offset(data)?;
    let optional_offset = nt_offset + 24;
    let export_rva = read_u32(data, optional_offset + 96)?;
    let export_offset = pe_rva_to_file_offset(data, export_rva)?;
    let name_count = usize::try_from(read_u32(data, export_offset + 24)?).ok()?;
    let functions_rva = read_u32(data, export_offset + 28)?;
    let names_rva = read_u32(data, export_offset + 32)?;
    let ordinals_rva = read_u32(data, export_offset + 36)?;
    let names_offset = pe_rva_to_file_offset(data, names_rva)?;
    let ordinals_offset = pe_rva_to_file_offset(data, ordinals_rva)?;
    let functions_offset = pe_rva_to_file_offset(data, functions_rva)?;
    for index in 0..name_count {
        let name_rva = read_u32(data, names_offset + index * 4)?;
        let name_offset = pe_rva_to_file_offset(data, name_rva)?;
        let end = data
            .get(name_offset..)?
            .iter()
            .position(|byte| *byte == 0)
            .map(|length| name_offset + length)?;
        if data.get(name_offset..end)? != export_name.as_bytes() {
            continue;
        }
        let ordinal = usize::from(read_u16(data, ordinals_offset + index * 2)?);
        let function_rva = read_u32(data, functions_offset + ordinal * 4)?;
        return pe_rva_to_file_offset(data, function_rva);
    }
    None
}

async fn apply_roundmcdev_game_fixes(
    runner: &crate::core::linux_runtime::Runner,
    game_executable: &Path,
    task_id: &str,
) -> Result<(), String> {
    let Some(bundle_root) = crate::core::linux_runtime::roundmcdev_bundle_root(runner) else {
        return Ok(());
    };

    let game_fix = bundle_root.join("gameFix");
    let game_patch = bundle_root.join("GamePatch/gdk/mcpatcher_core.dll");
    let game_directory = game_executable
        .parent()
        .ok_or_else(|| "游戏 EXE 没有有效的父目录".to_string())?
        .to_path_buf();
    let game_directory_for_log = game_directory.clone();
    let bundle_root_for_log = bundle_root.clone();
    let stdio_workaround_enabled = crate::tasks::runtime::blocking::run_io(move || {
        copy_directory_contents(&game_fix, &game_directory)
            .map_err(|error| format!("复制 RoundMCDev gameFix 失败：{error}"))?;
        install_xcurl_ca_bundle(&game_fix, &game_directory)?;
        install_roundmcdev_bloader_mod(
            &game_directory,
            &game_patch,
            ROUNDMCDEV_BLOADER_MOD_VERSION,
        )?;
        remove_legacy_roundmcdev_preload(&game_directory)?;
        configure_stdout_capture_blocker(&game_directory, bloader::embedded_version_string())
    })
    .await
    .map_err(|error| format!("应用 RoundMCDev 游戏修复任务失败：{error}"))??;
    if stdio_workaround_enabled {
        append_task_log(
            task_id,
            "已启用 BLoader 0.2.11 Linux 无窗口日志递归兼容模式",
        );
    }
    append_task_log(
        task_id,
        format!(
            "已应用 RoundMCDev 游戏修复到 {}：{}",
            game_directory_for_log.display(),
            bundle_root_for_log.display()
        ),
    );
    Ok(())
}

/// GDK's XCurl/OpenSSL resolves its default CA bundle relative to the game
/// directory's parent (`../etc/ssl/certs/ca-bundle.crt`). The gameFix payload
/// only installs `etc` inside the game directory, so copy the same bundle to
/// the shared versions root as well; otherwise every libHttpClient HTTPS
/// request fails with CURLE_SSL_CACERT_BADFILE (77).
fn install_xcurl_ca_bundle(game_fix: &Path, game_directory: &Path) -> Result<(), String> {
    let source = game_fix.join("etc/ssl/certs/ca-bundle.crt");
    if !source.is_file() {
        return Ok(());
    }
    let Some(versions_root) = game_directory.parent() else {
        return Ok(());
    };
    let target = versions_root.join("etc/ssl/certs/ca-bundle.crt");
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建 XCurl CA 目录 {} 失败：{error}", parent.display()))?;
    }
    let unchanged = std::fs::read(&target)
        .is_ok_and(|existing| std::fs::read(&source).is_ok_and(|wanted| existing == wanted));
    if !unchanged {
        std::fs::copy(&source, &target)
            .map_err(|error| format!("部署 XCurl CA 证书 {} 失败：{error}", target.display()))?;
    }
    Ok(())
}

const ROUNDMCDEV_BLOADER_MOD_DIRECTORY: &str = "roundmcdev-game-patch";
const ROUNDMCDEV_BLOADER_MOD_ENTRY: &str = "mcpatcher_core.dll";
const ROUNDMCDEV_BLOADER_MOD_VERSION: &str = "Release10-32";
const BLOADER_STDIO_RECURSION_VERSION_PREFIX: &str = "0.2.11";
const BLOADER_LEGACY_STDIO_WORKAROUND_KEY: &str = "_bmcbl_linux_stdio_workaround";
const BLOADER_LEGACY_ORIGINAL_DEBUG_CONSOLE_KEY: &str = "_bmcbl_original_enable_debug_console";
const BLOADER_PROCESS_CAPTURE_DIRECTORY: &str = "logs/captured-stdio";
const BLOADER_PROCESS_STDOUT_CAPTURE_NAME: &str = "process-stdout.raw.log";
const BLOADER_PROCESS_CAPTURE_BLOCKER_MARKER: &str = ".bmcbl-disable-recursive-capture";

fn install_roundmcdev_bloader_mod(
    game_directory: &Path,
    source_dll: &Path,
    release_tag: &str,
) -> Result<(), String> {
    if !source_dll.is_file() {
        return Err(format!(
            "RoundMCDev GamePatch 不存在：{}",
            source_dll.display()
        ));
    }
    let mod_directory = game_directory
        .join("mods")
        .join(ROUNDMCDEV_BLOADER_MOD_DIRECTORY);
    std::fs::create_dir_all(&mod_directory)
        .map_err(|error| format!("创建 BLoader 原生 Mod 目录失败：{error}"))?;
    let target_dll = mod_directory.join(ROUNDMCDEV_BLOADER_MOD_ENTRY);
    std::fs::copy(source_dll, &target_dll)
        .map_err(|error| format!("部署 BLoader GamePatch DLL 失败：{error}"))?;

    let manifest = serde_json::json!({
        "id": "roundmcdev.game-patch",
        "name": "RoundMCDev GamePatch",
        "entry": ROUNDMCDEV_BLOADER_MOD_ENTRY,
        "type": "native",
        "version": release_tag,
        "author": "RoundMCDev",
        "description": "Minecraft Bedrock GDK 网络兼容补丁",
        "required": true,
        "notify_success": false,
    });
    let manifest_contents = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("生成 BLoader GamePatch 清单失败：{error}"))?;
    std::fs::write(mod_directory.join("manifest.json"), manifest_contents)
        .map_err(|error| format!("写入 BLoader GamePatch 清单失败：{error}"))?;
    Ok(())
}

fn remove_legacy_roundmcdev_preload(game_directory: &Path) -> Result<(), String> {
    let legacy_path = game_directory.join("preload/mcpatcher_core.dll");
    if !legacy_path.is_file() {
        return Ok(());
    }
    std::fs::remove_file(&legacy_path)
        .map_err(|error| format!("清理错误启动链路遗留的 preload GamePatch 失败：{error}"))
}

/// Apply the same data-location policy as Windows without changing the host
/// path in the instance config. Only the loader's runtime path uses Wine syntax.
fn configure_bloader_data_directory(
    instance_directory: &Path,
    game_directory: &Path,
    settings: &crate::core::version::settings::VersionConfig,
) -> Result<(), String> {
    use crate::core::minecraft::paths::redirected_data_directory;
    use crate::core::version::{game_info::write_json_atomically, settings::read_json_object};

    let config_path = game_directory.join("config.json");
    let original = read_json_object(&config_path)?;
    let mut config = original.clone();
    let runtime_root = if settings.enable_redirection {
        let root =
            redirected_data_directory(instance_directory, settings.game_data_directory.as_deref())
                .ok_or_else(|| "游戏数据重定向目录必须为绝对路径".to_string())?;
        // A Unix filename containing a backslash is not a Windows path
        // component. Avoid redirecting to a different directory by accident.
        if root.components().any(|component| match component {
            Component::Normal(value) => value.to_str().is_none_or(|value| value.contains('\\')),
            _ => false,
        }) {
            return Err(format!(
                "游戏数据目录无法转换为 Wine 路径：{}",
                root.display()
            ));
        }
        let windows_root = wine_z_path(&root)?
            .into_string()
            .map_err(|_| format!("游戏数据目录无法转换为 Wine 路径：{}", root.display()))?;
        std::fs::create_dir_all(&root)
            .map_err(|error| format!("无法创建游戏数据目录 {}：{error}", root.display()))?;
        windows_root
    } else {
        String::new()
    };
    config.insert(
        "enable_redirection".into(),
        settings.enable_redirection.into(),
    );
    config.insert("redirection_root".into(), runtime_root.into());
    if config != original {
        write_json_atomically(&config_path, &config)?;
    }
    Ok(())
}

/// Applies the launcher's custom cloud-save selection to this instance's
/// BLoader config.json, mirroring the Windows launch. Folder locations are
/// rewritten into the Wine `Z:` namespace; remote backends return their sealed
/// vault record, which travels to BLoader over the session socket.
async fn configure_bloader_cloud_saves(
    game_executable: &Path,
) -> Result<Option<crate::core::minecraft::cloud_saves::SealedMaterial>, String> {
    use crate::core::minecraft::cloud_saves::{Failure, apply_launch_storage, profiles::Catalog};
    use crate::core::version::{game_info::write_json_atomically, settings::read_json_object};
    let Some(game_directory) = game_executable.parent() else {
        return Err(format!("游戏路径没有父目录：{}", game_executable.display()));
    };
    let config_path = game_directory.join("config.json");
    let storage_message = |failure: Failure| match failure {
        Failure::Profile => "请在云存档设置中选择存储，或在实例设置中关闭自定义云存档".to_string(),
        _ => "无法应用云存档设置".to_string(),
    };
    crate::tasks::runtime::blocking::run_io(move || {
        if !config_path.is_file() {
            return Ok(None);
        }
        let original = read_json_object(&config_path)?;
        let mut config = original.clone();
        let material = apply_launch_storage(&mut config, Catalog::load, |directory| {
            wine_z_path(directory)
                .map(|root| root.to_string_lossy().into_owned())
                .map_err(|_| Failure::UnsafePath)
        })
        .map_err(storage_message)?;
        if config != original {
            write_json_atomically(&config_path, &config)?;
        }
        Ok(material)
    })
    .await
    .map_err(|error| format!("应用云存档设置任务失败：{error}"))?
}

fn configure_stdout_capture_blocker(
    game_directory: &Path,
    bloader_version: &str,
) -> Result<bool, String> {
    let config_path = game_directory.join("config.json");
    let debug_console_enabled = migrate_bloader_stdio_config(&config_path)?;
    let vulnerable = bloader_version.starts_with(BLOADER_STDIO_RECURSION_VERSION_PREFIX);
    let capture_path = game_directory
        .join(BLOADER_PROCESS_CAPTURE_DIRECTORY)
        .join(BLOADER_PROCESS_STDOUT_CAPTURE_NAME);

    if !vulnerable || debug_console_enabled {
        remove_capture_blocker(&capture_path)?;
        return Ok(false);
    }

    install_capture_blocker(&capture_path)?;
    Ok(true)
}

fn migrate_bloader_stdio_config(config_path: &Path) -> Result<bool, String> {
    if !config_path.is_file() {
        return Ok(false);
    }
    let contents =
        std::fs::read(config_path).map_err(|error| format!("读取 BLoader 配置失败：{error}"))?;
    let mut config = serde_json::from_slice::<serde_json::Value>(&contents)
        .map_err(|error| format!("解析 BLoader 配置失败：{error}"))?;
    let config = config
        .as_object_mut()
        .ok_or_else(|| "BLoader config.json 根节点不是对象".to_string())?;
    let legacy_workaround = config.remove(BLOADER_LEGACY_STDIO_WORKAROUND_KEY);
    let legacy_original_debug_console = config.remove(BLOADER_LEGACY_ORIGINAL_DEBUG_CONSOLE_KEY);
    let legacy_config_changed =
        legacy_workaround.is_some() || legacy_original_debug_console.is_some();
    let legacy_workaround_enabled = legacy_workaround
        .as_ref()
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if legacy_workaround_enabled {
        let original = legacy_original_debug_console
            .as_ref()
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        config.insert(
            "enable_debug_console".to_string(),
            serde_json::Value::Bool(original),
        );
    }
    let debug_console_enabled = config
        .get("enable_debug_console")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !legacy_config_changed {
        return Ok(debug_console_enabled);
    }

    let contents = serde_json::to_vec_pretty(&config)
        .map_err(|error| format!("生成 BLoader 配置失败：{error}"))?;
    let config_directory = config_path
        .parent()
        .ok_or_else(|| "BLoader 配置没有有效的父目录".to_string())?;
    let mut temporary = tempfile::NamedTempFile::new_in(config_directory)
        .map_err(|error| format!("创建 BLoader 临时配置失败：{error}"))?;
    use std::io::Write as _;
    temporary
        .write_all(&contents)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| format!("写入 BLoader 临时配置失败：{error}"))?;
    temporary
        .persist(config_path)
        .map_err(|error| format!("保存 BLoader 配置失败：{}", error.error))?;
    Ok(debug_console_enabled)
}

fn install_capture_blocker(capture_path: &Path) -> Result<(), String> {
    let capture_directory = capture_path
        .parent()
        .ok_or_else(|| "BLoader stdout 捕获路径没有有效的父目录".to_string())?;
    std::fs::create_dir_all(capture_directory)
        .map_err(|error| format!("创建 BLoader stdout 捕获目录失败：{error}"))?;

    match std::fs::symlink_metadata(capture_path) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => std::fs::remove_file(capture_path)
            .map_err(|error| format!("清理 BLoader 递归 stdout 日志失败：{error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("检查 BLoader stdout 捕获路径失败：{error}")),
    }
    std::fs::create_dir_all(capture_path)
        .map_err(|error| format!("创建 BLoader stdout 捕获阻断目录失败：{error}"))?;
    std::fs::write(
        capture_path.join(BLOADER_PROCESS_CAPTURE_BLOCKER_MARKER),
        b"BMCBL blocks BLoader 0.2.11 recursive process stdout capture on Linux.\n",
    )
    .map_err(|error| format!("写入 BLoader stdout 捕获阻断标记失败：{error}"))
}

fn remove_capture_blocker(capture_path: &Path) -> Result<(), String> {
    let marker_path = capture_path.join(BLOADER_PROCESS_CAPTURE_BLOCKER_MARKER);
    if !marker_path.is_file() {
        return Ok(());
    }
    std::fs::remove_file(&marker_path)
        .map_err(|error| format!("移除 BLoader stdout 捕获阻断标记失败：{error}"))?;
    std::fs::remove_dir(capture_path)
        .map_err(|error| format!("移除 BLoader stdout 捕获阻断目录失败：{error}"))
}

fn copy_directory_contents(source: &Path, destination: &Path) -> Result<(), String> {
    if !source.is_dir() {
        return Err(format!("源目录不存在：{}", source.display()));
    }
    std::fs::create_dir_all(destination)
        .map_err(|error| format!("创建目标目录 {} 失败：{error}", destination.display()))?;
    for entry in std::fs::read_dir(source)
        .map_err(|error| format!("读取源目录 {} 失败：{error}", source.display()))?
    {
        let entry = entry.map_err(|error| format!("读取修复文件条目失败：{error}"))?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if source_path.is_dir() {
            copy_directory_contents(&source_path, &destination_path)?;
        } else {
            std::fs::copy(&source_path, &destination_path).map_err(|error| {
                format!(
                    "复制 {} 到 {} 失败：{error}",
                    source_path.display(),
                    destination_path.display()
                )
            })?;
        }
    }
    Ok(())
}

async fn stop_lingering_proton_processes(
    runner: &crate::core::linux_runtime::Runner,
    prefix_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    let proton_root =
        runner_runtime_root(runner).ok_or_else(|| "无法确定 Proton-GDK 安装目录".to_string())?;
    let wineserver = [
        proton_root.join("files/bin/wineserver"),
        proton_root.join("files/bin-wow64/wineserver"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
    .ok_or_else(|| {
        format!(
            "Proton-GDK 中没有找到 wineserver：{}",
            proton_root.display()
        )
    })?;

    append_task_log(task_id, "正在清理该实例遗留的 Wine 进程");
    let mut command = Command::new(&wineserver);
    set_runner_ld_library_path(&mut command, runner);
    command
        .arg("-k")
        .arg("-w")
        .env("WINEPREFIX", proton_wine_prefix_path(prefix_path))
        .stdin(Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .map_err(|_| "清理遗留的 Wine 进程超时".to_string())?
        .map_err(|error| format!("无法执行 wineserver {} 清理：{error}", wineserver.display()))?;
    append_command_output(task_id, &output.stdout, CommandOutputStream::Stdout);
    append_command_output(task_id, &output.stderr, CommandOutputStream::Stderr);
    if !output.status.success() {
        // `wineserver -k` returns exit code 1 when no Wine process is running
        // for this prefix — the normal case on a fresh or cleanly-closed
        // prefix. The wineserver cleanup is not strictly necessary, so
        // treat a non-zero exit as a benign no-op instead of aborting the
        // launch. Only spawn failures and timeouts remain fatal (handled
        // above via `?`).
        let code = output.status.code().unwrap_or(-1);
        warn!(
            task_id,
            code, "wineserver -k exited non-zero; treating as no-op when no process is running"
        );
        append_task_log(
            task_id,
            format!("没有正在运行的 Wine 进程（wineserver 退出代码 {code}），继续启动"),
        );
    }
    Ok(())
}

async fn initialize_wine_prefix(
    wine_executable: &Path,
    prefix_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    if prefix_path.join("drive_c").is_dir() && prefix_path.join("dosdevices").is_dir() {
        append_task_log(task_id, "Wine prefix 已存在，跳过初始化");
        return Ok(());
    }

    let wineboot = wine_executable
        .parent()
        .map(|parent| parent.join("wineboot"))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("wineboot"));
    append_task_log(
        task_id,
        format!("初始化 Wine prefix：{}", prefix_path.display()),
    );

    let output = tokio::time::timeout(
        Duration::from_secs(120),
        Command::new(&wineboot)
            .arg("-u")
            .env("WINEPREFIX", prefix_path)
            .env("WINEARCH", "win64")
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "初始化 Wine prefix 超时".to_string())?
    .map_err(|error| format!("无法执行 wineboot {}：{error}", wineboot.display()))?;

    append_command_output(task_id, &output.stdout, CommandOutputStream::Stdout);
    append_command_output(task_id, &output.stderr, CommandOutputStream::Stderr);
    if !output.status.success() {
        return Err(format!(
            "Wine prefix 初始化失败，退出代码 {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

async fn install_wine_game_input(
    wine_executable: &Path,
    prefix_path: &Path,
    package_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    let marker = prefix_path.join(".bmcbl-gameinput-installed");
    if marker.is_file() {
        return Ok(());
    }

    let installer = find_game_input_installer(package_path);
    let Some(installer) = installer else {
        append_task_log(task_id, "未找到 GameInput 安装包，跳过 Wine 组件安装");
        return Ok(());
    };

    // GDK archives seen in the wild may contain a literal `\\` in the Unix
    // filename. Wine interprets that character as a Windows separator, so
    // provide a normalized temporary name before invoking msiexec.
    let normalized_installer = if installer
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains('\\'))
    {
        let normalized = prefix_path.join("GameInputRedist.msi");
        std::fs::copy(&installer, &normalized)
            .map_err(|error| format!("复制 GameInput 安装包失败：{error}"))?;
        normalized
    } else {
        installer.clone()
    };
    append_task_log(
        task_id,
        format!("安装 Wine GameInput：{}", normalized_installer.display()),
    );
    // Wine cannot reliably execute an MSI by passing it directly to `wine`;
    // invoke the Windows Installer entry point instead (the Proton wrapper
    // handles this dispatch internally).
    let msiexec = wine_executable
        .parent()
        .map(|parent| parent.join("msiexec"))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("msiexec"));
    let output = tokio::time::timeout(
        GAME_INPUT_INSTALL_TIMEOUT,
        Command::new(&msiexec)
            .arg("/i")
            .arg(&normalized_installer)
            .env("WINEPREFIX", prefix_path)
            .env("WINEARCH", "win64")
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "安装 Wine GameInput 超时".to_string())?
    .map_err(|error| format!("无法启动 Wine Installer {}：{error}", msiexec.display()))?;

    append_command_output(task_id, &output.stdout, CommandOutputStream::Stdout);
    append_command_output(task_id, &output.stderr, CommandOutputStream::Stderr);
    if !output.status.success() {
        append_task_log(
            task_id,
            format!(
                "Wine GameInput 安装未完成（退出代码 {}），继续尝试启动游戏",
                output.status.code().unwrap_or(-1)
            ),
        );
        return Ok(());
    }
    if normalized_installer != installer {
        std::fs::remove_file(&normalized_installer)
            .map_err(|error| format!("清理 GameInput 临时安装包失败：{error}"))?;
    }
    std::fs::write(&marker, b"installed\n")
        .map_err(|error| format!("写入 GameInput 状态失败：{error}"))?;
    Ok(())
}

async fn install_proton_game_input(
    runner: &crate::core::linux_runtime::Runner,
    prefix_path: &Path,
    package_path: &Path,
    task_id: &str,
) -> Result<(), String> {
    let marker = prefix_path.join(".bmcbl-proton-gameinput-installed");
    let wine_prefix = proton_wine_prefix_path(prefix_path);
    if proton_game_input_is_ready_at(&wine_prefix).await? {
        tokio::fs::write(&marker, b"installed\n")
            .await
            .map_err(|error| format!("写入 Proton-GDK GameInput 状态失败：{error}"))?;
        append_task_log(
            task_id,
            "已在 Proton prefix 中检测到 GameInput，跳过重复安装",
        );
        return Ok(());
    }
    if marker.is_file() {
        tokio::fs::remove_file(&marker)
            .await
            .map_err(|error| format!("清理失效的 Proton-GDK GameInput 状态失败：{error}"))?;
        append_task_log(task_id, "检测到失效的 GameInput 状态，正在重新安装");
    }

    let Some(installer) = find_game_input_installer(package_path) else {
        return Err(format!(
            "缺少 Proton-GDK 必需组件：在 {} 中未找到 Installers/GameInputRedist.msi",
            package_path.display()
        ));
    };

    let temporary_installer = if installer
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains('\\'))
    {
        let normalized = prefix_path.join("GameInputRedist.msi");
        tokio::fs::copy(&installer, &normalized)
            .await
            .map_err(|error| format!("复制 Proton-GDK GameInput 安装包失败：{error}"))?;
        Some(normalized)
    } else {
        None
    };
    let normalized_installer = temporary_installer.as_deref().unwrap_or(&installer);

    append_task_log(
        task_id,
        format!(
            "使用 Proton-GDK 安装 GameInput：{}",
            normalized_installer.display()
        ),
    );
    let mut command = if runner.kind == RunnerKind::Umu {
        let proton_root = runner_runtime_root(runner)
            .ok_or_else(|| "无法确定 RoundMCDev Proton-GDK 目录".to_string())?;
        let wine = proton_root.join("files/bin/wine");
        if !wine.is_file() {
            return Err(format!("Proton-GDK 中没有找到 wine：{}", wine.display()));
        }
        let mut command = Command::new(wine);
        command
            .env("WINEPREFIX", &wine_prefix)
            .env("WINEDEBUG", "-all")
            .env("WINEDLLOVERRIDES", "advapi32=n,b");
        set_runner_ld_library_path(&mut command, runner);
        command
    } else {
        let mut command = Command::new(&runner.executable);
        configure_proton_command(&mut command, runner, prefix_path, task_id, None).await?;
        command.arg("runinprefix");
        command
    };
    let windows_installer = wine_z_path(normalized_installer)?;
    command
        .arg("msiexec")
        .arg("/i")
        .arg(&windows_installer)
        .arg("/quiet")
        .arg("/norestart")
        .current_dir(normalized_installer.parent().unwrap_or(package_path))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    debug!(task_id, command = ?command, "prepared Proton-GDK GameInput installer command");
    append_task_log(task_id, "正在通过 Proton-GDK 静默安装 GameInput Runtime");

    let mut child = command.spawn().map_err(|error| {
        format!(
            "无法通过 Proton-GDK 启动 GameInput 安装器 {}：{error}",
            runner.executable.display()
        )
    })?;
    let recent_output = Arc::new(Mutex::new(VecDeque::new()));
    let (failure_sender, mut failure_receiver) = mpsc::unbounded_channel();
    let mut stdout_pump = child
        .stdout
        .take()
        .map(|stdout| {
            spawn_output_pump(
                task_id.to_string(),
                stdout,
                CommandOutputStream::Stdout,
                recent_output.clone(),
                Some(failure_sender.clone()),
                None,
                None,
            )
        })
        .transpose()?;
    let mut stderr_pump = child
        .stderr
        .take()
        .map(|stderr| {
            spawn_output_pump(
                task_id.to_string(),
                stderr,
                CommandOutputStream::Stderr,
                recent_output.clone(),
                Some(failure_sender),
                None,
                None,
            )
        })
        .transpose()?;

    enum InstallOutcome {
        Exited(std::io::Result<std::process::ExitStatus>),
        RunnerFailure(String),
        TimedOut,
    }

    let outcome = tokio::select! {
        result = child.wait() => InstallOutcome::Exited(result),
        Some(failure) = failure_receiver.recv() => InstallOutcome::RunnerFailure(failure),
        () = tokio::time::sleep(GAME_INPUT_INSTALL_TIMEOUT) => InstallOutcome::TimedOut,
    };
    let status = match outcome {
        InstallOutcome::Exited(result) => {
            result.map_err(|error| format!("等待 Proton-GDK GameInput 安装失败：{error}"))?
        }
        InstallOutcome::RunnerFailure(failure) => {
            if let Err(error) = child.kill().await {
                append_task_log(task_id, format!("终止失败的 GameInput 安装器失败：{error}"));
            }
            finish_output_pumps(task_id, stdout_pump.take(), stderr_pump.take()).await;
            return Err(failure);
        }
        InstallOutcome::TimedOut => {
            if let Err(error) = child.kill().await {
                append_task_log(task_id, format!("终止超时的 GameInput 安装器失败：{error}"));
            }
            finish_output_pumps(task_id, stdout_pump.take(), stderr_pump.take()).await;
            return Err(
                "GameInput 安装超时；已停止启动，避免使用缺少原生 GameInput 的 Prefix".to_string(),
            );
        }
    };
    finish_output_pumps(task_id, stdout_pump.take(), stderr_pump.take()).await;
    if !status.success() {
        let detail = recent_runner_output(&recent_output);
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!("\n{detail}")
        };
        return Err(format!(
            "GameInput 安装失败，退出代码 {}{detail}",
            status.code().unwrap_or(-1)
        ));
    }

    append_task_log(task_id, "等待 Proton 写入 GameInput 文件与注册状态");
    if !wait_for_proton_game_input_ready_at(&wine_prefix, GAME_INPUT_REGISTRATION_TIMEOUT).await? {
        return Err(format!(
            "GameInput 安装器已退出，但未检测到原生 GameInputRedist.dll、服务程序或注册表；Prefix：{}",
            wine_prefix.display()
        ));
    }

    if let Some(temporary_installer) = temporary_installer {
        tokio::fs::remove_file(&temporary_installer)
            .await
            .map_err(|error| format!("清理 Proton-GDK GameInput 临时安装包失败：{error}"))?;
    }

    tokio::fs::write(&marker, b"installed\n")
        .await
        .map_err(|error| format!("写入 Proton-GDK GameInput 状态失败：{error}"))?;
    append_task_log(task_id, "Proton-GDK GameInput 安装完成");
    Ok(())
}

async fn proton_game_input_is_ready(prefix_path: &Path) -> Result<bool, String> {
    proton_game_input_is_ready_at(&prefix_path.join("pfx")).await
}

async fn proton_game_input_is_ready_at(prefix: &Path) -> Result<bool, String> {
    let game_input_directory = prefix.join("drive_c/Program Files/Microsoft GameInput/x64");
    if !game_input_directory.join("GameInputRedist.dll").is_file()
        || !game_input_directory
            .join("GameInputRedistService.exe")
            .is_file()
    {
        return Ok(false);
    }

    for registry_path in [prefix.join("system.reg"), prefix.join("user.reg")] {
        match tokio::fs::read_to_string(&registry_path).await {
            Ok(registry) => {
                if registry.contains("GameInput3Redist")
                    || registry.contains("GameInput Redist Service")
                {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "读取 Proton GameInput 注册状态 {} 失败：{error}",
                    registry_path.display()
                ));
            }
        }
    }
    Ok(false)
}

async fn wait_for_proton_game_input_ready(
    prefix_path: &Path,
    timeout: Duration,
) -> Result<bool, String> {
    wait_for_proton_game_input_ready_at(&prefix_path.join("pfx"), timeout).await
}

async fn wait_for_proton_game_input_ready_at(
    prefix: &Path,
    timeout: Duration,
) -> Result<bool, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if proton_game_input_is_ready_at(prefix).await? {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn wine_z_path(path: &Path) -> Result<OsString, String> {
    if !path.is_absolute() {
        return Err(format!(
            "无法将相对路径转换为 Wine 路径：{}",
            path.display()
        ));
    }

    let mut windows_path = OsString::from("Z:");
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(value) => {
                windows_path.push("\\");
                windows_path.push(value);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!("Wine 安装路径不能包含父目录：{}", path.display()));
            }
            Component::Prefix(_) => {
                return Err(format!("无法转换当前平台路径：{}", path.display()));
            }
        }
    }
    if windows_path == "Z:" {
        windows_path.push("\\");
    }
    Ok(windows_path)
}

fn find_game_input_installer(package_path: &Path) -> Option<PathBuf> {
    [
        package_path.join("Installers").join("GameInputRedist.msi"),
        package_path.join("Installers\\GameInputRedist.msi"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandOutputStream {
    Stdout,
    Stderr,
}

fn append_command_output(task_id: &str, output: &[u8], output_stream: CommandOutputStream) {
    let stream = match output_stream {
        CommandOutputStream::Stdout => "stdout",
        CommandOutputStream::Stderr => "stderr",
    };
    let text = String::from_utf8_lossy(output);
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        append_task_log(task_id, format!("{stream}: {line}"));
    }
}

fn resolve_game_executable(package_path: &Path) -> Result<PathBuf, String> {
    if package_path.is_file()
        && package_path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Ok(package_path.to_path_buf());
    }

    [
        "Minecraft.Windows.exe",
        "Minecraft.exe",
        "Content/Minecraft.Windows.exe",
        "Content/Minecraft.exe",
    ]
    .into_iter()
    .map(|relative_path| package_path.join(relative_path))
    .find(|candidate| candidate.is_file())
    .ok_or_else(|| {
        format!(
            "在 {} 中没有找到可由 Proton/Wine 启动的 Minecraft 可执行文件",
            package_path.display()
        )
    })
}

fn proton_prefix_path(folder_name: &str) -> Result<PathBuf, String> {
    Ok(crate::core::minecraft::paths::compatibility_prefix_dir(
        folder_name,
    ))
}

fn sanitize_instance_folder_name(folder_name: &str) -> String {
    crate::core::minecraft::paths::sanitize_compatibility_prefix_name(folder_name)
}

fn spawn_output_pump<R>(
    task_id: String,
    reader: R,
    output_stream: CommandOutputStream,
    recent_output: Arc<Mutex<VecDeque<String>>>,
    failure_sender: Option<mpsc::UnboundedSender<String>>,
    publish_to_task: Option<Arc<AtomicBool>>,
    first_fault: Option<
        Arc<Mutex<Option<crate::core::minecraft::diagnostics::CompatibilityFault>>>,
    >,
) -> Result<tokio::task::JoinHandle<()>, String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    crate::tasks::runtime::spawn_io(async move {
        // read_until() can allocate without limit when a buggy runner prints
        // an unterminated line. Use fixed-size reads and bounded line storage.
        const MAX_RUNNER_LINE: usize = 4096;
        let mut reader = BufReader::new(reader);
        let mut chunk = [0u8; 8192];
        let mut line_bytes = Vec::with_capacity(MAX_RUNNER_LINE);
        let record = |bytes: &[u8]| {
            let line = String::from_utf8_lossy(bytes);
            let prefix = match output_stream {
                CommandOutputStream::Stdout => "runner",
                CommandOutputStream::Stderr => "runner stderr",
            };
            if let Some(kind) =
                crate::core::minecraft::diagnostics::classify_compatibility_output(&line)
                && let Some(first_fault) = &first_fault
            {
                let mut found = first_fault
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if found.is_none_or(|previous| {
                    kind.diagnostic_priority() > previous.diagnostic_priority()
                }) {
                    *found = Some(kind);
                }
            }
            let displayed = normalize_runner_output_line(&line)
                .trim_end_matches('\r')
                .to_string();
            let log_line = format!("{prefix}: {displayed}");
            if publish_to_task
                .as_ref()
                .is_none_or(|publish| publish.load(Ordering::Acquire))
            {
                append_task_log(&task_id, log_line.clone());
            } else if output_stream == CommandOutputStream::Stderr {
                debug!(task_id, line=%displayed, "compatibility runner stderr");
            }
            if let Some(failure) = classify_runner_failure(&line)
                && let Some(sender) = failure_sender.as_ref()
                && let Err(error) = sender.send(failure)
            {
                debug!(task_id, %error, "runner failure receiver already closed");
            }
            let mut output = recent_output
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if output.len() >= RECENT_RUNNER_OUTPUT_LIMIT {
                output.pop_front();
            }
            output.push_back(log_line);
        };
        loop {
            match tokio::io::AsyncReadExt::read(&mut reader, &mut chunk).await {
                Ok(0) => {
                    if !line_bytes.is_empty() {
                        record(&line_bytes);
                    }
                    break;
                }
                Ok(size) => {
                    for &byte in &chunk[..size] {
                        if byte == b'\n' {
                            record(&line_bytes);
                            line_bytes.clear();
                        } else if line_bytes.len() < MAX_RUNNER_LINE {
                            line_bytes.push(byte);
                        }
                    }
                }
                Err(error) => {
                    warn!(task_id, %error, "failed to read compatibility runner output");
                    break;
                }
            }
        }
    })
}

async fn finish_output_pumps(
    task_id: &str,
    stdout_pump: Option<tokio::task::JoinHandle<()>>,
    stderr_pump: Option<tokio::task::JoinHandle<()>>,
) {
    let drain = async {
        if let Some(stdout_pump) = stdout_pump
            && let Err(error) = stdout_pump.await
        {
            warn!(task_id, %error, "runner stdout pump failed");
        }
        if let Some(stderr_pump) = stderr_pump
            && let Err(error) = stderr_pump.await
        {
            warn!(task_id, %error, "runner stderr pump failed");
        }
    };
    if tokio::time::timeout(Duration::from_secs(2), drain)
        .await
        .is_err()
    {
        warn!(
            task_id,
            "timed out while draining compatibility runner output"
        );
    }
}

fn normalize_runner_output_line(line: &str) -> &str {
    if line.contains("Skipping fix execution. We are probably running a unit test.") {
        "ProtonFixes: 外部启动器模式，跳过游戏专用 fixes"
    } else {
        line
    }
}

fn classify_runner_failure(line: &str) -> Option<String> {
    if line.contains("unimplemented function combase.dll.RoOriginateErrorW") {
        return Some(
            "当前 Proton-GDK 的 combase.dll 没有实现 RoOriginateErrorW，无法启动该 Minecraft 版本。请在 Proton-GDK 设置中安装并选择支持登录的 RoundMCDev 版本"
                .to_string(),
        );
    }
    if line.contains("/lib/ld-linux.so.2: could not open") {
        return Some(
            "Proton-GDK 无法启动兼容载入器：当前 runner 试图使用缺失的 /lib/ld-linux.so.2。BMCBL 已尝试切换到 Proton-GDK 自带的 WoW64 runner；如仍出现此错误，请重新安装或更换 Proton-GDK 版本"
                .to_string(),
        );
    }
    if line.contains("FileNotFoundError:") && line.contains("files/bin/wine") {
        return Some(
            "Proton-GDK 的默认 Wine 载入器无法执行。BMCBL 已尝试切换到 Proton-GDK 自带的 WoW64 runner；如仍失败，请重新安装或更换 Proton-GDK 版本"
                .to_string(),
        );
    }
    None
}

fn recent_runner_output(output: &Arc<Mutex<VecDeque<String>>>) -> String {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

fn spawn_process_monitor(
    task_id: String,
    crash_report: crate::core::minecraft::diagnostics::GameSessionReport,
    mut child: tokio::process::Child,
    stdout_pump: Option<tokio::task::JoinHandle<()>>,
    stderr_pump: Option<tokio::task::JoinHandle<()>>,
    recent_output: Arc<Mutex<VecDeque<String>>>,
    first_fault: Arc<Mutex<Option<crate::core::minecraft::diagnostics::CompatibilityFault>>>,
    launch_auth: Option<crate::core::bedrock_auth::PreparedLaunchAuth>,
    mut session: Option<crate::core::version::game_info::GameSession>,
) {
    let task_id_for_monitor = task_id.clone();
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        // Keep the credential pipe read end and one-shot socket listener alive
        // for the game lifetime. Dropping PreparedLaunchAuth right after spawn
        // closes the launcher's read end while the runner still writes stderr,
        // causing an early SIGPIPE/EPIPE exit before BLoader can connect.
        let _launch_auth = launch_auth;
        let task_id = task_id_for_monitor;
        let mut checkpoint = tokio::time::interval(Duration::from_secs(5 * 60));
        checkpoint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        checkpoint.tick().await;
        let process_status = loop {
            tokio::select! {
                status = child.wait() => break status,
                _ = checkpoint.tick() => {
                    if let Some(session) = session.as_mut()
                        && let Err(error) = session.checkpoint().await
                    {
                        append_task_log(&task_id, format!("定时保存游戏时间失败：{error}"));
                    }
                }
            }
        };
        // Always drain bounded stdout/stderr, including error exits.
        finish_output_pumps(&task_id, stdout_pump, stderr_pump).await;
        use std::os::unix::process::ExitStatusExt as _;
        let mut crash_report = crash_report;
        crash_report.exit_signal = process_status
            .as_ref()
            .ok()
            .and_then(|status| status.signal());
        crash_report.compatibility_fault = *first_fault
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result_for_report = process_status
            .as_ref()
            .map(|status| {
                status.code().map_or_else(
                    || {
                        status
                            .signal()
                            .map_or(u32::MAX, |signal| 128 + signal as u32)
                    },
                    |code| code as u32,
                )
            })
            .map_err(ToString::to_string);
        // File writes and log redaction must not block the I/O runtime while
        // waiting for the final stdout/stderr pumps and game-time checkpoint.
        let output = recent_runner_output(&recent_output);
        match crate::tasks::runtime::blocking::run_io(move || {
            crash_report.finish_compatibility(result_for_report, &output, false)
        })
        .await
        {
            Ok(completed) if completed.kind.is_abnormal() => {
                append_task_log(&task_id, completed.summary.clone());
            }
            Ok(_) => {}
            Err(error) => {
                warn!(task_id, %error, "failed to persist Linux game diagnostics");
            }
        }
        match process_status {
            Ok(status) => {
                if !status.success() {
                    let output = recent_runner_output(&recent_output);
                    warn!(
                        task_id,
                        %status,
                        recent_output = %output,
                        "compatibility runner exited with failure after successful launch"
                    );
                } else {
                    info!(task_id, %status, "compatibility runner exited");
                }
            }
            Err(error) => {
                warn!(task_id, %error, "failed to wait for compatibility runner process");
            }
        };
        if let Some(session) = session
            && let Err(error) = session.finish().await
        {
            append_task_log(&task_id, format!("保存游戏时间失败：{error}"));
        }
    }) {
        warn!(task_id, %error, "failed to schedule compatibility process monitor");
    }
}

#[cfg(test)]
mod tests;
