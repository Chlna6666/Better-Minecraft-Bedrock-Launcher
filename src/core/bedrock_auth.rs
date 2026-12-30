mod managed;
pub(crate) mod world_launch;

#[cfg(target_os = "linux")]
pub(crate) use managed::PreparedLaunchAuth;
#[cfg(target_os = "windows")]
pub(crate) use managed::PreparedLaunchAuth;
pub(crate) use managed::{AuthPhase, AuthSnapshot, XboxProfile};

use once_cell::sync::Lazy;
#[cfg(target_os = "windows")]
use std::io::Cursor;
#[cfg(target_os = "windows")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Instant;
use tokio::sync::watch;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::WatchStream;

pub(crate) const SYSTEM_LOCAL_ACCOUNT_ID: &str = "local-system-xbox-user";
const SELECTION_AUTO: u8 = 0;
const SELECTION_MANAGED: u8 = 1;
const SELECTION_SYSTEM: u8 = 2;

static EVENT_BRIDGE_STARTED: AtomicBool = AtomicBool::new(false);
static LOCAL_PROBE_STARTED: AtomicBool = AtomicBool::new(false);
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static SELECTION: AtomicU8 = AtomicU8::new(SELECTION_AUTO);
static PENDING_MANAGED_SWITCH: Mutex<Option<String>> = Mutex::new(None);
static AUTH_STATE: Lazy<(watch::Sender<AuthSnapshot>, watch::Receiver<AuthSnapshot>)> =
    Lazy::new(|| watch::channel(managed::AuthSnapshot::signed_out()));

#[derive(Clone, Debug)]
struct LocalAccountState {
    profile: XboxProfile,
    xbox_id: Option<u64>,
    signed_in: bool,
    verifying: bool,
    cached_identity: bool,
    detail: String,
}

impl LocalAccountState {
    fn checking() -> Self {
        Self {
            profile: XboxProfile {
                xuid: SYSTEM_LOCAL_ACCOUNT_ID.to_string(),
                gamertag: "正在检测".to_string(),
                display_name: "系统本地账号".to_string(),
                gamerscore: None,
                avatar_url: None,
            },
            xbox_id: None,
            signed_in: false,
            verifying: true,
            cached_identity: false,
            detail: "正在读取 Windows 系统 Xbox 用户".to_string(),
        }
    }

    fn signed_out(detail: impl Into<String>) -> Self {
        Self {
            profile: XboxProfile {
                xuid: SYSTEM_LOCAL_ACCOUNT_ID.to_string(),
                gamertag: "未登录".to_string(),
                display_name: "系统本地账号".to_string(),
                gamerscore: None,
                avatar_url: None,
            },
            xbox_id: None,
            signed_in: false,
            verifying: false,
            cached_identity: false,
            detail: detail.into(),
        }
    }

    #[cfg(target_os = "windows")]
    fn signed_in(xuid: u64, gamertag: String, avatar_path: Option<PathBuf>) -> Self {
        Self {
            profile: XboxProfile {
                xuid: SYSTEM_LOCAL_ACCOUNT_ID.to_string(),
                display_name: format!("{gamertag} · 系统本地"),
                gamertag,
                gamerscore: None,
                avatar_url: avatar_path.map(|path| path.to_string_lossy().into_owned()),
            },
            xbox_id: (xuid != 0).then_some(xuid),
            signed_in: true,
            verifying: false,
            cached_identity: false,
            detail: "Windows 系统 Xbox 用户已登录".to_string(),
        }
    }
}

static LOCAL_ACCOUNT: Lazy<Mutex<LocalAccountState>> =
    Lazy::new(|| Mutex::new(LocalAccountState::checking()));

pub(crate) fn event_stream() -> WatchStream<AuthSnapshot> {
    WatchStream::new(AUTH_STATE.1.clone())
}

