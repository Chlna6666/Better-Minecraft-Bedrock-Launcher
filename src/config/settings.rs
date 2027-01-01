use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;
use std::str::FromStr;

#[cfg(target_os = "linux")]
use super::defaults::default_proton_gdk_source;
use super::defaults::{
    default_appx_api, default_config_version, default_error_report_sentry_enabled,
    default_log_active_size_mb, default_log_archive_files, default_log_compression_level,
    default_log_retention_days, default_log_total_size_mb, default_renderer_backend, default_true,
    default_update_check_interval_minutes,
};
pub use super::defaults::{
    default_background_blur, default_background_opacity, default_config,
    default_error_report_sentry_dsn, default_font_source,
    default_glass_effect_enabled, default_gpu_adapter_name, default_telemetry_endpoint,
    default_telemetry_key, default_theme_mode,
};

pub(super) const CURRENT_CONFIG_VERSION: u32 = 6;
pub(super) const LEGACY_DEFAULT_APPX_API: &str = "https://api.chlna6666.com/api/v1/bedrock/mcappx";
pub(super) const RETIRED_DEFAULT_APPX_API: &str = "https://data.mcappx.com/v2/bedrock.json";
pub(super) const INCORRECT_MIRROR_APPX_API: &str =
    "https://api.chlna6666.com/api/v1/bedrock/versions";
pub const DEFAULT_APPX_API: &str = "https://api.chlna6666.com/api/v1/bedrock/mcappx";
pub const DEFAULT_ERROR_REPORT_SENTRY_DSN: &str = "https://a6851001eec5b056a734b518f20d4175@o4511448309891072.ingest.de.sentry.io/4511448317493328";
pub const DEFAULT_TELEMETRY_ENDPOINT: &str = "https://sonde.chlna6666.com";
pub const DEFAULT_TELEMETRY_KEY: &str = "sonde_3uVui9z5m8Y-0zFfc05XGigL4jGO0gnImoTOx4mj06g";
pub const MAX_BACKGROUND_BLUR: f32 = 10.0;
pub const FONT_SOURCE_DEFAULT: &str = "default";
pub const FONT_SOURCE_LOCAL: &str = "local";
pub const FONT_SOURCE_SYSTEM: &str = "system";
pub const THEME_MODE_LIGHT: &str = "light";
pub const THEME_MODE_DARK: &str = "dark";
pub const THEME_MODE_SYSTEM: &str = "system";
pub const MIN_LOG_RETENTION_DAYS: u32 = 1;
pub const MAX_LOG_RETENTION_DAYS: u32 = 3_650;
pub const MIN_LOG_ACTIVE_SIZE_MB: u32 = 1;
pub const MAX_LOG_ACTIVE_SIZE_MB: u32 = 512;
pub const MIN_LOG_ARCHIVE_FILES: u32 = 1;
pub const MAX_LOG_ARCHIVE_FILES: u32 = 1_024;
pub const MIN_LOG_TOTAL_SIZE_MB: u32 = 16;
pub const MAX_LOG_TOTAL_SIZE_MB: u32 = 8_192;
pub const MIN_LOG_COMPRESSION_LEVEL: i32 = 1;
pub const MAX_LOG_COMPRESSION_LEVEL: i32 = 9;

pub fn initialize_cache() -> std::io::Result<Config> {
    super::storage::initialize_cache()
}

pub fn read() -> std::io::Result<Config> {
    super::storage::read()
}

/// Read the BLoader update switch from the initialized config cache.
pub fn read_bloader_auto_update() -> std::io::Result<bool> {
    super::storage::read_bloader_auto_update()
}

/// Save the preference atomically, returning whether it actually changed.
pub fn persist_bloader_auto_update(enabled: bool) -> std::io::Result<bool> {
    super::storage::persist_bloader_auto_update(enabled)
}

/// 只读取代理配置（避免深拷贝整个 Config）。
pub fn read_proxy() -> std::io::Result<ProxyConfig> {
    super::storage::read_proxy()
}

pub(crate) fn read_public_image_proxy() -> std::io::Result<(ProxyConfig, bool, u64)> {
    super::storage::read_public_image_proxy()
}

