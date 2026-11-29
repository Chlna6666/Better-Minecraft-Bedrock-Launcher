use gpui::{App, AppContext, BorrowAppContext, Context, ImageSource, SharedString, Subscription};
use gpui_hooks::hooks::{UseRefHook, UseStateHook};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tracing::{debug, info, warn};

use crate::core::minecraft::paths::{BuildType, Edition, GamePathOptions, game_root};
use crate::core::version::launch_versions::{self, LaunchVersionEntry};
use crate::ui::state::i18n::I18n;
use crate::ui::state::local_versions::LocalVersionsState;
use crate::ui::views::manage::state::{ManagePageState, ManagedModLoader, ManagedVersionEntry};

static NEXT_LOCAL_VERSION_REFRESH_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalVersionsSnapshot {
    pub revision: u64,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<SharedString>,
    pub versions: Arc<[LaunchVersionEntry]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VersionRefresh {
    IfNeeded,
    Force,
}

#[derive(Debug, Eq, PartialEq)]
pub enum LaunchVersionIcon {
    Local(PathBuf),
    Embedded(&'static str),
}

impl From<LaunchVersionIcon> for ImageSource {
    fn from(value: LaunchVersionIcon) -> Self {
        match value {
            LaunchVersionIcon::Local(path) => Self::from(path),
            LaunchVersionIcon::Embedded(path) => Self::from(path),
        }
    }
}

pub fn icon(custom_icon_path: Option<&str>, name: &str) -> LaunchVersionIcon {
    if let Some(custom_icon_path) = custom_icon_path {
        return LaunchVersionIcon::Local(PathBuf::from(custom_icon_path));
    }

    LaunchVersionIcon::Embedded(if name.contains("EducationPreview") {
        "images/minecraft/EducationEditionPreview.png"
    } else if name.contains("Education") {
        "images/minecraft/EducationEdition.png"
    } else if name.contains("Preview") || name.contains("Beta") {
        "images/minecraft/Preview.png"
    } else {
        "images/minecraft/Release.png"
    })
}

pub fn game_info_summary(
    info: &crate::core::version::game_info::GameInfo,
    _i18n: &I18n,
) -> SharedString {
    let duration = if info.total_play_time >= 3_600 {
        let hours = format!("{:.1}", info.total_play_time as f64 / 3_600.0);
        t!("game_info.hours", hours = &hours)
    } else {
        let minutes = (info.total_play_time / 60).to_string();
        t!("game_info.minutes", minutes = &minutes)
    };
    let sessions = info.total_sessions.to_string();
    t!(
        "game_info.summary",
        sessions = &sessions,
        duration = &duration
    )
}

pub fn snapshot(cx: &App) -> LocalVersionsSnapshot {
    cx.read_global(|state: &LocalVersionsState, _cx| LocalVersionsSnapshot {
        revision: state.snapshot_revision,
        loaded: state.loaded,
        loading: state.loading,
        error: state.error.clone(),
        versions: state.versions.clone(),
    })
}

fn managed_versions_from_snapshot(state: &LocalVersionsSnapshot) -> Vec<ManagedVersionEntry> {
    state
        .versions
        .iter()
        .map(|version| ManagedVersionEntry {
            folder: SharedString::from(version.folder.clone()),
            name: SharedString::from(version.name.clone()),
            version: SharedString::from(version.version.clone()),
            manifest_version: SharedString::from(version.manifest_version.clone()),
            path: SharedString::from(version.path.clone()),
            kind: SharedString::from(version.kind.clone()),
            icon_path: version
                .custom_icon_path
                .as_ref()
                .map(|icon_path| SharedString::from(icon_path.clone())),
            mod_loaders: Arc::from(
                version
                    .mod_loaders
                    .iter()
                    .map(|loader| ManagedModLoader {
                        id: SharedString::from(loader.id.clone()),
                        name: SharedString::from(loader.name.clone()),
                        version: SharedString::from(loader.version.clone()),
                    })
                    .collect::<Vec<_>>(),
            ),
            game_info: version.game_info.clone(),
        })
        .collect()
}

fn local_versions_snapshot_changed(
    previous: &LocalVersionsSnapshot,
    current: &LocalVersionsSnapshot,
) -> bool {
    // versions 只随 revision 递增而变化，比较 revision 即可避免逐元素深比较。
    previous.revision != current.revision
        || previous.loaded != current.loaded
        || previous.loading != current.loading
        || previous.error != current.error
}

pub fn use_versions<Hooks, View>(hooks: &Hooks, cx: &mut Context<View>) -> LocalVersionsSnapshot
where
    Hooks: UseStateHook + UseRefHook,
    View: 'static,
{
    let snapshot_state = hooks.use_state(|| snapshot(cx));
    let subscription = hooks.use_ref(|| None::<Subscription>);

    if subscription.borrow().is_none() {
        let snapshot_state = snapshot_state.clone();
        let observer = cx.observe_global::<LocalVersionsState>(move |_, cx| {
            let current = snapshot(cx);
            if snapshot_state.with(|value| local_versions_snapshot_changed(value, &current)) {
                snapshot_state.set(current);
                cx.notify();
            }
        });
        *subscription.borrow_mut() = Some(observer);
    }

    let current = snapshot(cx);
    if snapshot_state.with(|value| local_versions_snapshot_changed(value, &current)) {
        snapshot_state.set(current.clone());
    }

    if !current.loaded && !current.loading && current.versions.is_empty() {
        ensure_loaded(VersionRefresh::IfNeeded, cx);
    }

    current
}

fn sync_manage_page_state(cx: &mut App) {
    let snapshot = snapshot(cx);
    let already_synced = cx.read_global(|state: &ManagePageState, _cx| {
        state.versions_revision == snapshot.revision
            && state.loaded == snapshot.loaded
            && state.loading == snapshot.loading
            && state.error == snapshot.error
    });
    if already_synced {
        return;
    }

    cx.update_global(|state: &mut ManagePageState, _cx| {
        state.versions_revision = snapshot.revision;
        state.loaded = snapshot.loaded;
        state.loading = snapshot.loading;
        state.error = snapshot.error.clone();
        // Reuse the already-converted list for cache-prime/loading revisions.
        if !Arc::ptr_eq(&state.versions_source, &snapshot.versions) {
            state.versions = Arc::from(managed_versions_from_snapshot(&snapshot));
            state.versions_source = snapshot.versions.clone();
        }

        if let Some(selected) = state.selected_folder.clone() {
            let exists = state
                .versions
                .iter()
                .any(|version| version.folder == selected);
            if !exists {
                state.selected_folder =
                    state.versions.first().map(|version| version.folder.clone());
            }
        } else {
            state.selected_folder = state.versions.first().map(|version| version.folder.clone());
        }
    });
}

pub fn seed(versions: &[LaunchVersionEntry], cx: &mut App) {
    if cx.read_global(|state: &LocalVersionsState, _| {
        state.loaded || state.loading || !state.versions.is_empty()
    }) {
        return;
    }

    let mut sorted = versions.to_vec();
    launch_versions::sort(&mut sorted);
    let versions: Arc<[LaunchVersionEntry]> = Arc::from(sorted);
    let catalog_generation = crate::core::version::catalog_events::local_version_generation();

    let versions_for_cache = versions.clone();
    let prime_generation = NEXT_LOCAL_VERSION_REFRESH_ID.fetch_add(1, Ordering::Relaxed);
    crate::ui::views::manage::snapshots::prewarm(
        versions.clone(),
        cx.global::<I18n>().locale().code().to_string(),
    );
    cx.update_global(|state: &mut LocalVersionsState, _cx| {
        if state.loaded || state.loading || !state.versions.is_empty() {
            return;
        }
        state.versions = versions;
        state.catalog_generation = catalog_generation;
        state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
        state.loaded = true;
        state.loading = false;
        state.error = None;
    });
    sync_manage_page_state(cx);

    let cache_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::runtime::blocking::run_io(move || {
            prime_version_runtime_cache(&versions_for_cache, prime_generation);
        })
        .await
        .map_err(anyhow::Error::msg)?;
        Ok::<(), anyhow::Error>(())
    });
    cx.spawn(async move |cx| {
        if let Err(error) = cache_task.await {
            warn!(
                ?error,
                "prefetched local-version isolation cache prime failed"
            );
            return Ok::<(), anyhow::Error>(());
        }
        cx.update_global(|state: &mut LocalVersionsState, _cx| {
            state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
        })?;
        cx.update(sync_manage_page_state)?;
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}

pub fn remove(folder_name: &str, cx: &mut App) {
    let folder_name = folder_name.to_string();

    cx.update_global(|state: &mut LocalVersionsState, _cx| {
        let mut versions = state
            .versions
            .iter()
            .filter(|version| version.folder.as_ref() != folder_name)
            .cloned()
            .collect::<Vec<_>>();
        launch_versions::sort(&mut versions);
        state.versions = Arc::from(versions);
        state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
        state.loaded = true;
        state.loading = false;
        state.error = None;
    });

    sync_manage_page_state(cx);
}

fn request_local_versions_refresh(
    state: &mut LocalVersionsState,
    force_refresh: bool,
    catalog_generation: u64,
) -> bool {
    let force_refresh = force_refresh || state.catalog_generation < catalog_generation;
    if state.loading {
        if force_refresh {
            state.refresh_pending = true;
        }
        return false;
    }
    if state.loaded && !force_refresh {
        return false;
    }

    state.loading = true;
    state.loading_force_refresh = force_refresh;
    state.error = None;
    true
}

fn take_pending_local_versions_refresh(state: &mut LocalVersionsState) -> bool {
    std::mem::take(&mut state.refresh_pending)
}

pub fn ensure_loaded(refresh: VersionRefresh, cx: &mut App) {
    let force_refresh = refresh == VersionRefresh::Force;
    let catalog_generation = crate::core::version::catalog_events::local_version_generation();
    let (skip_without_mutation, initial_load) =
        cx.read_global(|state: &LocalVersionsState, _cx| {
            let effective_force = force_refresh || state.catalog_generation < catalog_generation;
            (
                !effective_force && (state.loading || state.loaded),
                !state.loaded,
            )
        });
    if skip_without_mutation {
        return;
    }

    let should_spawn = cx.update_global(|state: &mut LocalVersionsState, _cx| {
        request_local_versions_refresh(state, force_refresh, catalog_generation)
    });
    if !should_spawn {
        return;
    }

    let refresh_id = NEXT_LOCAL_VERSION_REFRESH_ID.fetch_add(1, Ordering::Relaxed);
    let started_at = Instant::now();
    info!(
        refresh_id,
        force_refresh, catalog_generation, "local version refresh started"
    );
    sync_manage_page_state(cx);
    let locale = cx.global::<I18n>().locale().code().to_string();
    let load_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        let mut versions = crate::core::version::api::list().await?;
        launch_versions::sort(&mut versions);

        // Share one immutable parsed catalog with cache priming and GPUI.
        let versions: Arc<[LaunchVersionEntry]> = Arc::from(versions);
        let versions_for_cache = versions.clone();
        if let Err(error) = crate::tasks::runtime::blocking::run_io(move || {
            prime_version_runtime_cache(&versions_for_cache, refresh_id);
        })
        .await
        {
            warn!(%error, "local-version isolation cache prime failed");
        }

        if initial_load {
            crate::ui::views::manage::snapshots::prewarm(versions.clone(), locale);
        }

        Ok::<_, anyhow::Error>(versions)
    });
    cx.spawn(async move |cx| {
        let result = load_task.await;

        let refresh_again = match result {
            Ok(versions) => {
                let version_count = versions.len();
                match cx.update_global(|state: &mut LocalVersionsState, _cx| {
                    state.versions = versions;
                    state.catalog_generation = state.catalog_generation.max(catalog_generation);
                    state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
                    state.loaded = true;
                    state.loading = false;
                    state.loading_force_refresh = false;
                    state.error = None;
                    take_pending_local_versions_refresh(state)
                }) {
                    Ok(refresh_again) => {
                        info!(
                            refresh_id,
                            force_refresh,
                            version_count,
                            refresh_again,
                            elapsed_ms = started_at.elapsed().as_millis(),
                            "local version refresh completed"
                        );
                        refresh_again
                    }
                    Err(error) => {
                        warn!(
                            refresh_id,
                            force_refresh,
                            ?error,
                            "update local versions failed"
                        );
                        false
                    }
                }
            }
            Err(error) => {
                let error_message = error.to_string();
                match cx.update_global(|state: &mut LocalVersionsState, _cx| {
                    state.loaded = !state.versions.is_empty();
                    state.loading = false;
                    state.loading_force_refresh = false;
                    state.error = Some(SharedString::from(error_message.clone()));
                    take_pending_local_versions_refresh(state)
                }) {
                    Ok(refresh_again) => {
                        warn!(
                            refresh_id,
                            force_refresh,
                            refresh_again,
                            elapsed_ms = started_at.elapsed().as_millis(),
                            error = %error_message,
                            "local version refresh failed"
                        );
                        refresh_again
                    }
                    Err(update_error) => {
                        warn!(
                            refresh_id,
                            force_refresh,
                            ?update_error,
                            "update local versions error state failed"
                        );
                        false
                    }
                }
            }
        };

        cx.update(sync_manage_page_state)?;
        if refresh_again {
            cx.update(|cx| ensure_loaded(VersionRefresh::Force, cx))?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}

pub fn build_type(version: &LaunchVersionEntry) -> BuildType {
    if version.kind.eq_ignore_ascii_case("gdk") {
        BuildType::Gdk
    } else {
        BuildType::Uwp
    }
}

pub fn edition(version: &LaunchVersionEntry) -> Edition {
    if version.name.contains("Preview") || version.name.contains("Beta") {
        Edition::Preview
    } else {
        Edition::Release
    }
}

pub fn channel_label(_i18n: &I18n, name: &str) -> SharedString {
    if name.contains("Beta") {
        t!("common.beta")
    } else if name.contains("Preview") {
        t!("common.preview")
    } else {
        t!("common.release")
    }
}

/// Render-time local-version runtime cache.
///
/// Disk reads, JSON parsing and path joining are intentionally excluded from this path.
/// Local-version refresh primes the complete cache on the blocking I/O pool and then
/// re-publishes the version snapshot, so render/input work is one in-memory lookup.
/// Each prime carries the refresh sequence number it was built for, so a late task cannot
/// replace a newer snapshot.
static VERSION_RUNTIME_CACHE: OnceLock<Mutex<VersionRuntimeCache>> = OnceLock::new();

#[derive(Default)]
struct VersionRuntimeCache {
    generation: u64,
    entries: HashMap<Arc<str>, VersionRuntime>,
}

#[derive(Clone)]
struct VersionRuntime {
    enable_isolation: bool,
    game_root: Option<SharedString>,
}

fn version_runtime(version: &LaunchVersionEntry) -> Option<VersionRuntime> {
    let cache = VERSION_RUNTIME_CACHE.get()?;
    let cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.entries.get(version.path.as_ref()).cloned()
}

fn read_enable_isolation_from_config(config_path: &std::path::Path) -> bool {
    let content = match std::fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(_) => return false,
    };
    let value = match serde_json::from_str::<serde_json::Value>(&content) {
        Ok(value) => value,
        Err(_) => return false,
    };
    value
        .get("enable_redirection")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn version_options(version: &LaunchVersionEntry, enable_isolation: bool) -> GamePathOptions {
    GamePathOptions {
        build_type: build_type(version),
        edition: edition(version),
        version_name: version.folder.to_string(),
        enable_isolation,
        user_id: None,
        allow_shared_fallback: false,
    }
}

fn build_version_runtime(version: &LaunchVersionEntry) -> VersionRuntime {
    let config_path = std::path::Path::new(version.path.as_ref()).join("config.json");
    let enable_isolation = read_enable_isolation_from_config(&config_path);
    VersionRuntime {
        enable_isolation,
        game_root: game_root(&version_options(version, enable_isolation))
            .map(|root| SharedString::from(root.to_string_lossy().to_string())),
    }
}

/// 发布一次运行时快照。
///
/// `generation` 是本地版本刷新序号：更旧的刷新任务晚到时直接丢弃，避免覆盖新快照。
fn prime_version_runtime_cache(versions: &[LaunchVersionEntry], generation: u64) {
    let entries = versions
        .iter()
        .map(|version| (version.path.clone(), build_version_runtime(version)))
        .collect::<HashMap<_, _>>();

    let cache = VERSION_RUNTIME_CACHE.get_or_init(|| Mutex::new(VersionRuntimeCache::default()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if generation <= cache.generation {
        debug!(
            generation,
            applied = cache.generation,
            "stale local-version runtime cache prime ignored"
        );
        return;
    }
    cache.generation = generation;
    cache.entries = entries;
}

/// 只更新一个版本，保留同一快照里其他版本的条目。
fn publish_version_runtime(
    version: &LaunchVersionEntry,
    runtime: VersionRuntime,
    generation: u64,
) -> bool {
    let cache = VERSION_RUNTIME_CACHE.get_or_init(|| Mutex::new(VersionRuntimeCache::default()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if generation <= cache.generation {
        debug!(
            generation,
            applied = cache.generation,
            folder = %version.folder,
            "stale local-version runtime update ignored"
        );
        return false;
    }
    cache.generation = generation;
    cache.entries.insert(version.path.clone(), runtime);
    true
}

/// 单个版本的实例配置变化后重建它的运行时快照。
///
/// 由管理页已有的按版本变更观察（带防抖）触发：不监听整个版本目录，也不做定时轮询。
/// 发布成功后递增快照序号，使用版本列表的页面会自动重新渲染。
pub fn refresh_version_runtime(folder: &str, cx: &mut App) {
    let version = snapshot(cx)
        .versions
        .iter()
        .find(|version| version.folder.as_ref() == folder)
        .cloned();
    let Some(version) = version else {
        return;
    };

    let generation = NEXT_LOCAL_VERSION_REFRESH_ID.fetch_add(1, Ordering::Relaxed);
    let load_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        let entry = crate::tasks::runtime::blocking::run_io(move || {
            let runtime = build_version_runtime(&version);
            (version, runtime, generation)
        })
        .await
        .map_err(anyhow::Error::msg)?;
        Ok::<_, anyhow::Error>(entry)
    });
    cx.spawn(async move |cx| {
        let (version, runtime, generation) = load_task.await?;
        if publish_version_runtime(&version, runtime, generation) {
            cx.update_global(|state: &mut LocalVersionsState, _cx| {
                state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
            })?;
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}

/// 缓存中的隔离标记，用于展示和请求提示。
///
/// 未预热时返回 `false`；落盘目标由核心层重新读取实例配置决定，不要把它当作业务依据。
pub fn enable_isolation(version: &LaunchVersionEntry) -> bool {
    version_runtime(version).is_some_and(|runtime| runtime.enable_isolation)
}

/// 版本的游戏根目录，来自本地版本刷新时预解析的运行时缓存。
///
/// 缓存尚未预热时返回 `None`；调用方不应在渲染路径上自行回退到磁盘解析。
pub fn target_root_path(version: &LaunchVersionEntry) -> Option<SharedString> {
    version_runtime(version).and_then(|runtime| runtime.game_root)
}

pub fn isolation_label(version: &LaunchVersionEntry, _i18n: &I18n) -> SharedString {
    if enable_isolation(version) {
        t!("LocalVersions.isolated")
    } else {
        t!("LocalVersions.system_path")
    }
}

pub fn type_summary_label(version: &LaunchVersionEntry, _i18n: &I18n) -> SharedString {
    let platform = if version.kind.eq_ignore_ascii_case("gdk") {
        t!("common.gdk")
    } else {
        t!("common.uwp")
    };
    let edition = if version.name.contains("Preview") || version.name.contains("Beta") {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    SharedString::from(format!("{platform} · {edition}"))
}

pub fn display_name(version: &LaunchVersionEntry) -> SharedString {
    let ver = version.version.trim();
    if !ver.is_empty() {
        SharedString::from(ver.to_string())
    } else {
        let name = version.name.trim();
        if !name.is_empty() {
            SharedString::from(name.to_string())
        } else {
            SharedString::from(version.folder.to_string())
        }
    }
}

pub fn display_type(version: &LaunchVersionEntry, _i18n: &I18n) -> SharedString {
    if version.name.contains("Preview")
        || version.name.contains("Beta")
        || version.folder.contains("Preview")
        || version.folder.contains("Beta")
    {
        t!("common.preview")
    } else {
        t!("common.release")
    }
}

pub fn dropdown_label(version: &LaunchVersionEntry, i18n: &I18n) -> SharedString {
    let name = display_name(version);
    let type_str = display_type(version, i18n);
    SharedString::from(format!("{} ({})", name, type_str))
}

pub fn primary_label(version: &LaunchVersionEntry) -> SharedString {
    if !version.folder.is_empty() {
        return SharedString::from(version.folder.clone());
    }
    if !version.version.is_empty() {
        return SharedString::from(version.version.clone());
    }
    if !version.manifest_version.is_empty() {
        return SharedString::from(version.manifest_version.clone());
    }
    SharedString::from("Unknown")
}

pub fn detail_label(version: &LaunchVersionEntry) -> SharedString {
    let mut parts = Vec::new();
    if !version.version.is_empty() && version.version.as_ref() != version.folder.as_ref() {
        parts.push(version.version.as_ref());
    }
    if !version.manifest_version.is_empty()
        && version.manifest_version.as_ref() != version.version.as_ref()
    {
        parts.push(version.manifest_version.as_ref());
    }
    if parts.is_empty() {
        SharedString::from(version.folder.clone())
    } else {
        SharedString::from(parts.join(" / "))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LaunchVersionIcon, build_version_runtime, enable_isolation, icon,
        prime_version_runtime_cache, publish_version_runtime, request_local_versions_refresh,
        take_pending_local_versions_refresh, target_root_path,
    };
    use crate::ui::state::local_versions::LocalVersionsState;
    use gpui::SharedString;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn icon_prefers_saved_custom_icon() {
        assert_eq!(
            icon(Some("C:\\Game\\icon.png"), "Minecraft"),
            LaunchVersionIcon::Local(PathBuf::from("C:\\Game\\icon.png"))
        );
    }

    #[test]
    fn icon_falls_back_to_preview_asset_without_custom_icon() {
        assert_eq!(
            icon(None, "Minecraft Preview"),
            LaunchVersionIcon::Embedded("images/minecraft/Preview.png")
        );
    }

    #[test]
    fn request_local_versions_refresh_queues_forced_refresh_after_initial_load() {
        let mut state = LocalVersionsState {
            loading: true,
            ..Default::default()
        };

        assert!(!request_local_versions_refresh(&mut state, true, 0));
        assert!(state.refresh_pending);
        assert!(take_pending_local_versions_refresh(&mut state));
        assert!(!take_pending_local_versions_refresh(&mut state));
    }

    #[test]
    fn request_local_versions_refresh_preserves_invalidation_during_forced_refresh() {
        let mut state = LocalVersionsState {
            loading: true,
            loading_force_refresh: true,
            ..Default::default()
        };

        assert!(!request_local_versions_refresh(&mut state, true, 0));
        assert!(state.refresh_pending);
    }

    #[test]
    fn stale_catalog_generation_forces_refresh_without_event_delivery() {
        let mut state = LocalVersionsState {
            catalog_generation: 3,
            loaded: true,
            ..Default::default()
        };

        assert!(request_local_versions_refresh(&mut state, false, 4));
        assert!(state.loading);
        assert!(state.loading_force_refresh);
    }

    #[test]
    fn current_catalog_generation_keeps_loaded_snapshot() {
        let mut state = LocalVersionsState {
            catalog_generation: 4,
            loaded: true,
            ..Default::default()
        };

        assert!(!request_local_versions_refresh(&mut state, false, 4));
        assert!(!state.loading);
    }

    #[test]
    fn runtime_cache_serves_snapshots_and_rejects_stale_generations() {
        let isolated_instance = unique_temp_dir("bmcbl-runtime-isolated");
        let system_instance = unique_temp_dir("bmcbl-runtime-system");
        let newest_instance = unique_temp_dir("bmcbl-runtime-newest");
        let stale_instance = unique_temp_dir("bmcbl-runtime-stale");
        write_instance_config(&isolated_instance, r#"{"enable_redirection": true}"#);
        write_instance_config(&system_instance, r#"{"enable_redirection": false}"#);
        write_instance_config(&newest_instance, r#"{"enable_redirection": false}"#);
        write_instance_config(&stale_instance, r#"{"enable_redirection": true}"#);

        let versions = [
            test_version(&isolated_instance, "runtime-cache-isolated"),
            test_version(&system_instance, "runtime-cache-system"),
        ];
        prime_version_runtime_cache(&versions, 2);

        let isolated_root = SharedString::from(
            crate::utils::file_ops::bmcbl_subdir("versions")
                .join("runtime-cache-isolated")
                .join("Minecraft Bedrock")
                .to_string_lossy()
                .to_string(),
        );
        assert!(enable_isolation(&versions[0]));
        assert_eq!(target_root_path(&versions[0]), Some(isolated_root.clone()));
        assert!(!enable_isolation(&versions[1]));
        assert_ne!(target_root_path(&versions[1]), Some(isolated_root.clone()));

        // 预热后的查询不读磁盘：改写配置不会影响已发布的快照。
        write_instance_config(&isolated_instance, r#"{"enable_redirection": false}"#);
        assert!(enable_isolation(&versions[0]));

        // 更旧的刷新任务晚到时不得覆盖已发布的快照。
        let stale_version = test_version(&stale_instance, "runtime-cache-stale");
        prime_version_runtime_cache(std::slice::from_ref(&stale_version), 1);
        assert_eq!(target_root_path(&versions[0]), Some(isolated_root.clone()));
        assert!(target_root_path(&stale_version).is_none());

        // 更新的刷新任务正常发布，并整体替换上一份快照。
        let newest_version = test_version(&newest_instance, "runtime-cache-newest");
        prime_version_runtime_cache(std::slice::from_ref(&newest_version), 3);
        assert!(target_root_path(&versions[0]).is_none());
        assert!(target_root_path(&newest_version).is_some());

        // 单版本定向更新只重建该版本，不清空同一快照里的其他条目。
        write_instance_config(&newest_instance, r#"{"enable_redirection": true}"#);
        let rebuilt = build_version_runtime(&newest_version);
        assert!(publish_version_runtime(&newest_version, rebuilt, 4));
        assert!(enable_isolation(&newest_version));

        // 与已发布序号相同或更旧的定向更新被丢弃。
        write_instance_config(&newest_instance, r#"{"enable_redirection": false}"#);
        let stale_rebuild = build_version_runtime(&newest_version);
        assert!(!publish_version_runtime(&newest_version, stale_rebuild, 4));
        assert!(enable_isolation(&newest_version));

        for directory in [
            &isolated_instance,
            &system_instance,
            &newest_instance,
            &stale_instance,
        ] {
            if let Err(error) = std::fs::remove_dir_all(directory) {
                eprintln!("cleanup test instance {}: {error}", directory.display());
            }
        }
    }

    fn test_version(
        instance_path: &std::path::Path,
        folder: &str,
    ) -> crate::core::version::launch_versions::LaunchVersionEntry {
        crate::core::version::launch_versions::LaunchVersionEntry {
            folder: folder.into(),
            name: "Release".into(),
            version: "1.0.0".into(),
            manifest_version: "1.0.0".into(),
            path: instance_path.to_string_lossy().to_string().into(),
            kind: "uwp".into(),
            custom_icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: crate::core::version::game_info::GameInfo::default(),
        }
    }

    fn write_instance_config(instance_path: &std::path::Path, content: &str) {
        std::fs::create_dir_all(instance_path)
            .unwrap_or_else(|error| panic!("create test instance: {error}"));
        std::fs::write(instance_path.join("config.json"), content)
            .unwrap_or_else(|error| panic!("write test instance config: {error}"));
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|error| panic!("system clock before unix epoch: {error}"))
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }
}