/// 只调度后台任务并立即返回，不在启动线程执行任何凭证、Gaming Runtime 或图片操作。
pub(crate) fn initialize() {
    if INITIALIZED.swap(true, Ordering::AcqRel) {
        return;
    }

    let started = Instant::now();
    load_selection_mode();
    start_managed_event_bridge();

    // 任务 A：Windows 系统本地 Xbox 用户。独立 Tokio 任务与 blocking worker。
    #[cfg(target_os = "windows")]
    start_local_user_probe();

    // 任务 B：BMCBL 托管多账号恢复。内部自行调度异步网络与阻塞凭证读取。
    managed::initialize();

    tracing::debug!(
        elapsed_us = started.elapsed().as_micros(),
        "Xbox 本地用户与托管多账号并行预加载任务已调度"
    );
}

pub(crate) fn start_login() -> Result<(), String> {
    initialize();
    select_managed_account();
    managed::start_login()
}

pub(crate) fn cancel_login() {
    let mut pending = PENDING_MANAGED_SWITCH.lock().unwrap_or_else(|error| error.into_inner());
    *pending = None;
    managed::cancel_login();
}

pub(crate) fn managed_game_running() -> bool {
    #[cfg(target_os = "windows")]
    return crate::core::inject::runtime::managed_game().is_some();
    #[cfg(not(target_os = "windows"))]
    false
}

pub(crate) fn switch_account(account_id: String) -> Result<(), String> {
    initialize();
    let mut pending = PENDING_MANAGED_SWITCH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if is_system_local_account(&account_id) {
        *pending = None;
        SELECTION.store(SELECTION_SYSTEM, Ordering::Release);
        persist_selection_mode(true);
    } else {
        match managed::account_readiness(&account_id) {
            managed::AccountReadiness::Ready if !managed_game_running() => {
                *pending = None;
                select_managed_account();
            }
            managed::AccountReadiness::Verifying => *pending = Some(account_id),
            managed::AccountReadiness::Ready | managed::AccountReadiness::Cold => {
                // The bridge commits the provider only when this XUID has
                // been validated. Keep displaying the current account meanwhile.
                managed::switch_account(account_id.clone())?;
                *pending = Some(account_id);
            }
        }
    }
    drop(pending);
    publish_managed_event(managed::current_snapshot());
    Ok(())
}

pub(crate) fn remove_account(account_id: String) -> Result<(), String> {
    if is_system_local_account(&account_id) {
        return Err("系统本地 Xbox 账号由 Windows 管理，不能从 BMCBL 删除".to_string());
    }
    managed::remove_account(account_id)
}

#[cfg(target_os = "linux")]
pub(crate) async fn prepare_launch() -> Result<Option<PreparedLaunchAuth>, String> {
    initialize();
    managed::prepare_account_launch(managed::SessionAccount::Default(None)).await
}

#[cfg(target_os = "windows")]
pub(crate) async fn prepare_launch_windows() -> Result<Option<PreparedLaunchAuth>, String> {
    initialize();
    let selected = windows_launch_account()?;
    if selected.as_deref() == Some(SYSTEM_LOCAL_ACCOUNT_ID) {
        let local = local_account_snapshot();
        tracing::info!(
            xbox_gamertag = %local.profile.gamertag,
            system_signed_in = local.signed_in,
            "当前选择系统本地 Xbox 账号；跳过 BMCBL 预认证与安全管道，游戏使用微软官方 XUser 登录"
        );
        return Ok(None);
    }
    let auth = managed::prepare_account_launch(managed::SessionAccount::Default(selected.as_deref())).await?;
    let current = windows_launch_account()?;
    if current.as_deref() != auth.as_ref().map(|auth| auth.xuid.as_str()) {
        return Err("启动期间 Xbox 账号已更改，请重新启动游戏".into());
    }
    Ok(auth)
}

#[cfg(target_os = "windows")]
fn windows_launch_account() -> Result<Option<String>, String> {
    let pending = PENDING_MANAGED_SWITCH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let snapshot = managed::current_snapshot();
    launch_account(&snapshot, pending.is_some(), system_account_is_selected(&snapshot))
}

