use super::settings::{
    CURRENT_CONFIG_VERSION, Config, DEFAULT_APPX_API, FONT_SOURCE_DEFAULT, FONT_SOURCE_LOCAL,
    FONT_SOURCE_SYSTEM, INCORRECT_MIRROR_APPX_API, LEGACY_DEFAULT_APPX_API,
    RETIRED_DEFAULT_APPX_API, clamp_background_blur, clamp_background_opacity,
    default_error_report_sentry_dsn,
    default_glass_effect_enabled, default_gpu_adapter_name,
    default_config, normalize_font_source, normalize_gpu_adapter_name, normalize_language_code,
    normalize_renderer_backend, normalize_theme_mode,
};
use crate::{http::proxy, utils::file_ops};
use once_cell::sync::Lazy;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, Once, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{fs, io};
use tracing::{debug, error};

static CACHE: Lazy<RwLock<Option<Config>>> = Lazy::new(|| RwLock::new(None));
static SYNC_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static PUBLIC_IMAGE_PROXY_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 配置写盘合并：任意设置项改动先更新内存缓存并标记 dirty，
/// 由后台线程在 ~500ms 静默期后统一序列化 + fsync + rename，
/// 避免连续调节设置（如滑块）时每次改动都全量写盘。
const FLUSH_DEBOUNCE: Duration = Duration::from_millis(500);

struct FlushState {
    dirty_at: Option<Instant>,
}

static FLUSH: Lazy<(Mutex<FlushState>, Condvar)> = Lazy::new(|| {
    (
        Mutex::new(FlushState { dirty_at: None }),
        Condvar::new(),
    )
});

fn schedule_flush() {
    ensure_flush_thread();
    let (lock, condvar) = &*FLUSH;
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.dirty_at = Some(Instant::now());
    condvar.notify_all();
}

fn ensure_flush_thread() {
    static SPAWN_FLUSH_THREAD: Once = Once::new();
    SPAWN_FLUSH_THREAD.call_once(|| {
        if let Err(spawn_error) = std::thread::Builder::new()
            .name("bmcbl-config-flush".to_string())
            .spawn(flush_worker)
        {
            error!("Failed to spawn config flush thread: {spawn_error}");
        }
    });
}

fn flush_worker() {
    let (lock, condvar) = &*FLUSH;
    loop {
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.dirty_at.is_none() {
            state = condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        // 静默期等待：期间新的改动会重置计时；flush_now 会清空 dirty_at。
        loop {
            let Some(dirty_at) = state.dirty_at else {
                break;
            };
            let elapsed = dirty_at.elapsed();
            if elapsed >= FLUSH_DEBOUNCE {
                break;
            }
            let (guard, _timeout) = condvar
                .wait_timeout(state, FLUSH_DEBOUNCE - elapsed)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
        if state.dirty_at.take().is_none() {
            continue;
        }
        drop(state);
        flush_cached_to_disk();
    }
}

fn flush_cached_to_disk() {
    let _sync_guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(config) = read_cached() else {
        return;
    };
    if let Err(persist_error) = persist_to_disk(&config) {
        error!("Failed to persist config to disk: {:?}", persist_error);
    }
}

pub fn persist_language(code: &str) -> io::Result<()> {
    persist_preference(|config| config.launcher.language = code.to_string())
}

/// Save a single preference against the latest cached settings. Commit the cache
/// only after atomic replacement so a failed save can be reflected in the UI.
pub(super) fn persist_preference(change: impl FnOnce(&mut Config)) -> io::Result<()> {
    let _sync_guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut candidate = read_cached().ok_or_else(cache_not_initialized_error)?;
    change(&mut candidate);
    commit_preference(candidate)
}

/// Save only an actual BLoader preference change. Hold the same write serialization
/// lock as normal config updates, but do not publish a new cache value until the
/// atomic settings-file replacement succeeds.
pub(super) fn persist_bloader_auto_update(enabled: bool) -> io::Result<bool> {
    let _sync_guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut candidate = {
        let cache = CACHE.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        let config = cache.as_ref().ok_or_else(cache_not_initialized_error)?;
        if config.launcher.bloader_auto_update == enabled {
            return Ok(false);
        }
        config.clone()
    };
    candidate.launcher.bloader_auto_update = enabled;
    commit_preference(candidate)?;
    Ok(true)
}

// Callers hold SYNC_LOCK until the settings file and cache are consistent.
fn commit_preference(candidate: Config) -> io::Result<()> {
    persist_to_disk(&candidate)?;
    store_cached(&candidate);

    let (lock, _) = &*FLUSH;
    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    state.dirty_at = None;
    Ok(())
}

/// 立即把内存中未落盘的配置写入磁盘（供应用退出路径调用）。
pub fn flush_now() {
    let (lock, _) = &*FLUSH;
    {
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.dirty_at.take().is_none() {
            return;
        }
    }
    flush_cached_to_disk();
}

#[cfg(test)]
pub(super) fn clear_cache_for_test() -> std::sync::MutexGuard<'static, ()> {
    let guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    {
        let mut cache = CACHE
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = None;
    }
    guard
}

pub fn file_path() -> PathBuf {
    file_ops::config_dir().join("settings.toml")
}

pub fn ensure_dir() -> io::Result<()> {
    let config_dir = file_ops::config_dir();
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)?;
    }
    Ok(())
}