pub fn update<T, F>(mutator: F) -> std::io::Result<T>
where
    F: FnOnce(&mut Config) -> T,
{
    super::storage::update(mutator)
}

pub fn persist_language(code: &str) -> std::io::Result<()> {
    super::storage::persist_language(code)
}

pub fn persist_stats_upload(enabled: bool) -> std::io::Result<()> {
    super::storage::persist_preference(|config| config.set_stats_choice(enabled))
}

/// 立即把内存中未落盘的配置写入磁盘（供应用退出路径调用）。
pub fn flush_now() {
    super::storage::flush_now()
}

pub fn resolved_error_report_sentry_dsn(launcher: &Launcher) -> Option<String> {
    if !launcher.error_report_sentry_enabled {
        return None;
    }

    let dsn = launcher.error_report_sentry_dsn.trim();
    Some(if dsn.is_empty() {
        default_error_report_sentry_dsn()
    } else {
        dsn.to_string()
    })
}

pub fn resolved_telemetry_endpoint(launcher: &Launcher) -> &str {
    let endpoint = launcher.telemetry_endpoint.trim();
    if endpoint.is_empty() {
        DEFAULT_TELEMETRY_ENDPOINT
    } else {
        endpoint
    }
}

pub fn resolved_telemetry_key(launcher: &Launcher) -> &str {
    let key = launcher.telemetry_key.trim();
    if key.is_empty() {
        DEFAULT_TELEMETRY_KEY
    } else {
        key
    }
}

#[cfg(test)]
pub fn error_report_sentry_auto_enabled(launcher: &Launcher) -> bool {
    launcher.error_report_sentry_auto && resolved_error_report_sentry_dsn(launcher).is_some()
}

pub fn clamp_background_opacity(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        default_background_opacity()
    }
}

pub fn clamp_background_blur(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, MAX_BACKGROUND_BLUR)
    } else {
        default_background_blur()
    }
}

pub fn normalize_font_source(source: &str) -> String {
    match source.trim().to_ascii_lowercase().as_str() {
        FONT_SOURCE_LOCAL => FONT_SOURCE_LOCAL.to_string(),
        FONT_SOURCE_SYSTEM => FONT_SOURCE_SYSTEM.to_string(),
        _ => FONT_SOURCE_DEFAULT.to_string(),
    }
}