#[cfg(target_os = "windows")]
fn launch_account(
    snapshot: &AuthSnapshot,
    switching: bool,
    system: bool,
) -> Result<Option<String>, String> {
    if switching || (!system && snapshot.phase == AuthPhase::SwitchingAccount) {
        return Err("Xbox 账号正在切换，请等待验证完成后再启动游戏".into());
    }
    if system {
        return Ok(Some(SYSTEM_LOCAL_ACCOUNT_ID.into()));
    }

    Ok(snapshot.active_account_id.clone())
}

pub(crate) fn is_system_local_account(account_id: &str) -> bool {
    account_id == SYSTEM_LOCAL_ACCOUNT_ID
}

fn start_managed_event_bridge() {
    if EVENT_BRIDGE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut events = managed::event_stream();
    let result = crate::tasks::runtime::spawn_io(async move {
        while let Some(snapshot) = events.next().await {
            publish_managed_event(snapshot);
        }
    });
    if let Err(error) = result {
        EVENT_BRIDGE_STARTED.store(false, Ordering::Release);
        tracing::warn!(%error, "无法启动 Xbox 托管账号状态桥接");
    }
}

fn publish_managed_event(snapshot: AuthSnapshot) {
    let mut pending = PENDING_MANAGED_SWITCH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // The event receiver and direct click-path publication can interleave.
    // Do not let an older queued state overwrite the current result.
    if snapshot != managed::current_snapshot() {
        return;
    }
    let switch_requested = pending.is_some();
    if let Some(requested) = pending.as_deref() {
        if snapshot.phase == AuthPhase::SignedIn
            && snapshot.active_account_id.as_deref() == Some(requested)
            && snapshot.profile.as_ref().is_some_and(|profile| profile.xuid == requested)
        {
            *pending = None;
            if SELECTION.load(Ordering::Acquire) != SELECTION_MANAGED {
                select_managed_account();
            }
        } else if matches!(snapshot.phase, AuthPhase::Error | AuthPhase::SignedOut) {
            *pending = None;
        }
    }
    publish_snapshot(snapshot, switch_requested);
}

#[cfg(target_os = "windows")]
fn start_local_user_probe() {
    if LOCAL_PROBE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let result = crate::tasks::runtime::spawn_io(async move {
        let started = Instant::now();
        if let Ok(Some(cached)) =
            crate::tasks::runtime::blocking::run_io(load_system_display_cache).await
        {
            if let Ok(mut current) = LOCAL_ACCOUNT.lock() {
                *current = cached;
            }
            publish_latest_managed();
        }
        let probe = crate::tasks::runtime::blocking::run_io(|| {
            let probe = crate::core::system_xbox_user::probe_default_user();
            match probe {
                crate::core::system_xbox_user::SystemXboxUserProbe::SignedIn(user) => {
                    let avatar_path = user
                        .gamer_picture_png
                        .as_deref()
                        .and_then(|bytes| cache_system_gamer_picture(user.xuid, bytes).ok())
                        .or_else(|| cached_system_gamer_picture(user.xuid));
                    save_system_display_cache(user.xuid, &user.gamertag);
                    LocalAccountState::signed_in(user.xuid, user.gamertag, avatar_path)
                }
                crate::core::system_xbox_user::SystemXboxUserProbe::SignedOut { hresult } => {
                    let _ = std::fs::remove_file(system_display_cache_path());
                    let detail = hresult.map_or_else(
                        || "Windows 当前没有已登录的默认 Xbox 用户".to_string(),
                        |status| {
                            format!(
                                "Windows 当前没有可静默取得的默认 Xbox 用户（HRESULT=0x{:08X}）",
                                status as u32
                            )
                        },
                    );
                    LocalAccountState::signed_out(detail)
                }
                crate::core::system_xbox_user::SystemXboxUserProbe::Unavailable { reason } => {
                    LocalAccountState::signed_out(format!("系统 Xbox 用户读取不可用：{reason}"))
                }
            }
        })
        .await;

        let local = match probe {
            Ok(local) => local,
            Err(error) => LocalAccountState::signed_out(format!("本地用户后台任务失败：{error}")),
        };
        tracing::info!(
            elapsed_ms = started.elapsed().as_millis(),
            xbox_gamertag = %local.profile.gamertag,
            system_signed_in = local.signed_in,
            detail = %local.detail,
            "Windows 系统本地 Xbox 用户异步探测完成"
        );
        if let Ok(mut current) = LOCAL_ACCOUNT.lock() {
            *current = local;
        }
        publish_latest_managed();
    });
    if let Err(error) = result {
        LOCAL_PROBE_STARTED.store(false, Ordering::Release);
        tracing::warn!(%error, "无法启动 Windows 系统 Xbox 用户探测");
    }
}