pub(super) fn first_run_config() -> Config {
    let mut config = default_config();
    config.app_state.onboarding_stats = Some(true);
    config
}

pub fn ensure_file() -> io::Result<()> {
    let config_file = file_path();
    if !config_file.exists() {
        let default_config = first_run_config();
        let toml_content = toml::to_string(&default_config).map_err(|error| {
            io::Error::other(format!("Failed to serialize default config: {error}"))
        })?;
        let mut file = fs::File::create(config_file)?;
        file.write_all(toml_content.as_bytes())?;
    }
    Ok(())
}

pub fn initialize_cache() -> io::Result<Config> {
    let _sync_guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let config = load_from_disk()?;
    store_cached(&config);
    Ok(config)
}

pub fn read() -> io::Result<Config> {
    read_cached().ok_or_else(cache_not_initialized_error)
}

fn read_cached() -> Option<Config> {
    CACHE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Read the independent BLoader update preference without cloning the configuration.
pub(super) fn read_bloader_auto_update() -> io::Result<bool> {
    CACHE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|config| config.launcher.bloader_auto_update)
        .ok_or_else(cache_not_initialized_error)
}

/// 只读取代理配置：只在缓存读锁内克隆小结构，避免为读一个字段深拷贝整个 Config。
pub fn read_proxy() -> io::Result<super::settings::ProxyConfig> {
    CACHE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|config| config.launcher.download.proxy.clone())
        .ok_or_else(cache_not_initialized_error)
}

pub(crate) fn read_public_image_proxy() -> io::Result<(super::settings::ProxyConfig, bool, u64)> {
    CACHE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|config| {
            let download = &config.launcher.download;
            (
                download.proxy.clone(),
                download.public_image_auto_proxy,
                PUBLIC_IMAGE_PROXY_GENERATION.load(Ordering::Relaxed),
            )
        })
        .ok_or_else(cache_not_initialized_error)
}