pub fn normalize_theme_mode(mode: &str) -> String {
    match mode.trim().to_ascii_lowercase().as_str() {
        THEME_MODE_DARK => THEME_MODE_DARK.to_string(),
        THEME_MODE_SYSTEM => THEME_MODE_SYSTEM.to_string(),
        _ => THEME_MODE_LIGHT.to_string(),
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct LogManagementConfig {
    #[serde(default = "default_log_retention_days")]
    pub retention_days: u32,
    #[serde(default = "default_log_active_size_mb")]
    pub active_file_size_mb: u32,
    #[serde(default = "default_log_archive_files")]
    pub max_archive_files: u32,
    #[serde(default = "default_log_total_size_mb")]
    pub max_total_size_mb: u32,
    #[serde(default = "default_log_compression_level")]
    pub compression_level: i32,
}

impl Default for LogManagementConfig {
    fn default() -> Self {
        Self {
            retention_days: default_log_retention_days(),
            active_file_size_mb: default_log_active_size_mb(),
            max_archive_files: default_log_archive_files(),
            max_total_size_mb: default_log_total_size_mb(),
            compression_level: default_log_compression_level(),
        }
    }
}

impl LogManagementConfig {
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            retention_days: self
                .retention_days
                .clamp(MIN_LOG_RETENTION_DAYS, MAX_LOG_RETENTION_DAYS),
            active_file_size_mb: self
                .active_file_size_mb
                .clamp(MIN_LOG_ACTIVE_SIZE_MB, MAX_LOG_ACTIVE_SIZE_MB),
            max_archive_files: self
                .max_archive_files
                .clamp(MIN_LOG_ARCHIVE_FILES, MAX_LOG_ARCHIVE_FILES),
            max_total_size_mb: self
                .max_total_size_mb
                .clamp(MIN_LOG_TOTAL_SIZE_MB, MAX_LOG_TOTAL_SIZE_MB),
            compression_level: self
                .compression_level
                .clamp(MIN_LOG_COMPRESSION_LEVEL, MAX_LOG_COMPRESSION_LEVEL),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GlassMaterial {
    Blur,
    #[default]
    #[serde(alias = "liquid")]
    Off,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(default)]
pub struct ChromeBlur {
    pub standard_px: u8,
}

impl Default for ChromeBlur {
    fn default() -> Self {
        Self { standard_px: 20 }
    }
}

impl ChromeBlur {
    pub(crate) const MAX_PX: u8 = 32;

    pub(crate) fn for_material(self, material: GlassMaterial) -> u8 {
        match material {
            GlassMaterial::Blur => self.standard_px,
            GlassMaterial::Off => 0,
        }
        .min(Self::MAX_PX)
    }

    pub(crate) fn set(&mut self, material: GlassMaterial, px: u8) {
        let px = px.min(Self::MAX_PX);
        match material {
            GlassMaterial::Blur => self.standard_px = px,
            GlassMaterial::Off => {}
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct CustomStyle {
    pub theme_color: String,
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    pub background_option: String,
    pub local_image_path: String,
    pub network_image_url: String,
    #[serde(default = "default_background_opacity")]
    pub background_opacity: f32,
    #[serde(default = "default_background_blur")]
    pub background_blur: f32,
    pub show_launch_animation: bool,
    #[serde(default = "default_glass_effect_enabled")]
    pub glass_effect_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass_material: Option<GlassMaterial>,
    #[serde(default)]
    pub chrome_blur: ChromeBlur,
    #[serde(default = "default_font_source")]
    pub font_source: String,
    #[serde(default)]
    pub local_font_path: String,
    #[serde(default)]
    pub local_font_family: String,
    #[serde(default)]
    pub system_font_family: String,
}

impl CustomStyle {
    pub(crate) fn chrome_material(&self) -> GlassMaterial {
        // Missing material and the legacy boolean used to enable the lens.
        // Legacy liquid entries now deserialize as Off; only explicit blur remains.
        self.glass_material.unwrap_or_default()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct GameConfig {
    pub launcher_visibility: String, // "minimize", "close", "keep"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_directory: Option<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) install_directories: Vec<super::game_directories::NamedGameDirectory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) data_directories: Vec<super::game_directories::NamedGameDirectory>,
    #[serde(default)]
    pub(crate) legacy_library_registered: bool,
    #[serde(default, alias = "keep_appx_after_install")]
    pub keep_downloaded_game_package: bool, // 安装完成保留下载的游戏包（默认关闭）
    pub modify_appx_manifest: bool, // 是否修改 AppxManifest.xml
    pub uwp_minimize_fix: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyType {
    #[default]
    None,
    System,
    Http,
    Socks5,
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[serde(alias = "stable")]
    Stable,
    Nightly,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ProxyConfig {
    pub proxy_type: ProxyType,
    pub http_proxy_url: String,
    pub socks_proxy_url: String,
}

/// Selects how public GitHub files are downloaded.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GithubSource {
    /// Try the built-in public mirrors, then fall back to GitHub.
    #[default]
    Auto,
    /// Download directly from GitHub without a mirror.
    Direct,
    /// Try the user-provided mirror template, then fall back to GitHub.
    Custom,
}

/// GitHub file-download acceleration settings.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GithubConfig {
    /// Determines which mirror candidates are used for public GitHub files.
    pub source: GithubSource,
    /// Custom mirror URL or template. `{url}` receives the full source URL and
    /// `{route}` receives the path after `github.com/` when applicable.
    pub custom_mirror: String,
    /// Optional personal access token for requests to api.github.com only.
    #[serde(default)]
    pub api_token: String,
}

// API credentials are persisted locally, but must not appear in diagnostic
// dumps of the launcher configuration (including crash reports).
impl std::fmt::Debug for GithubConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubConfig")
            .field("source", &self.source)
            .field("custom_mirror", &self.custom_mirror)
            .field("api_token_configured", &!self.api_token.is_empty())
            .finish()
    }
}

impl Default for UpdateChannel {
    fn default() -> Self {
        UpdateChannel::Stable
    }
}

impl FromStr for UpdateChannel {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "nightly" => Ok(UpdateChannel::Nightly),
            _ => Ok(UpdateChannel::Stable),
        }
    }
}

/// Persist the selection, not the effective endpoint: clearing a personal
/// key must return Auto to the mirror without changing manual choices.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case", from = "String")]
pub enum CurseForgeSource {
    #[default]
    Auto,
    Official,
    MirrorOnly,
    Custom,
}

impl From<String> for CurseForgeSource {
    fn from(value: String) -> Self {
        // "mirror" was also the default in existing installations. Reserve a
        // distinct id for a deliberate MCIM-only selection from now on.
        match value.trim().to_ascii_lowercase().as_str() {
            "official" => Self::Official,
            "mirror_only" => Self::MirrorOnly,
            "custom" => Self::Custom,
            _ => Self::Auto,
        }
    }
}

impl CurseForgeSource {
    pub fn uses_official(self, has_personal_key: bool) -> bool {
        self == Self::Official || (self == Self::Auto && has_personal_key)
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct DownloadConfig {
    pub multi_thread: bool,
    pub max_threads: u32,
    pub auto_thread_count: bool,
    pub proxy: ProxyConfig,
    /// Opt-in automatic routing for anonymous, public image assets only.
    #[serde(default)]
    pub public_image_auto_proxy: bool,
    #[serde(default)]
    pub github: GithubConfig,
    #[serde(default)]
    pub curseforge_api_source: CurseForgeSource,
    #[serde(default)]
    pub curseforge_api_base: String,
    /// Optional personal key. Auto prefers the official API only when present.
    #[serde(default)]
    pub curseforge_api_key: String,
}

impl std::fmt::Debug for DownloadConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadConfig")
            .field("multi_thread", &self.multi_thread)
            .field("max_threads", &self.max_threads)
            .field("auto_thread_count", &self.auto_thread_count)
            .field("proxy", &self.proxy)
            .field("public_image_auto_proxy", &self.public_image_auto_proxy)
            .field("github", &self.github)
            .field("curseforge_api_source", &self.curseforge_api_source)
            .field("curseforge_api_base", &self.curseforge_api_base)
            .field(
                "curseforge_api_key_configured",
                &!self.curseforge_api_key.trim().is_empty(),
            )
            .finish()
    }
}

/// Selects which Xbox login source is used when launching Bedrock.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum LoginProvider {
    /// Select the system account when available, otherwise Bedrock Auth.
    #[default]
    Auto,
    /// Use the Windows system Xbox account.
    System,
    /// Use an account managed by BMCBL Bedrock Auth.
    BedrockAuth,
}

/// Preferred login source. The system account and credential-store state remain
/// authoritative when this preference is absent or cannot be used.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct LoginConfig {
    /// Preferred provider; actual account availability is checked at runtime.
    pub provider: LoginProvider,
}

/// Portable Bedrock Auth configuration mirrored in the main settings.
/// The credential-store device identity takes precedence when available;
/// refresh tokens and device keys remain in the operating system credential store.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct BedrockAuthConfig {
    /// Portable mirror of the Bedrock Auth device identity.
    pub device_id: String,
}

/// Unlike the colour scheme, this changes the window's entire presentation.
/// An absent field in an existing installation is not consent to switching.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Interface {
    #[default]
    PendingUpgrade,
    Ui,
    OldUi,
}