#[cfg(target_os = "windows")]
fn publish_latest_managed() {
    let pending = PENDING_MANAGED_SWITCH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    publish_snapshot(managed::current_snapshot(), pending.is_some());
}

/// Profile matching must use the real Xbox ID, not the synthetic ID that
/// selects the Windows-managed login provider in account management.
pub(crate) fn system_player_identity() -> Option<(u64, String)> {
    let local = LOCAL_ACCOUNT.lock().ok()?;
    Some((local.xbox_id?, local.profile.gamertag.clone()))
}

pub(crate) fn local_account_identity_pending() -> bool {
    #[cfg(target_os = "windows")]
    {
        let local = local_account_snapshot();
        LOCAL_PROBE_STARTED.load(Ordering::Acquire) && local.verifying && local.xbox_id.is_none()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

fn local_account_snapshot() -> LocalAccountState {
    LOCAL_ACCOUNT
        .lock()
        .map(|account| account.clone())
        .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
}

fn publish_snapshot(snapshot: AuthSnapshot, #[allow(unused_variables)] switching: bool) {
    #[cfg(target_os = "windows")]
    let snapshot = {
        let local = local_account_snapshot();
        // A cached system identity can fill the UI during startup only. Launch
        // decisions still require the live probe or explicit provider choice.
        let select_system = system_account_is_selected_for_mode(
            &snapshot,
            SELECTION.load(Ordering::Acquire),
            local.signed_in || local.cached_identity,
        );
        let phase = snapshot.phase;
        let error = snapshot.error.clone();
        let mut snapshot = merge_local_account_snapshot(snapshot, select_system, &local);
        if select_system && switching {
            if phase == AuthPhase::Error {
                snapshot.phase = phase;
                snapshot.error = error;
            } else if matches!(phase, AuthPhase::Restoring | AuthPhase::AuthenticatingXbox | AuthPhase::SwitchingAccount) {
                snapshot.phase = AuthPhase::SwitchingAccount;
            }
        }
        snapshot
    };
    AUTH_STATE.0.send_replace(snapshot);
}

// Local account selection is an explicit user preference, not a probe result.
// Never let an in-flight managed authentication overwrite the selected identity
// or reuse its avatar while Windows is still discovering the local gamer picture.
#[cfg(any(target_os = "windows", test))]
fn merge_local_account_snapshot(
    mut snapshot: AuthSnapshot,
    selected: bool,
    local: &LocalAccountState,
) -> AuthSnapshot {
    snapshot
        .accounts
        .retain(|profile| !is_system_local_account(&profile.xuid));
    snapshot.accounts.insert(0, local.profile.clone());

    if selected {
        snapshot.profile = Some(local.profile.clone());
        snapshot.active_account_id = Some(SYSTEM_LOCAL_ACCOUNT_ID.to_string());
        snapshot.phase = if local.verifying && local.cached_identity {
            AuthPhase::Restoring
        } else if local.signed_in {
            AuthPhase::SignedIn
        } else {
            AuthPhase::SignedOut
        };
        snapshot.user_code = None;
        snapshot.verification_url = None;
        snapshot.error = None;
    }
    snapshot
}

fn system_account_is_selected(snapshot: &AuthSnapshot) -> bool {
    system_account_is_selected_for_mode(
        snapshot,
        SELECTION.load(Ordering::Acquire),
        system_account_is_available(),
    )
}

fn system_account_is_selected_for_mode(
    snapshot: &AuthSnapshot,
    selection: u8,
    system_available: bool,
) -> bool {
    match selection {
        SELECTION_SYSTEM => true,
        SELECTION_MANAGED => false,
        _ => {
            system_available
                && snapshot.phase == AuthPhase::SignedOut
                && snapshot.profile.is_none()
                && snapshot.active_account_id.is_none()
                && snapshot
                    .accounts
                    .iter()
                    .all(|profile| is_system_local_account(&profile.xuid))
        }
    }
}

fn system_account_is_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        local_account_snapshot().signed_in
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

fn select_managed_account() {
    SELECTION.store(SELECTION_MANAGED, Ordering::Release);
    persist_selection_mode(false);
}

fn legacy_account_mode_path() -> PathBuf {
    crate::utils::file_ops::config_dir().join("xbox-account-mode")
}

fn load_selection_mode() {
    let provider = crate::config::settings::read()
        .map(|config| config.login.provider)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "无法读取登录配置，使用自动账号选择");
            crate::config::settings::LoginProvider::Auto
        });

    let selection = match provider {
        crate::config::settings::LoginProvider::BedrockAuth => SELECTION_MANAGED,
        crate::config::settings::LoginProvider::System if cfg!(target_os = "windows") => {
            SELECTION_SYSTEM
        }
        crate::config::settings::LoginProvider::Auto
        | crate::config::settings::LoginProvider::System => SELECTION_AUTO,
    };
    SELECTION.store(selection, Ordering::Release);

    #[cfg(target_os = "windows")]
    if matches!(provider, crate::config::settings::LoginProvider::Auto)
        && std::fs::read_to_string(legacy_account_mode_path())
            .is_ok_and(|mode| mode.trim().eq_ignore_ascii_case("system"))
    {
        if let Err(error) = crate::config::settings::update(|config| {
            config.login.provider = crate::config::settings::LoginProvider::System;
        }) {
            tracing::warn!(%error, "无法迁移旧 Xbox 账号选择配置");
        } else {
            crate::config::settings::flush_now();
            SELECTION.store(SELECTION_SYSTEM, Ordering::Release);
            remove_legacy_account_mode();
        }
    }
}

