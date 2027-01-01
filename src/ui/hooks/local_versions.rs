use crate::core::version::game_info::GameInfo;
use gpui::{App, AppContext, BorrowAppContext, ImageSource, SharedString};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tracing::{debug, info, warn};

use crate::core::minecraft::paths::{
    BuildType, Edition, GamePathOptions, game_root_at, read_data_redirection,
};
use crate::core::version::launch_versions::{self, LaunchVersionEntry};
use crate::ui::state::i18n::I18n;
use crate::ui::state::local_versions::{LocalVersionsState, SavedInstanceSettings};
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
    let mut versions: Vec<_> = state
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
        .collect();
    crate::ui::state::instance_picker::pin_latest(&mut versions, |entry| {
        entry.game_info.last_play_time
    });
    versions
}

pub(crate) fn update_game_info(path: PathBuf, info: Arc<GameInfo>, cx: &mut App) {
    let changed = cx.update_global(|state: &mut LocalVersionsState, _| {
        if state.loading {
            state.pending_game_info.insert(path.clone(), info.clone());
        }
        let index = state
            .versions
            .iter()
            .position(|version| Path::new(version.path.as_ref()) == path)?;
        let previous = &state.versions[index].game_info;
        if previous == &info {
            return None;
        }
        let reorder = previous.total_sessions != info.total_sessions
            || previous.last_play_time != info.last_play_time;
        let versions = Arc::make_mut(&mut state.versions);
        versions[index].game_info = info.clone();
        if reorder {
            launch_versions::sort(versions);
        }
        state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
        Some((reorder, state.snapshot_revision, state.versions.clone()))
    });
    let Some((reorder, revision, versions)) = changed else {
        return;
    };
    if reorder {
        sync_manage_page_state(cx);
        return;
    }

    crate::old_ui::hooks::local_versions::sync_game_info(
        &path,
        info.clone(),
        revision,
        versions.clone(),
        cx,
    );
    cx.update_global(|state: &mut ManagePageState, _| {
        if let Some(index) = state
            .versions
            .iter()
            .position(|version| Path::new(version.path.as_ref()) == path)
        {
            Arc::make_mut(&mut state.versions)[index].game_info = info;
        }
        state.versions_revision = revision;
        state.versions_source = versions;
    });
}