impl Interface {
    pub fn is_old(self) -> bool {
        self != Self::Ui
    }
}

pub(crate) fn persist_interface(choice: Interface) -> std::io::Result<()> {
    if choice == Interface::PendingUpgrade {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a concrete interface choice is required",
        ));
    }
    super::storage::persist_preference(|config| config.app_state.interface = choice)
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(default)]
pub struct AppStateConfig {
    pub interface: Interface,
    pub agreement_accepted_version: u32,
    pub onboarding_completed_version: u32,
    /// Only new profiles get a suggested choice. Keep it separate from permission
    /// to send, including across restarts before the guide is finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) onboarding_stats: Option<bool>,
    /// v4 及更早版本写入过的平台完成状态。只读取用于迁移，不再写回 settings.toml。
    #[serde(
        default,
        rename = "onboarding_windows_completed_version",
        skip_serializing
    )]
    pub(super) legacy_onboarding_windows_completed_version: u32,
    /// v4 及更早版本写入过的平台完成状态。只读取用于迁移，不再写回 settings.toml。
    #[serde(
        default,
        rename = "onboarding_linux_completed_version",
        skip_serializing
    )]
    pub(super) legacy_onboarding_linux_completed_version: u32,
}

/// Default UI pacing follows native VSync without a software FPS ceiling.
pub fn default_frame_rate_mode() -> String {
    "vsync".to_owned()
}