fn persist_selection_mode(system: bool) {
    let provider = if system {
        crate::config::settings::LoginProvider::System
    } else {
        crate::config::settings::LoginProvider::BedrockAuth
    };
    if let Err(error) = crate::config::settings::update(|config| {
        config.login.provider = provider;
    }) {
        tracing::warn!(%error, "无法保存登录来源配置");
    }
}

fn remove_legacy_account_mode() {
    if let Err(error) = std::fs::remove_file(legacy_account_mode_path())
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::debug!(%error, "无法清理旧 Xbox 账号选择配置");
    }
}

#[cfg(target_os = "windows")]
#[derive(serde::Serialize, serde::Deserialize)]
struct SystemDisplayCache {
    xuid: u64,
    gamertag: String,
}

#[cfg(target_os = "windows")]
fn system_display_cache_path() -> PathBuf {
    crate::utils::file_ops::cache_subdir("xbox").join("system-display.json")
}

#[cfg(target_os = "windows")]
fn load_system_display_cache() -> Option<LocalAccountState> {
    use std::io::Read as _;
    let file = std::fs::File::open(system_display_cache_path()).ok()?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let saved: SystemDisplayCache = serde_json::from_slice(&bytes).ok()?;
    if saved.xuid == 0 || saved.gamertag.trim().is_empty() || saved.gamertag.len() > 64 {
        return None;
    }
    let mut local =
        LocalAccountState::signed_in(saved.xuid, saved.gamertag, cached_system_gamer_picture(saved.xuid));
    local.signed_in = false;
    local.verifying = true;
    local.cached_identity = true;
    local.detail = "正在验证 Windows 系统 Xbox 用户".into();
    Some(local)
}