fn store_cached(config: &Config) {
    let mut cache = CACHE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.as_ref().is_none_or(|previous| {
        previous.launcher.download.proxy != config.launcher.download.proxy
            || previous.launcher.download.public_image_auto_proxy
                != config.launcher.download.public_image_auto_proxy
    }) {
        PUBLIC_IMAGE_PROXY_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    *cache = Some(config.clone());
}

fn cache_not_initialized_error() -> io::Error {
    io::Error::other("configuration cache is not initialized; initialize it during startup")
}

/// The unreleased UI branch already saved both display controls. Check
/// structured keys, not comments or strings in arbitrary settings. A persisted
/// pending invitation always wins, including after settings normalization.
fn used_ui_preview(content: &str) -> bool {
    let Ok(table) = toml::from_str::<toml::Table>(content) else {
        return false;
    };
    if table.get("app_state").and_then(|v| v.get("interface")).is_some() {
        return false;
    }
    table.get("custom_style").is_some_and(|style| {
        style.get("background_opacity").and_then(toml::Value::as_float).is_some()
            && style.get("chrome_blur").and_then(|v| v.get("standard_px"))
                .and_then(toml::Value::as_integer).is_some()
    })
}

fn load_from_disk() -> io::Result<Config> {
    ensure_dir()?;
    ensure_file()?;

    let config_file = file_path();
    let content = fs::read_to_string(&config_file)?;
    let has_legacy_keep_appx = content.contains("keep_appx_after_install");
    let has_config_version = content.contains("config_version");
    let has_renderer_backend = content.contains("renderer_backend");
    let has_gpu_adapter_name = content.contains("gpu_adapter_name");
    let has_auto_check_updates = content.contains("auto_check_updates");
    let has_check_on_start = content.contains("check_on_start");
    let has_error_report_sentry_enabled = content.contains("error_report_sentry_enabled");
    let has_error_report_sentry_dsn = content.contains("error_report_sentry_dsn");
    let legacy_gpu_power_preference = extract_legacy_gpu_power_preference(&content);
    let has_background_blur = content.contains("background_blur");
    let has_glass_effect_enabled = content.contains("glass_effect_enabled");
    let has_theme_mode = content.contains("theme_mode");
    let has_font_source = content.contains("font_source");
    let has_obsolete_music_section = has_obsolete_music_section(&content);
    let has_obsolete_online_section = content.lines().any(|line| line.trim() == "[online]");
    let has_login_section = content.lines().any(|line| line.trim() == "[login]");
    let has_bedrock_auth_section = content.lines().any(|line| line.trim() == "[bedrock_auth]");
    let has_log_management = content.contains("[launcher.log_management]");

    let config: Config = match toml::from_str(&content) {
        Ok(parsed_config) => parsed_config,
        Err(err) => {
            error!("Failed to parse config on first attempt: {:?}", err);

            if let Ok(toml::Value::Table(existing_table)) = toml::from_str::<toml::Value>(&content)
            {
                if let Ok(toml::Value::Table(default_table)) =
                    // Repairing an incomplete pre-upgrade config is not a fresh install.
                    toml::Value::try_from(&Config {
                        app_state: Default::default(),
                        ..default_config()
                    })
                {
                    let merged_config = merge_tables(default_table, existing_table);
                    match toml::ser::to_string(&toml::Value::Table(merged_config)) {
                        Ok(updated_content) => {
                            fs::write(&config_file, updated_content)?;
                        }
                        Err(serialize_err) => {
                            error!(
                                "Failed to serialize merged config, falling back to parsed content: {:?}",
                                serialize_err
                            );
                        }
                    }
                }
            }

            let updated_content = fs::read_to_string(&config_file)?;
            toml::from_str(&updated_content).unwrap_or_else(|second_err| {
                error!("Failed to parse config on second attempt: {:?}", second_err);
                default_config()
            })
        }
    };

    let mut config = config;
    let mut migrated = super::game_directories::register_previous_default(&mut config.game);
    if config.app_state.interface == super::settings::Interface::PendingUpgrade
        && used_ui_preview(&content)
    {
        config.app_state.interface = super::settings::Interface::Ui;
        migrated = true;
    }
    #[cfg(windows)]
    if !config.game.legacy_library_registered
        && let Some(root) = file_ops::windows::legacy_versions()
        && crate::core::version::installed::contains_instance(&root)
    {
        let language = config.launcher.language.as_str();
        let chinese = language.starts_with("zh")
            || (language.eq_ignore_ascii_case("auto")
                && crate::utils::system_info::system_language().starts_with("zh"));
        let name = if chinese { "旧版版本库" } else { "Legacy library" };
        migrated |= super::game_directories::register_legacy_library(&mut config.game, root, name);
    }

    // Ensure the version field exists on disk even for older configs that deserialize via defaults.
    if !has_config_version {
        config.config_version = CURRENT_CONFIG_VERSION;
        // Old configs predate schema versioning; force re-acceptance when terms change.
        config.agreement_accepted = false;
        migrated = true;
    } else if config.config_version < CURRENT_CONFIG_VERSION {
        // Schema-specific values are normalized below before the migrated config is persisted.
        config.config_version = CURRENT_CONFIG_VERSION;
        migrated = true;
    }
    if has_obsolete_music_section {
        migrated = true;
    }
    migrated |= normalize_appx_api(&mut config);

    let normalized_lang = normalize_language_code(&config.launcher.language);
    if normalized_lang != config.launcher.language {
        config.launcher.language = normalized_lang;
        migrated = true;
    }
    let normalized_renderer_backend = normalize_renderer_backend(&config.launcher.renderer_backend);
    if normalized_renderer_backend != config.launcher.renderer_backend {
        config.launcher.renderer_backend = normalized_renderer_backend;
        migrated = true;
    }
    if !has_renderer_backend {
        migrated = true;
    }
    let normalized_gpu_adapter_name = normalize_gpu_adapter_name(&config.launcher.gpu_adapter_name);
    if normalized_gpu_adapter_name != config.launcher.gpu_adapter_name {
        config.launcher.gpu_adapter_name = normalized_gpu_adapter_name;
        migrated = true;
    }
    if !has_gpu_adapter_name {
        if matches!(
            legacy_gpu_power_preference.as_deref(),
            Some("integrated") | Some("igpu") | Some("low") | Some("low_power")
        ) {
            config.launcher.gpu_adapter_name = default_gpu_adapter_name();
        }
        migrated = true;
    }
    let normalized_background_blur = clamp_background_blur(config.custom_style.background_blur);
    if !config.custom_style.background_blur.is_finite()
        || (config.custom_style.background_blur - normalized_background_blur).abs() > f32::EPSILON
    {
        config.custom_style.background_blur = normalized_background_blur;
        migrated = true;
    }
    let opacity = clamp_background_opacity(config.custom_style.background_opacity);
    if config.custom_style.background_opacity != opacity {
        config.custom_style.background_opacity = opacity;
        migrated = true;
    }
    if !has_background_blur || !content.contains("background_opacity") {
        migrated = true;
    }
    if !has_glass_effect_enabled {
        config.custom_style.glass_effect_enabled = default_glass_effect_enabled();
        migrated = true;
    }
    let normalized_theme_mode = normalize_theme_mode(&config.custom_style.theme_mode);
    if normalized_theme_mode != config.custom_style.theme_mode {
        config.custom_style.theme_mode = normalized_theme_mode;
        migrated = true;
    }
    if !has_theme_mode {
        migrated = true;
    }
    let normalized_font_source = normalize_font_source(&config.custom_style.font_source);
    if normalized_font_source != config.custom_style.font_source {
        config.custom_style.font_source = normalized_font_source;
        migrated = true;
    }
    if config.custom_style.font_source == FONT_SOURCE_LOCAL
        && config.custom_style.local_font_path.trim().is_empty()
    {
        config.custom_style.font_source = FONT_SOURCE_DEFAULT.to_string();
        migrated = true;
    }
    if config.custom_style.font_source == FONT_SOURCE_SYSTEM
        && config.custom_style.system_font_family.trim().is_empty()
    {
        config.custom_style.font_source = FONT_SOURCE_DEFAULT.to_string();
        migrated = true;
    }
    if !has_font_source {
        migrated = true;
    }
    if has_obsolete_online_section {
        migrated = true;
    }
    if !has_login_section || !has_bedrock_auth_section {
        migrated = true;
    }
    migrated |=
        normalize_update_check_settings(&mut config, has_auto_check_updates, has_check_on_start);
    migrated |= normalize_log_management(&mut config, has_log_management);
    if has_legacy_keep_appx {
        migrated = true;
    }
    if !has_error_report_sentry_enabled {
        let legacy_dsn_missing = !has_error_report_sentry_dsn
            || config.launcher.error_report_sentry_dsn.trim().is_empty();
        config.launcher.error_report_sentry_enabled = true;
        if legacy_dsn_missing {
            config.launcher.error_report_sentry_auto = false;
        }
        migrated = true;
    }
    if config.launcher.error_report_sentry_enabled
        && config.launcher.error_report_sentry_dsn.trim().is_empty()
    {
        config.launcher.error_report_sentry_dsn = default_error_report_sentry_dsn();
        migrated = true;
    }
    if !config.launcher.error_report_sentry_enabled && config.launcher.error_report_sentry_auto {
        config.launcher.error_report_sentry_auto = false;
        migrated = true;
    }
    if migrated {
        if let Err(error) = persist_to_disk(&config) {
            error!("Failed to persist migrated config: {:?}", error);
        } else {
            debug!("Migrated config");
        }
    }

    debug!("Read and updated config: {:?}", config);
    Ok(config)
}

pub(super) fn has_obsolete_music_section(content: &str) -> bool {
    content.lines().any(|line| line.trim() == "[music]")
}

fn persist_to_disk(config: &Config) -> io::Result<()> {
    ensure_dir()?;
    let config_file = file_path();
    let temp_file = config_file.with_extension("toml.tmp");
    let toml_content = toml::to_string(config)
        .map_err(|error| io::Error::other(format!("Failed to serialize config: {error}")))?;
    let mut file = fs::File::create(&temp_file)?;
    file.write_all(toml_content.as_bytes())?;
    file.sync_all()?;
    drop(file);

    if let Err(error) = fs::rename(&temp_file, &config_file) {
        if let Err(remove_error) = fs::remove_file(&temp_file)
            && remove_error.kind() != io::ErrorKind::NotFound
        {
            error!(
                ?remove_error,
                temp_path = %temp_file.display(),
                "failed to remove temporary config file after persist error"
            );
        }
        return Err(error);
    }

    Ok(())
}

pub(super) fn normalize_update_check_settings(
    config: &mut Config,
    has_auto_check_updates: bool,
    has_check_on_start: bool,
) -> bool {
    let mut migrated = false;

    if !has_auto_check_updates {
        if has_check_on_start {
            config.launcher.auto_check_updates = config.launcher.check_on_start;
        }
        migrated = true;
    }

    if config.launcher.check_on_start != config.launcher.auto_check_updates {
        config.launcher.check_on_start = config.launcher.auto_check_updates;
        if has_check_on_start {
            migrated = true;
        }
    }

    migrated
}

pub(super) fn normalize_appx_api(config: &mut Config) -> bool {
    let configured = config.launcher.custom_appx_api.trim();
    if configured.eq_ignore_ascii_case(LEGACY_DEFAULT_APPX_API) {
        return false;
    }
    let uses_retired_default = [RETIRED_DEFAULT_APPX_API, INCORRECT_MIRROR_APPX_API]
        .iter()
        .any(|retired| configured.eq_ignore_ascii_case(retired));
    if !configured.is_empty() && !uses_retired_default {
        return false;
    }

    config.launcher.custom_appx_api = DEFAULT_APPX_API.to_string();
    true
}

pub(super) fn normalize_log_management(config: &mut Config, has_log_management: bool) -> bool {
    let normalized = config.launcher.log_management.normalized();
    let changed = normalized != config.launcher.log_management;
    config.launcher.log_management = normalized;
    changed || !has_log_management
}

fn extract_legacy_gpu_power_preference(content: &str) -> Option<String> {
    let value: toml::Value = toml::from_str(content).ok()?;
    value
        .get("launcher")?
        .get("gpu_power_preference")?
        .as_str()
        .map(|value| value.trim().to_ascii_lowercase().replace('-', "_"))
}

fn merge_tables(
    mut default: toml::map::Map<String, toml::Value>,
    existing: toml::map::Map<String, toml::Value>,
) -> toml::map::Map<String, toml::Value> {
    for (key, existing_value) in existing {
        match default.get_mut(&key) {
            Some(default_value) => {
                if let (toml::Value::Table(default_table), toml::Value::Table(existing_table)) =
                    (default_value.clone(), existing_value.clone())
                {
                    *default_value =
                        toml::Value::Table(merge_tables(default_table, existing_table));
                } else {
                    *default_value = existing_value;
                }
            }
            None => {
                default.insert(key, existing_value);
            }
        }
    }
    default
}

/// 更新配置：直接在缓存上原地修改（避免多次全量 Config 克隆），
/// 磁盘写入由后台线程按静默期合并执行。
pub fn update<T, F>(mutator: F) -> io::Result<T>
where
    F: FnOnce(&mut Config) -> T,
{
    let _sync_guard = SYNC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let (result, proxy_changed) = {
        let mut cache = CACHE
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(config) = cache.as_mut() else {
            return Err(cache_not_initialized_error());
        };
        let previous_proxy = config.launcher.download.proxy.clone();
        let previous_image_auto = config.launcher.download.public_image_auto_proxy;
        let result = mutator(config);
        let proxy_changed = config.launcher.download.proxy != previous_proxy;
        if proxy_changed || config.launcher.download.public_image_auto_proxy != previous_image_auto {
            PUBLIC_IMAGE_PROXY_GENERATION.fetch_add(1, Ordering::Relaxed);
        }
        (result, proxy_changed)
    };
    schedule_flush();

    if proxy_changed {
        proxy::clients::clear_cache();
    }

    Ok(result)
}

#[cfg(test)]
mod interface_tests {
    #[test]
    fn recognize_preview_settings_without_overriding_a_pending_invitation() {
        let controls = "[custom_style]\nbackground_opacity = 0.22\n[custom_style.chrome_blur]\nstandard_px = 10";
        assert!(super::used_ui_preview(controls));
        assert!(!super::used_ui_preview(&format!("{controls}\n[app_state]\ninterface = 'pending_upgrade'")));
        assert!(!super::used_ui_preview("[custom_style]\n# background_opacity chrome_blur"));
        assert!(!super::used_ui_preview("invalid syntax..."));
    }
}