/// Default manual FPS ceiling.
pub const fn default_frame_rate_limit() -> u32 {
    120
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Launcher {
    pub debug: bool,
    /// Opt-in detailed GPUI/Nova compositor tracing, independent of the debug window.
    /// Applied at startup; older settings files default to disabled.
    #[serde(default)]
    pub gpui_trace: bool,
    /// UI pacing: vsync (native refresh), custom, or unlimited; legacy auto aliases vsync.
    #[serde(default = "default_frame_rate_mode")]
    pub frame_rate_mode: String,
    /// Custom limit (1..=1000 FPS); used only in custom mode.
    #[serde(default = "default_frame_rate_limit")]
    pub frame_rate_limit: u32,
    /// When non-zero, enables "port debug" mode (opens a debug window and binds a local TCP port).
    #[serde(default)]
    pub debug_port: u16,
    pub language: String, // "auto", "en-US", "zh-CN" 等
    #[serde(default = "default_renderer_backend")]
    pub renderer_backend: String,
    #[serde(default = "default_gpu_adapter_name")]
    pub gpu_adapter_name: String,
    /// Confirmed choice. A suggested first-run value is not consent to send.
    #[serde(default)]
    pub stats_upload: bool,
    #[serde(default = "default_telemetry_endpoint")]
    pub telemetry_endpoint: String,
    #[serde(default = "default_telemetry_key")]
    pub telemetry_key: String,
    #[serde(default = "default_error_report_sentry_enabled")]
    pub error_report_sentry_enabled: bool,
    #[serde(default = "default_error_report_sentry_dsn")]
    pub error_report_sentry_dsn: String,
    #[serde(default)]
    pub error_report_sentry_auto: bool,
    #[serde(default = "default_appx_api")]
    pub custom_appx_api: String,
    pub download: DownloadConfig,
    #[serde(default)]
    pub update_channel: UpdateChannel, // "stable" 或 "nightly"
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// Automatically check and update the shared BLoader runtime independently of launcher updates.
    #[serde(default = "default_true")]
    pub bloader_auto_update: bool,
    #[serde(default, skip_serializing)]
    pub check_on_start: bool,
    #[serde(default = "default_update_check_interval_minutes")]
    pub update_check_interval_minutes: u32,
    #[serde(default)]
    pub log_management: LogManagementConfig,
    #[cfg(target_os = "linux")]
    #[serde(default = "default_proton_gdk_source")]
    pub proton_gdk_source: String,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    pub proton_gdk_runner: String,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            debug: false,
            gpui_trace: false,
            frame_rate_mode: String::new(),
            frame_rate_limit: 0,
            debug_port: 0,
            language: String::new(),
            renderer_backend: String::new(),
            gpu_adapter_name: String::new(),
            stats_upload: false,
            telemetry_endpoint: String::new(),
            telemetry_key: String::new(),
            error_report_sentry_enabled: false,
            error_report_sentry_dsn: String::new(),
            error_report_sentry_auto: false,
            custom_appx_api: String::new(),
            download: Default::default(),
            update_channel: Default::default(),
            auto_check_updates: false,
            bloader_auto_update: true,
            check_on_start: false,
            update_check_interval_minutes: 0,
            log_management: Default::default(),
            #[cfg(target_os = "linux")]
            proton_gdk_source: String::new(),
            #[cfg(target_os = "linux")]
            proton_gdk_runner: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Config {
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    pub custom_style: CustomStyle,
    pub launcher: Launcher,
    pub game: GameConfig,
    #[serde(default)]
    pub login: LoginConfig,
    #[serde(default)]
    pub bedrock_auth: BedrockAuthConfig,
    #[serde(default)]
    pub app_state: AppStateConfig,
    /// v3 及更早版本的协议布尔状态。只读取用于迁移，不再写回 settings.toml。
    #[serde(default, skip_serializing)]
    pub agreement_accepted: bool,
}

impl Config {
    pub(crate) fn stats_choice(&self) -> bool {
        self.app_state.onboarding_stats.unwrap_or(self.launcher.stats_upload)
    }

    pub(super) fn set_stats_choice(&mut self, enabled: bool) {
        if let Some(draft) = self.app_state.onboarding_stats.as_mut() {
            *draft = enabled;
        } else {
            self.launcher.stats_upload = enabled;
        }
    }

    pub(crate) fn allows_startup_stats(&self) -> bool {
        self.launcher.stats_upload
            && self.app_state.onboarding_stats.is_none()
            && self.app_state.onboarding_completed_version >= super::onboarding::CURRENT_VERSION
            && self.app_state.agreement_accepted_version >= super::agreement::CURRENT_AGREEMENT_VERSION
    }
}

pub(super) fn normalize_language_code(lang: &str) -> String {
    let trimmed = lang.trim();
    if trimmed.eq_ignore_ascii_case("auto") || trimmed.is_empty() {
        return "auto".to_string();
    }
    trimmed.replace('_', "-")
}

pub fn normalize_renderer_backend(renderer_backend: &str) -> String {
    match renderer_backend.trim().to_ascii_lowercase().as_str() {
        "" | "auto" | "default" => "auto".to_string(),
        "gl" | "opengl" | "nova-opengl" | "nova_opengl" => {
            if cfg!(any(target_os = "windows", target_os = "linux")) {
                "opengl".to_string()
            } else {
                "auto".to_string()
            }
        }
        "vk" | "vulkan" | "nova" | "blade" | "nova-vulkan" | "nova_vulkan" => "vulkan".to_string(),
        "dx12" | "directx" | "directx12" | "d3d12" | "nova-dx12" | "nova_dx12" => {
            #[cfg(target_os = "linux")]
            {
                "auto".to_string()
            }
            #[cfg(not(target_os = "linux"))]
            {
                "dx12".to_string()
            }
        }
        "dx11" | "directx11" | "d3d11" | "nova-dx11" | "nova_dx11" => {
            #[cfg(not(target_os = "windows"))]
            {
                "auto".to_string()
            }
            #[cfg(target_os = "windows")]
            {
                "dx11".to_string()
            }
        }
        _ => "auto".to_string(),
    }
}

pub fn normalize_gpu_adapter_name(gpu_adapter_name: &str) -> String {
    let trimmed = gpu_adapter_name.trim();
    let legacy_label = trimmed.to_ascii_lowercase().replace('-', "_");
    if trimmed.is_empty()
        || matches!(
            legacy_label.as_str(),
            "auto"
                | "default"
                | "discrete"
                | "dedicated"
                | "high"
                | "high_performance"
                | "performance"
                | "dgpu"
                | "integrated"
                | "igpu"
                | "low"
                | "low_power"
                | "power_saving"
                | "powersaving"
        )
    {
        default_gpu_adapter_name()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
pub fn merge_json_values(target: &mut Value, overlay: Value) {
    match (target, overlay) {
        (Value::Object(target_map), Value::Object(overlay_map)) => {
            for (key, overlay_value) in overlay_map {
                match target_map.get_mut(&key) {
                    Some(target_value) => merge_json_values(target_value, overlay_value),
                    None => {
                        target_map.insert(key.to_string(), overlay_value);
                    }
                }
            }
        }
        (target_value, overlay_value) => {
            *target_value = overlay_value;
        }
    }
}