#[cfg(target_os = "windows")]
fn save_system_display_cache(xuid: u64, gamertag: &str) {
    let data = SystemDisplayCache {
        xuid,
        gamertag: gamertag.to_owned(),
    };
    let result = (|| -> anyhow::Result<()> {
        let destination = system_display_cache_path();
        let parent = destination
            .parent()
            .expect("system account cache directory");
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file_mut(), &data)?;
        file.persist(destination)?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::debug!(%error, "could not persist the local Xbox display cache");
    }
}

#[cfg(target_os = "windows")]
fn cache_system_gamer_picture(xuid: u64, source: &[u8]) -> Result<PathBuf, String> {
    if source.is_empty() || source.len() > 8 * 1024 * 1024 {
        return Err("系统 Xbox 头像为空或超过大小限制".to_string());
    }
    let decoded = image::load_from_memory(source)
        .map_err(|error| format!("解码系统 Xbox 头像失败：{error}"))?;
    let normalized = decoded.thumbnail(256, 256);
    let mut png = Vec::new();
    normalized
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| format!("编码系统 Xbox 头像失败：{error}"))?;

    use sha2::{Digest as _, Sha256};
    let digest = hex::encode(Sha256::digest(&png));
    let file_name = format!("{xuid}-{}.png", &digest[..16]);
    let cache_dir = crate::utils::file_ops::cache_subdir("xbox/avatars");
    std::fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("创建系统 Xbox 头像缓存目录失败：{error}"))?;
    let final_path = cache_dir.join(&file_name);
    if !final_path.is_file() {
        let temporary = cache_dir.join(format!(
            ".{file_name}.{}.tmp",
            uuid::Uuid::new_v4().as_simple()
        ));
        std::fs::write(&temporary, &png)
            .map_err(|error| format!("写入系统 Xbox 头像临时文件失败：{error}"))?;
        if let Err(error) = std::fs::rename(&temporary, &final_path) {
            let _ = std::fs::remove_file(&temporary);
            if !final_path.is_file() {
                return Err(format!("提交系统 Xbox 头像缓存失败：{error}"));
            }
        }
    }

    let pointer = cache_dir.join(format!("{xuid}.current"));
    let pointer_tmp = cache_dir.join(format!(
        ".{xuid}.{}.current.tmp",
        uuid::Uuid::new_v4().as_simple()
    ));
    std::fs::write(&pointer_tmp, format!("{file_name}\n"))
        .map_err(|error| format!("写入系统 Xbox 头像索引失败：{error}"))?;
    if pointer.exists() {
        let _ = std::fs::remove_file(&pointer);
    }
    std::fs::rename(&pointer_tmp, &pointer).map_err(|error| {
        let _ = std::fs::remove_file(&pointer_tmp);
        format!("提交系统 Xbox 头像索引失败：{error}")
    })?;
    Ok(final_path)
}