fn sync_manage_page_state(cx: &mut App) {
    crate::old_ui::hooks::local_versions::sync_manage_page_state(cx);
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

        state.reconcile_picker_selection();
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

    #[cfg(any(windows, target_os = "linux"))]
    crate::core::minecraft::launcher::bloader_checks::schedule_startup(versions.clone());
    let versions_for_cache = versions.clone();
    let prime_generation = NEXT_LOCAL_VERSION_REFRESH_ID.fetch_add(1, Ordering::Relaxed);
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

fn request_local_versions_refresh(
    state: &mut LocalVersionsState,
    force_refresh: bool,
    catalog_generation: u64,
) -> bool {
    let full_refresh = force_refresh;
    let force_refresh = full_refresh || state.catalog_generation < catalog_generation;
    if state.loading {
        if force_refresh {
            state.refresh_pending = true;
            state.full_refresh_pending |= full_refresh;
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
    #[cfg(windows)]
    if crate::ui::overlays::storage_migration::startup_pending(cx) {
        return;
    }
    let force_refresh = refresh == VersionRefresh::Force;
    let catalog_generation = crate::core::version::catalog_events::local_version_generation();
    let skip_without_mutation = cx.read_global(|state: &LocalVersionsState, _cx| {
        let effective_force = force_refresh || state.catalog_generation < catalog_generation;
        !effective_force && (state.loading || state.loaded)
    });
    if skip_without_mutation {
        return;
    }

    let (baseline, previous_generation) = cx.read_global(|state: &LocalVersionsState, _| {
        (
            state.loaded.then(|| state.versions.clone()),
            state.catalog_generation,
        )
    });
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
    let load_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        if let Some(baseline) = baseline
            && !force_refresh
            && let Some(paths) = crate::core::version::catalog_events::paths_changed(
                previous_generation,
                catalog_generation,
            )
        {
            let changed = crate::core::version::api::list_changed(&paths).await?;
            return crate::tasks::runtime::blocking::run_io(move || {
                publish_runtime_cache(&changed, refresh_id, Some(&paths));
                let mut versions = baseline
                    .iter()
                    .filter(|version| !paths.contains(Path::new(version.path.as_ref())))
                    .cloned()
                    .collect::<Vec<_>>();
                versions.extend(changed);
                launch_versions::sort(&mut versions);
                Arc::from(versions)
            })
            .await
            .map_err(anyhow::Error::msg);
        }
        let versions: Arc<[LaunchVersionEntry]> =
            Arc::from(crate::core::version::api::list().await?);
        #[cfg(any(windows, target_os = "linux"))]
        crate::core::minecraft::launcher::bloader_checks::schedule_startup(versions.clone());
        let versions_for_cache = versions.clone();
        crate::tasks::runtime::blocking::run_io(move || {
            prime_version_runtime_cache(&versions_for_cache, refresh_id);
        })
        .await
        .map_err(anyhow::Error::msg)?;
        Ok::<_, anyhow::Error>(versions)
    });
    cx.spawn(async move |cx| {
        let result = load_task.await;

        let refresh_again = match result {
            Ok(mut versions) => {
                let version_count = versions.len();
                match cx.update_global(|state: &mut LocalVersionsState, _cx| {
                    if !state.pending_game_info.is_empty() {
                        let entries = Arc::make_mut(&mut versions);
                        for entry in &mut *entries {
                            if let Some(info) = state
                                .pending_game_info
                                .remove(Path::new(entry.path.as_ref()))
                            {
                                entry.game_info = info;
                            }
                        }
                        state.pending_game_info.clear();
                        launch_versions::sort(entries);
                    }
                    if !state.pending_settings.is_empty() {
                        let entries = Arc::make_mut(&mut versions);
                        for entry in entries {
                            if let Some(settings) = state.pending_settings.remove(&entry.path) {
                                apply_settings(entry, &settings);
                            }
                        }
                        state.pending_settings.clear();
                    }
                    // A forced refresh can observe changed file contents without any
                    // metadata change (for example, replacing an instance icon in place).
                    // Publish a new revision so views re-render and reload the resource.
                    if state.versions != versions || force_refresh {
                        state.versions = versions;
                        state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
                    }
                    state.catalog_generation = state.catalog_generation.max(catalog_generation);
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
                    state.pending_game_info.clear();
                    state.pending_settings.clear();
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
            cx.update(|cx| {
                let force = cx.update_global(|state: &mut LocalVersionsState, _| {
                    std::mem::take(&mut state.full_refresh_pending)
                });
                ensure_loaded(
                    if force {
                        VersionRefresh::Force
                    } else {
                        VersionRefresh::IfNeeded
                    },
                    cx,
                );
            })?;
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
    resolved_root: Option<crate::core::minecraft::paths::GameDataRoot>,
    game_root: Option<SharedString>,
}

fn version_runtime(version: &LaunchVersionEntry) -> Option<VersionRuntime> {
    runtime_for_path(version.path.as_ref())
}

fn runtime_for_path(path: &str) -> Option<VersionRuntime> {
    let cache = VERSION_RUNTIME_CACHE.get()?;
    let cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.entries.get(path).cloned()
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
    let (isolated, custom) =
        read_data_redirection(Path::new(version.path.as_ref())).unwrap_or_default();
    // The settings UI can switch an isolated instance to its system directory.
    // Resolve Wine's Windows profile on this version-scan worker, never on click.
    #[cfg(target_os = "linux")]
    if isolated {
        crate::core::minecraft::paths::prime_wine_folders(version.folder.as_ref());
    }
    runtime_with_isolation(version, isolated, custom.as_deref())
}

fn runtime_with_isolation(
    version: &LaunchVersionEntry,
    enable_isolation: bool,
    custom_directory: Option<&Path>,
) -> VersionRuntime {
    let options = version_options(version, enable_isolation);
    let path = game_root_at(&options, Path::new(version.path.as_ref()), custom_directory);
    VersionRuntime {
        enable_isolation,
        game_root: path
            .as_ref()
            .map(|root| SharedString::from(root.to_string_lossy().into_owned())),
        resolved_root: path.map(|path| crate::core::minecraft::paths::GameDataRoot {
            path: Arc::from(path),
            build_type: options.build_type,
            edition: options.edition,
        }),
    }
}

/// 发布一次运行时快照。
///
/// `generation` 是本地版本刷新序号：更旧的刷新任务晚到时直接丢弃，避免覆盖新快照。
fn prime_version_runtime_cache(versions: &[LaunchVersionEntry], generation: u64) {
    publish_runtime_cache(versions, generation, None);
}

fn publish_runtime_cache(
    versions: &[LaunchVersionEntry],
    generation: u64,
    paths: Option<&BTreeSet<PathBuf>>,
) {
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
    if let Some(paths) = paths {
        cache
            .entries
            .retain(|path, _| !paths.contains(Path::new(path.as_ref())));
        cache.entries.extend(entries);
    } else {
        cache.entries = entries;
    }
}

pub(crate) fn update_instance_settings(path: &str, settings: SavedInstanceSettings, cx: &mut App) {
    if let Some(icon) = settings.icon.as_deref() {
        ImageSource::from(Path::new(icon)).remove_asset(cx);
    }
    let changed = cx.update_global(|state: &mut LocalVersionsState, _| {
        if state.loading {
            let pending = state
                .pending_settings
                .entry(Arc::from(path))
                .or_insert_with(|| settings.clone());
            pending.enable_isolation = settings.enable_isolation;
            if settings.icon.is_some() {
                pending.icon.clone_from(&settings.icon);
            }
        }
        let Some(index) = state
            .versions
            .iter()
            .position(|entry| entry.path.as_ref() == path)
        else {
            return false;
        };
        if settings.icon.is_some() {
            apply_settings(&mut Arc::make_mut(&mut state.versions)[index], &settings);
        } else {
            update_runtime(&state.versions[index], &settings);
        }
        state.snapshot_revision = state.snapshot_revision.wrapping_add(1);
        true
    });
    if changed {
        sync_manage_page_state(cx);
    }
}

fn apply_settings(version: &mut LaunchVersionEntry, settings: &SavedInstanceSettings) {
    if settings.icon.is_some() {
        version.custom_icon_path.clone_from(&settings.icon);
    }
    update_runtime(version, settings);
}

fn update_runtime(version: &LaunchVersionEntry, settings: &SavedInstanceSettings) {
    let value = runtime_with_isolation(
        version,
        settings.enable_isolation,
        settings.game_data_directory.as_deref(),
    );
    VERSION_RUNTIME_CACHE
        .get_or_init(|| Mutex::new(VersionRuntimeCache::default()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entries
        .insert(version.path.clone(), value);
}

pub(crate) fn manage_runtime(
    version: &ManagedVersionEntry,
) -> Option<(bool, crate::core::minecraft::paths::GameDataRoot)> {
    let runtime = runtime_for_path(version.path.as_ref())?;
    let root = runtime.resolved_root?;
    (root.build_type == version.build_type() && root.edition == version.edition())
        .then_some((runtime.enable_isolation, root))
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
        LaunchVersionIcon, enable_isolation, icon, prime_version_runtime_cache,
        request_local_versions_refresh, take_pending_local_versions_refresh, target_root_path,
    };
    use crate::ui::state::local_versions::LocalVersionsState;
    use gpui::SharedString;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[gpui::test]
    fn both_interfaces_follow_shared_versions(cx: &mut gpui::TestAppContext) {
        use super::ManagePageState;
        use crate::old_ui::views::manage::state::ManagePageState as OldManagePageState;
        use gpui::BorrowAppContext;

        cx.update(|cx| {
            cx.default_global::<ManagePageState>();
            cx.set_global(LocalVersionsState {
                loaded: true,
                snapshot_revision: 1,
                versions: Arc::from([test_version("first".as_ref(), "first")]),
                ..Default::default()
            });
            super::sync_manage_page_state(cx);
            assert!(cx.try_global::<OldManagePageState>().is_none());

            // Old UI mounts after the initial scan has already completed.
            cx.default_global::<OldManagePageState>();
            crate::old_ui::hooks::local_versions::sync_manage_page_state(cx);
            assert_eq!(
                cx.global::<OldManagePageState>().versions[0].folder,
                "first"
            );

            let info = Arc::new(super::GameInfo {
                total_play_time: 42,
                ..Default::default()
            });
            crate::old_ui::hooks::local_versions::update_game_info(
                "first".into(),
                info.clone(),
                cx,
            );
            assert_eq!(cx.global::<ManagePageState>().versions[0].game_info, info);
            assert_eq!(
                cx.global::<OldManagePageState>().versions[0].game_info,
                info
            );

            cx.update_global(|state: &mut LocalVersionsState, _| {
                state.loading = true;
            });
            super::sync_manage_page_state(cx);
            assert!(cx.global::<ManagePageState>().loading);
            assert!(cx.global::<OldManagePageState>().loading);
            cx.update_global(|state: &mut LocalVersionsState, _| {
                state.loading = false;
                state.snapshot_revision += 1;
                state.versions = Arc::from([test_version("second".as_ref(), "second")]);
            });
            super::sync_manage_page_state(cx);
            for selected in [
                &cx.global::<ManagePageState>().selected_folder,
                &cx.global::<OldManagePageState>().selected_folder,
            ] {
                assert_eq!(selected.as_deref(), Some("second"));
            }
        });
    }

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
            isolated_instance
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
            architecture: Default::default(),
            folder: folder.into(),
            name: "Release".into(),
            version: "1.0.0".into(),
            manifest_version: "1.0.0".into(),
            path: instance_path.to_string_lossy().to_string().into(),
            kind: "uwp".into(),
            custom_icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Arc::default(),
        }
    }

    #[test]
    fn picker_promotes_one_recent_instance_without_changing_frequency_order() {
        use chrono::DateTime;
        let mut entries = [("rare", 1, Some(9)), ("popular", 80, Some(1)),
            ("middle", 7, Some(6)), ("never", 0, None)].map(|(folder, sessions, started)| {
            let mut entry = test_version(folder.as_ref(), folder);
            let info = Arc::make_mut(&mut entry.game_info);
            info.total_sessions = sessions;
            info.last_play_time = started.and_then(|s| DateTime::from_timestamp(s, 0));
            entry
        });
        crate::core::version::launch_versions::sort(&mut entries);
        let source = super::LocalVersionsSnapshot { versions: Arc::from(entries), ..Default::default() };
        let picker = super::managed_versions_from_snapshot(&source);
        assert_eq!(picker.iter().map(|v| v.folder.as_ref()).collect::<Vec<_>>(),
            ["rare", "popular", "middle", "never"]);
        assert_eq!(source.versions[0].folder.as_ref(), "popular");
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