#[cfg(target_os = "windows")]
fn cached_system_gamer_picture(xuid: u64) -> Option<PathBuf> {
    let cache_dir = crate::utils::file_ops::cache_subdir("xbox/avatars");
    let name = std::fs::read_to_string(cache_dir.join(format!("{xuid}.current"))).ok()?;
    let name = name.trim();
    let expected_prefix = format!("{xuid}-");
    if name.is_empty()
        || !name.starts_with(&expected_prefix)
        || !name.ends_with(".png")
        || Path::new(name).components().count() != 1
    {
        return None;
    }
    let path = cache_dir.join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn launch_does_not_use_previous_account_during_switch() {
        let mut snapshot = AuthSnapshot::signed_out();
        snapshot.active_account_id = Some("123".into());
        assert!(launch_account(&snapshot, true, true).is_err());
        assert!(launch_account(&snapshot, true, false).is_err());
        snapshot.phase = AuthPhase::SwitchingAccount;
        assert!(launch_account(&snapshot, false, false).is_err());
        assert_eq!(
            launch_account(&snapshot, false, true).unwrap().as_deref(),
            Some(SYSTEM_LOCAL_ACCOUNT_ID)
        );
        snapshot.phase = AuthPhase::SignedIn;
        snapshot.active_account_id = Some("456".into());
        assert_eq!(launch_account(&snapshot, false, false).unwrap().as_deref(), Some("456"));
    }

    #[test]
    fn local_account_id_is_reserved() {
        assert!(is_system_local_account(SYSTEM_LOCAL_ACCOUNT_ID));
        assert!(!is_system_local_account("123456789"));
    }

    #[test]
    fn explicit_local_selection_survives_an_inflight_managed_login() {
        let mut snapshot = managed::AuthSnapshot::signed_out();
        snapshot.phase = AuthPhase::AuthenticatingXbox;
        snapshot.active_account_id = Some("123456".to_owned());
        snapshot.profile = Some(XboxProfile {
            xuid: "123456".to_owned(),
            gamertag: "managed".to_owned(),
            display_name: "Managed".to_owned(),
            gamerscore: None,
            avatar_url: Some("managed-avatar.png".to_owned()),
        });
        assert!(system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_SYSTEM,
            false
        ));
        assert!(!system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_MANAGED,
            true
        ));
        let local = LocalAccountState::checking();
        let merged = merge_local_account_snapshot(snapshot, true, &local);
        assert_eq!(
            merged.active_account_id.as_deref(),
            Some(SYSTEM_LOCAL_ACCOUNT_ID)
        );
        assert_eq!(
            merged.profile.as_ref().map(|profile| profile.xuid.as_str()),
            Some(SYSTEM_LOCAL_ACCOUNT_ID)
        );
        assert_eq!(merged.profile.unwrap().avatar_url, None);
        assert_eq!(merged.phase, AuthPhase::SignedOut);
    }

    #[test]
    fn selected_local_account_preserves_only_its_own_cached_avatar() {
        let mut snapshot = managed::AuthSnapshot::signed_out();
        snapshot.profile = Some(XboxProfile {
            xuid: "123456".to_owned(),
            gamertag: "managed".to_owned(),
            display_name: "Managed".to_owned(),
            gamerscore: None,
            avatar_url: Some("managed-avatar.png".to_owned()),
        });
        let mut local = LocalAccountState::checking();
        local.signed_in = true;
        local.profile.avatar_url = Some("local-avatar.png".to_owned());
        let merged = merge_local_account_snapshot(snapshot, true, &local);
        assert_eq!(merged.phase, AuthPhase::SignedIn);
        assert_eq!(
            merged.profile.and_then(|profile| profile.avatar_url),
            Some("local-avatar.png".to_owned())
        );
    }

    #[test]
    fn automatic_selection_waits_for_managed_auth_to_finish() {
        let mut snapshot = managed::AuthSnapshot::signed_out();
        snapshot.phase = AuthPhase::Restoring;
        assert!(!system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_AUTO,
            true
        ));
        snapshot.phase = AuthPhase::AuthenticatingXbox;
        assert!(!system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_AUTO,
            true
        ));
        snapshot.phase = AuthPhase::SignedOut;
        assert!(system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_AUTO,
            true
        ));
        snapshot.active_account_id = Some("123456".to_owned());
        assert!(!system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_AUTO,
            true
        ));
        snapshot.active_account_id = None;
        assert!(!system_account_is_selected_for_mode(
            &snapshot,
            SELECTION_AUTO,
            false
        ));
    }
}
