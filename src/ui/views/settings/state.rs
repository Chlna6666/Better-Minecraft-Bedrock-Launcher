use gpui::{Entity, Global, ScrollHandle, SharedString, Task};
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::ui::components::input::InputState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsTab {
    Overview,
    Preview,
    Game,
    Compatibility,
    Launcher,
    #[cfg(target_os = "linux")]
    ProtonGdk,
    Customization,
    Storage,
    CloudStorage,
    Plugins,
    About,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum LauncherPanel {
    Downloads,
    Logs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginSettingsSubTab {
    Readme,
    Permissions,
    Config,
    Logs,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct PluginReadmeCacheKey {
    pub plugin_id: String,
    pub generation: u64,
    pub locale: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct PluginResourceCacheKey {
    pub plugin_id: String,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherDisplayMode {
    MinimizeOnLaunch,
    CloseOnLaunch,
    KeepVisible,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherConnectivityStatus {
    Pending,
    Loading,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct LauncherConnectivityItem {
    pub group_index: usize,
    pub item_index: usize,
    pub name: SharedString,
    pub url: SharedString,
    pub status: LauncherConnectivityStatus,
    pub latency_ms: Option<u64>,
    pub error: Option<SharedString>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub struct ProtonGdkRunnerEntry {
    pub executable: PathBuf,
    pub display_name: SharedString,
    pub source_summary: SharedString,
    pub release_tag: Option<SharedString>,
    pub asset_count: usize,
}

pub struct SettingsPageState {
    pub tab: SettingsTab,
    pub(super) page_scroll: super::page_scroll::PageScroll,
    pub(super) credits_return_to_about: bool,
    pub(super) preview_page: Option<super::preview::PreviewPage>,
    pub(crate) preview_share_import:
        Option<Entity<crate::ui::views::download::curseforge::ShareImport>>,
    pub(super) preview_dialog: Option<(super::preview::Dialog, usize)>,
    pub(super) preview_agreement_scroll: gpui::ScrollHandle,
    pub(super) expanded: std::collections::BTreeSet<&'static str>,
    pub(super) credits: bool,
    pub(super) storage: super::storage::Storage,
    pub launcher_display_mode: LauncherDisplayMode,
    pub fix_uwp_minimize: bool,
    pub keep_downloaded_packages: bool,
    pub modify_appx_manifest: bool,
    pub(crate) directory_revision: u64,
    pub(crate) storage_directories_open: bool,
    pub(crate) storage_cleanup_confirmation: Option<u64>,
    pub(crate) directory_editor: Option<super::game_directories::DirectoryEditor>,
    pub language: SharedString,
    pub renderer_backend: SharedString,
    pub gpu_adapter_name: SharedString,
    pub gpu_adapter_options: Vec<SharedString>,
    pub debug: bool,
    pub gpui_trace: bool,
    pub frame_rate_mode: SharedString,
    pub frame_rate_limit: u32,
    pub frame_rate_limit_input: Option<Entity<InputState>>,
    pub stats_upload: bool,
    pub(crate) stats_saving: bool,
    pub error_report_sentry_enabled: bool,
    pub error_report_sentry_auto: bool,
    pub update_channel_nightly: bool,
    pub auto_check_updates: bool,
    pub bloader_auto_update: bool,
    pub(crate) bloader_auto_update_saving: bool,
    pub log_retention_days: u32,
    pub log_active_file_size_mb: u32,
    pub log_max_archive_files: u32,
    pub log_max_total_size_mb: u32,
    pub log_compression_level: i32,
    pub log_advanced_open: bool,
    pub log_storage_loading: bool,
    pub log_cleanup_running: bool,
    pub log_file_count: usize,
    pub log_archive_count: usize,
    pub log_archive_bytes: u64,
    pub log_policy_saving: bool,
    pub log_pending_count: usize,
    pub log_total_bytes: u64,
    pub log_active_bytes: u64,
    pub log_previous_bytes: u64,
    pub log_oldest_archive: SharedString,
    pub download_multi_thread: bool,
    pub download_auto_thread_count: bool,
    pub download_max_threads: u32,
    pub download_proxy_type: SharedString,
    pub public_image_auto_proxy: bool,
    pub download_github_source: SharedString,
    pub download_github_custom_mirror: SharedString,
    /// Presence only: never mirror saved secret material into UI state.
    pub download_github_key_configured: bool,
    pub download_github_key_input: Option<Entity<InputState>>,
    pub download_curseforge_api_source: crate::config::settings::CurseForgeSource,
    pub download_curseforge_api_base: SharedString,
    pub download_curseforge_key_configured: bool,
    pub download_curseforge_key_input: Option<Entity<InputState>>,
    pub download_http_proxy_url: SharedString,
    pub download_socks_proxy_url: SharedString,
    pub download_curseforge_api_base_input: Option<Entity<InputState>>,
    pub download_http_proxy_url_input: Option<Entity<InputState>>,
    pub download_socks_proxy_url_input: Option<Entity<InputState>>,
    pub download_github_custom_mirror_input: Option<Entity<InputState>>,
    pub launcher_connectivity_open: bool,
    pub(crate) launcher_panel: Option<LauncherPanel>,
    pub launcher_connectivity_running: bool,
    pub launcher_connectivity_req_id: u64,
    pub launcher_connectivity_items: Vec<LauncherConnectivityItem>,
    pub launcher_connectivity_task: Option<Task<()>>,
    pub launcher_connectivity_cancel_tx: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(target_os = "linux")]
    pub proton_gdk_runners_loading: bool,
    #[cfg(target_os = "linux")]
    pub proton_gdk_runners_loaded: bool,
    #[cfg(target_os = "linux")]
    pub proton_gdk_runners_request_id: u64,
    #[cfg(target_os = "linux")]
    pub proton_gdk_runners: Arc<[ProtonGdkRunnerEntry]>,
    #[cfg(target_os = "linux")]
    pub proton_gdk_selected_runner: SharedString,
    #[cfg(target_os = "linux")]
    pub proton_gdk_source: SharedString,
    #[cfg(target_os = "linux")]
    pub proton_gdk_is_ready: bool,
    #[cfg(target_os = "linux")]
    pub(crate) proton_gdk_components: Arc<[crate::core::linux_runtime::RuntimeComponent]>,
    #[cfg(target_os = "linux")]
    pub(crate) proton_gdk_update: Option<ProtonGdkUpdateResult>,
    #[cfg(target_os = "linux")]
    pub(crate) proton_gdk_update_loading: bool,
    #[cfg(target_os = "linux")]
    pub(crate) proton_gdk_update_request_id: u64,
    pub theme_color: SharedString,
    pub background_option: SharedString,
    pub local_image_path: SharedString,
    pub network_image_url: SharedString,
    pub background_opacity_preview: f32,
    pub background_opacity: f32,
    pub background_blur_preview: f32,
    pub background_blur: f32,
    pub glass_material: crate::config::settings::GlassMaterial,
    pub chrome_blur: crate::config::settings::ChromeBlur,
    pub chrome_blur_preview: crate::config::settings::ChromeBlur,
    pub font_source: SharedString,
    pub local_font_path: SharedString,
    pub local_font_family: SharedString,
    pub system_font_family: SharedString,
    pub network_image_refresh_nonce: u64,
    pub network_image_refreshing: bool,
    pub network_image_refresh_started_at: Option<Instant>,
    pub network_image_refresh_target_url: SharedString,
    pub show_launch_animation: bool,
    pub theme_color_input: Option<Entity<InputState>>,
    pub local_image_path_input: Option<Entity<InputState>>,
    pub network_image_url_input: Option<Entity<InputState>>,
    pub background_dialog_open: bool,
    pub theme_color_picker_popup_open: bool,
    pub theme_color_picker_drag_target: SharedString,
    pub theme_color_picker_drag_origin_x: f32,
    pub theme_color_picker_drag_origin_y: f32,
    pub theme_color_picker_drag_origin_hue: f32,
    pub theme_color_picker_drag_origin_saturation: f32,
    pub theme_color_picker_drag_origin_value: f32,
    pub theme_color_picker_drag_origin_alpha: f32,
    pub theme_color_picker_popup_anchor_x: f32,
    pub theme_color_picker_popup_anchor_y: f32,
    pub theme_color_persist_revision: u64,
    pub theme_color_persist_task_running: bool,
    pub about_sponsors_open: bool,
    pub about_sponsors_loading: bool,
    pub about_sponsors_error: Option<SharedString>,
    pub about_sponsors: std::rc::Rc<[AboutSponsorEntry]>,
    pub about_sponsors_page: usize,
    pub about_sponsors_page_size: usize,
    pub about_sponsors_skeleton_phase: u8,
    pub about_sponsors_req_id: u64,
    pub about_dependencies_open: bool,
    pub about_dependencies_dismiss: crate::ui::components::modal::DismissHandle,
    pub about_dependencies_scroll_handle: ScrollHandle,
    pub about_agreement_open: bool,
    pub about_agreement_scroll_handle: ScrollHandle,
    pub font_restart_confirm_open: bool,
    pub selected_plugin_id: Option<SharedString>,
    pub(crate) plugin_uninstall_confirmation: Option<(String, String)>,
    pub(crate) plugin_list_actions_open: bool,
    pub plugin_sub_tab: PluginSettingsSubTab,
    pub plugin_detail_scroll: ScrollHandle,
    pub plugin_config_draft: SharedString,
    pub plugin_config_loaded_for: Option<SharedString>,
    pub plugin_config_inputs: BTreeMap<String, Entity<InputState>>,
    pub plugin_config_inputs_for: Option<SharedString>,
    pub plugin_cached_generation: u64,
    pub plugin_cached_locale: SharedString,
    pub plugin_readme_cache:
        BTreeMap<PluginReadmeCacheKey, Option<Arc<crate::ui::components::markdown::Document>>>,
    pub plugin_config_cache: BTreeMap<PluginResourceCacheKey, Option<String>>,
    pub(super) plugin_config_schema_cache:
        BTreeMap<PluginResourceCacheKey, Option<Arc<super::plugins::PluginConfigSchema>>>,
    pub loaded: bool,
}

#[derive(Clone, Debug)]
pub struct AboutSponsorEntry {
    pub user_id: SharedString,
    pub name: SharedString,
    pub avatar_url: SharedString,
    pub all_sum_amount: SharedString,
}

impl Default for SettingsPageState {
    fn default() -> Self {
        let mut state = Self::unconfigured();
        state.apply_config_values(&crate::config::settings::default_config());
        state.loaded = false;
        state
    }
}

impl Global for SettingsPageState {}

impl SettingsPageState {
    pub(super) fn scroll_scope(&self) -> super::page_scroll::Scope {
        use super::page_scroll::Scope;
        if self.tab == SettingsTab::Overview {
            Scope::Overview
        } else if (self.tab == SettingsTab::About && self.credits)
            || (self.tab == SettingsTab::Plugins && self.selected_plugin_id.is_some())
        {
            Scope::Nested
        } else {
            Scope::Detail
        }
    }

    fn unconfigured() -> Self {
        Self {
            tab: SettingsTab::Overview,
            page_scroll: Default::default(),
            credits_return_to_about: false,
            preview_page: None,
            preview_share_import: None,
            preview_dialog: None,
            preview_agreement_scroll: gpui::ScrollHandle::new(),
            expanded: Default::default(),
            credits: false,
            storage: Default::default(),
            launcher_display_mode: LauncherDisplayMode::KeepVisible,
            fix_uwp_minimize: false,
            keep_downloaded_packages: false,
            modify_appx_manifest: false,
            directory_revision: 0,
            storage_directories_open: false,
            storage_cleanup_confirmation: None,
            directory_editor: None,
            language: SharedString::from(""),
            renderer_backend: SharedString::from(""),
            gpu_adapter_name: SharedString::from(""),
            gpu_adapter_options: Vec::new(),
            debug: false,
            gpui_trace: false,
            frame_rate_mode: SharedString::from("vsync"),
            frame_rate_limit: 120,
            frame_rate_limit_input: None,
            stats_upload: false,
            stats_saving: false,
            error_report_sentry_enabled: false,
            error_report_sentry_auto: false,
            update_channel_nightly: false,
            auto_check_updates: false,
            bloader_auto_update: true,
            bloader_auto_update_saving: crate::ui::views::settings::bloader_preference::pending(),
            log_retention_days: 7,
            log_active_file_size_mb: 16,
            log_max_archive_files: 64,
            log_max_total_size_mb: 256,
            log_compression_level: 3,
            log_advanced_open: false,
            log_storage_loading: false,
            log_cleanup_running: false,
            log_file_count: 0,
            log_archive_count: 0,
            log_archive_bytes: 0,
            log_policy_saving: false,
            log_pending_count: 0,
            log_total_bytes: 0,
            log_active_bytes: 0,
            log_previous_bytes: 0,
            log_oldest_archive: SharedString::from(""),
            download_multi_thread: false,
            download_auto_thread_count: false,
            download_max_threads: 1,
            download_proxy_type: SharedString::from(""),
            public_image_auto_proxy: false,
            download_github_source: SharedString::from(""),
            download_github_custom_mirror: SharedString::from(""),
            download_github_key_configured: false,
            download_github_key_input: None,
            download_curseforge_api_source: Default::default(),
            download_curseforge_api_base: SharedString::from(""),
            download_curseforge_key_configured: false,
            download_curseforge_key_input: None,
            download_http_proxy_url: SharedString::from(""),
            download_socks_proxy_url: SharedString::from(""),
            download_curseforge_api_base_input: None,
            download_http_proxy_url_input: None,
            download_socks_proxy_url_input: None,
            download_github_custom_mirror_input: None,
            launcher_connectivity_open: false,
            launcher_panel: None,
            launcher_connectivity_running: false,
            launcher_connectivity_req_id: 0,
            launcher_connectivity_items: Vec::new(),
            launcher_connectivity_task: None,
            launcher_connectivity_cancel_tx: None,
            #[cfg(target_os = "linux")]
            proton_gdk_runners_loading: false,
            #[cfg(target_os = "linux")]
            proton_gdk_runners_loaded: false,
            #[cfg(target_os = "linux")]
            proton_gdk_runners_request_id: 0,
            #[cfg(target_os = "linux")]
            proton_gdk_runners: Arc::from(Vec::<ProtonGdkRunnerEntry>::new()),
            #[cfg(target_os = "linux")]
            proton_gdk_selected_runner: SharedString::from(""),
            #[cfg(target_os = "linux")]
            proton_gdk_source: SharedString::from(""),
            #[cfg(target_os = "linux")]
            proton_gdk_is_ready: false,
            #[cfg(target_os = "linux")]
            proton_gdk_components: Arc::from([]),
            #[cfg(target_os = "linux")]
            proton_gdk_update: None,
            #[cfg(target_os = "linux")]
            proton_gdk_update_loading: false,
            #[cfg(target_os = "linux")]
            proton_gdk_update_request_id: 0,
            theme_color: SharedString::from(""),
            background_option: SharedString::from(""),
            local_image_path: SharedString::from(""),
            network_image_url: SharedString::from(""),
            background_opacity_preview: crate::config::settings::default_background_opacity(),
            background_opacity: crate::config::settings::default_background_opacity(),
            background_blur_preview: 0.0,
            background_blur: 0.0,
            glass_material: crate::config::settings::GlassMaterial::Off,
            chrome_blur: Default::default(),
            chrome_blur_preview: Default::default(),
            font_source: SharedString::from(""),
            local_font_path: SharedString::from(""),
            local_font_family: SharedString::from(""),
            system_font_family: SharedString::from(""),
            network_image_refresh_nonce: 0,
            network_image_refreshing: false,
            network_image_refresh_started_at: None,
            network_image_refresh_target_url: SharedString::from(""),
            show_launch_animation: false,
            theme_color_input: None,
            local_image_path_input: None,
            network_image_url_input: None,
            background_dialog_open: false,
            theme_color_picker_popup_open: false,
            theme_color_picker_drag_target: SharedString::from(""),
            theme_color_picker_drag_origin_x: 0.0,
            theme_color_picker_drag_origin_y: 0.0,
            theme_color_picker_drag_origin_hue: 0.0,
            theme_color_picker_drag_origin_saturation: 0.0,
            theme_color_picker_drag_origin_value: 0.0,
            theme_color_picker_drag_origin_alpha: 1.0,
            theme_color_picker_popup_anchor_x: 0.0,
            theme_color_picker_popup_anchor_y: 0.0,
            theme_color_persist_revision: 0,
            theme_color_persist_task_running: false,
            about_sponsors_open: false,
            about_sponsors_loading: false,
            about_sponsors_error: None,
            about_sponsors: Default::default(),
            about_sponsors_page: 0,
            about_sponsors_page_size: 60,
            about_sponsors_skeleton_phase: 0,
            about_sponsors_req_id: 0,
            about_dependencies_open: false,
            about_dependencies_dismiss: crate::ui::components::modal::DismissHandle::new(),
            about_dependencies_scroll_handle: ScrollHandle::new(),
            about_agreement_open: false,
            about_agreement_scroll_handle: ScrollHandle::new(),
            font_restart_confirm_open: false,
            selected_plugin_id: None,
            plugin_uninstall_confirmation: None,
            plugin_list_actions_open: false,
            plugin_sub_tab: PluginSettingsSubTab::Readme,
            plugin_detail_scroll: ScrollHandle::new(),
            plugin_config_draft: SharedString::from(""),
            plugin_config_loaded_for: None,
            plugin_config_inputs: BTreeMap::new(),
            plugin_config_inputs_for: None,
            plugin_cached_generation: 0,
            plugin_cached_locale: SharedString::from(""),
            plugin_readme_cache: BTreeMap::new(),
            plugin_config_cache: BTreeMap::new(),
            plugin_config_schema_cache: BTreeMap::new(),
            loaded: false,
        }
    }

    pub fn from_config(config: &crate::config::settings::Config) -> Self {
        let mut state = Self::unconfigured();
        state.apply_config(config);
        state
    }

    pub fn apply_config(&mut self, config: &crate::config::settings::Config) {
        self.apply_config_values(config);
        self.loaded = true;
    }

    fn apply_config_values(&mut self, config: &crate::config::settings::Config) {
        self.debug = config.launcher.debug;
        self.gpui_trace = config.launcher.gpui_trace;
        self.frame_rate_mode = SharedString::from(crate::frame_rate::normalized_mode(
            &config.launcher.frame_rate_mode,
        ));
        self.frame_rate_limit = config.launcher.frame_rate_limit.clamp(1, 1000);
        self.stats_upload = config.stats_choice();
        self.error_report_sentry_enabled = config.launcher.error_report_sentry_enabled;
        self.error_report_sentry_auto = config.launcher.error_report_sentry_auto;
        self.update_channel_nightly = matches!(
            config.launcher.update_channel,
            crate::config::settings::UpdateChannel::Nightly
        );
        self.auto_check_updates = config.launcher.auto_check_updates;
        self.bloader_auto_update = config.launcher.bloader_auto_update;
        let log_management = config.launcher.log_management.normalized();
        self.log_retention_days = log_management.retention_days;
        self.log_active_file_size_mb = log_management.active_file_size_mb;
        self.log_max_archive_files = log_management.max_archive_files;
        self.log_max_total_size_mb = log_management.max_total_size_mb;
        self.log_compression_level = log_management.compression_level;
        self.renderer_backend = SharedString::from(
            crate::config::settings::normalize_renderer_backend(&config.launcher.renderer_backend),
        );
        self.gpu_adapter_name = SharedString::from(
            crate::config::settings::normalize_gpu_adapter_name(&config.launcher.gpu_adapter_name),
        );
        self.download_multi_thread = config.launcher.download.multi_thread;
        self.download_auto_thread_count = config.launcher.download.auto_thread_count;
        self.download_max_threads = config.launcher.download.max_threads.clamp(1, 256);
        self.public_image_auto_proxy = config.launcher.download.public_image_auto_proxy;
        self.download_proxy_type =
            SharedString::from(match config.launcher.download.proxy.proxy_type {
                crate::config::settings::ProxyType::None => "none",
                crate::config::settings::ProxyType::System => "system",
                crate::config::settings::ProxyType::Http => "http",
                crate::config::settings::ProxyType::Socks5 => "socks5",
            });
        self.download_github_source =
            SharedString::from(match config.launcher.download.github.source {
                crate::config::settings::GithubSource::Auto => "auto",
                crate::config::settings::GithubSource::Direct => "direct",
                crate::config::settings::GithubSource::Custom => "custom",
            });
        self.download_github_custom_mirror =
            SharedString::from(config.launcher.download.github.custom_mirror.clone());
        self.download_github_key_configured = !config.launcher.download.github.api_token.is_empty();
        self.download_curseforge_api_source = config.launcher.download.curseforge_api_source;
        self.download_curseforge_api_base =
            SharedString::from(config.launcher.download.curseforge_api_base.clone());
        self.download_curseforge_key_configured = !config
            .launcher
            .download
            .curseforge_api_key
            .trim()
            .is_empty();
        self.download_http_proxy_url =
            SharedString::from(config.launcher.download.proxy.http_proxy_url.clone());
        self.download_socks_proxy_url =
            SharedString::from(config.launcher.download.proxy.socks_proxy_url.clone());
        self.launcher_connectivity_open = false;
        self.launcher_connectivity_running = false;
        self.launcher_connectivity_req_id = 0;
        self.launcher_connectivity_items.clear();
        #[cfg(target_os = "linux")]
        {
            self.proton_gdk_runners_loaded = false;
            self.proton_gdk_source = SharedString::from(config.launcher.proton_gdk_source.clone());
            self.proton_gdk_selected_runner =
                SharedString::from(config.launcher.proton_gdk_runner.clone());
        }
        self.theme_color = SharedString::from(config.custom_style.theme_color.clone());
        self.background_option = SharedString::from(config.custom_style.background_option.clone());
        self.local_image_path = SharedString::from(config.custom_style.local_image_path.clone());
        self.network_image_url = SharedString::from(config.custom_style.network_image_url.clone());
        let font_source =
            crate::config::settings::normalize_font_source(&config.custom_style.font_source);
        let font_source = if font_source == crate::config::settings::FONT_SOURCE_SYSTEM
            && !crate::utils::font_settings::is_system_font_family(
                &config.custom_style.system_font_family,
            ) {
            crate::config::settings::FONT_SOURCE_DEFAULT.to_string()
        } else {
            font_source
        };
        self.font_source = SharedString::from(font_source);
        self.local_font_path = SharedString::from(config.custom_style.local_font_path.clone());
        self.local_font_family = SharedString::from(config.custom_style.local_font_family.clone());
        self.system_font_family =
            SharedString::from(config.custom_style.system_font_family.clone());
        self.background_opacity = crate::config::settings::clamp_background_opacity(
            config.custom_style.background_opacity,
        );
        self.background_opacity_preview = self.background_opacity;
        let background_blur =
            crate::config::settings::clamp_background_blur(config.custom_style.background_blur);
        self.background_blur_preview = background_blur;
        self.background_blur = background_blur;
        self.glass_material = config.custom_style.chrome_material();
        self.chrome_blur = config.custom_style.chrome_blur;
        self.chrome_blur_preview = self.chrome_blur;
        self.network_image_refresh_nonce = 0;
        self.network_image_refreshing = false;
        self.network_image_refresh_started_at = None;
        self.network_image_refresh_target_url = SharedString::from("");
        self.show_launch_animation = config.custom_style.show_launch_animation;
        self.keep_downloaded_packages = config.game.keep_downloaded_game_package;
        self.fix_uwp_minimize = config.game.uwp_minimize_fix;
        self.modify_appx_manifest = config.game.modify_appx_manifest;
        self.language = SharedString::from(config.launcher.language.clone());
        self.launcher_display_mode = match config.game.launcher_visibility.as_str() {
            "keep" => LauncherDisplayMode::KeepVisible,
            "close" => LauncherDisplayMode::CloseOnLaunch,
            _ => LauncherDisplayMode::MinimizeOnLaunch,
        };
        self.font_restart_confirm_open = false;
    }

    pub fn open_font_restart_confirm(&mut self) {
        self.font_restart_confirm_open = true;
    }

    pub fn close_font_restart_confirm(&mut self) {
        self.font_restart_confirm_open = false;
    }

    pub fn open_about_dependencies(&mut self) {
        self.about_dependencies_open = true;
        self.about_dependencies_dismiss = crate::ui::components::modal::DismissHandle::new();
        self.about_dependencies_scroll_handle = ScrollHandle::new();
    }

    pub fn close_about_dependencies(&mut self) {
        self.about_dependencies_open = false;
    }

    pub fn release_launcher_connectivity_state(&mut self) {
        self.launcher_connectivity_open = false;
        self.launcher_connectivity_running = false;
        self.launcher_connectivity_req_id = self.launcher_connectivity_req_id.saturating_add(1);
        if let Some(cancel_tx) = self.launcher_connectivity_cancel_tx.take() {
            let _ = cancel_tx.send(true);
        }
        self.launcher_connectivity_items.clear();
        self.launcher_connectivity_task = None;
    }

    pub(super) fn background_preview_changed(&self) -> bool {
        let blur = crate::config::settings::clamp_background_blur(self.background_blur_preview);
        let opacity =
            crate::config::settings::clamp_background_opacity(self.background_opacity_preview);
        (self.background_blur - blur).abs() > f32::EPSILON
            || (self.background_opacity - opacity).abs() > f32::EPSILON
    }

    pub fn has_releasable_route_state(&self) -> bool {
        self.background_preview_changed()
            || self.preview_page.is_some()
            || self.frame_rate_limit_input.is_some()
            || self.download_curseforge_api_base_input.is_some()
            || self.download_http_proxy_url_input.is_some()
            || self.download_socks_proxy_url_input.is_some()
            || self.download_github_custom_mirror_input.is_some()
            || self.download_github_key_input.is_some()
            || self.download_curseforge_key_input.is_some()
            || self.launcher_connectivity_open
            || self.launcher_panel.is_some()
            || self.launcher_connectivity_running
            || self.launcher_connectivity_cancel_tx.is_some()
            || !self.launcher_connectivity_items.is_empty()
            || self.launcher_connectivity_task.is_some()
            || self.theme_color_input.is_some()
            || self.local_image_path_input.is_some()
            || self.network_image_url_input.is_some()
            || self.background_dialog_open
            || self.theme_color_picker_popup_open
            || !self.theme_color_picker_drag_target.as_ref().is_empty()
            || self.network_image_refreshing
            || self.network_image_refresh_started_at.is_some()
            || !self.network_image_refresh_target_url.as_ref().is_empty()
            || self.about_sponsors_open
            || self.about_sponsors_loading
            || self.about_sponsors_error.is_some()
            || !self.about_sponsors.is_empty()
            || self.about_sponsors_page != 0
            || self.about_sponsors_skeleton_phase != 0
            || self.about_dependencies_open
            || self.about_agreement_open
            || self.font_restart_confirm_open
            || self.selected_plugin_id.is_some()
            || self.plugin_sub_tab != PluginSettingsSubTab::Readme
            || !self.plugin_config_draft.as_ref().is_empty()
            || self.plugin_config_loaded_for.is_some()
            || !self.plugin_config_inputs.is_empty()
            || self.plugin_config_inputs_for.is_some()
            || self.plugin_cached_generation != 0
            || !self.plugin_cached_locale.as_ref().is_empty()
            || !self.plugin_readme_cache.is_empty()
            || !self.plugin_config_cache.is_empty()
            || !self.plugin_config_schema_cache.is_empty()
    }

    pub fn release_route_state(&mut self) {
        if let Some(cancel_tx) = self.launcher_connectivity_cancel_tx.take() {
            let _ = cancel_tx.send(true);
        }
        self.launcher_panel = None;
        self.preview_page = None;
        self.preview_dialog = None;
        self.preview_share_import = None;
        self.frame_rate_limit_input = None;
        self.download_curseforge_api_base_input = None;
        self.download_http_proxy_url_input = None;
        self.download_socks_proxy_url_input = None;
        self.download_github_custom_mirror_input = None;
        self.download_github_key_input = None;
        self.download_curseforge_key_input = None;
        self.launcher_connectivity_open = false;
        self.launcher_connectivity_running = false;
        self.launcher_connectivity_req_id = self.launcher_connectivity_req_id.saturating_add(1);
        self.launcher_connectivity_items.clear();
        self.launcher_connectivity_task = None;
        self.theme_color_input = None;
        self.local_image_path_input = None;
        self.network_image_url_input = None;
        self.background_dialog_open = false;
        self.theme_color_picker_popup_open = false;
        self.theme_color_picker_drag_target = SharedString::from("");
        self.network_image_refreshing = false;
        self.network_image_refresh_started_at = None;
        self.network_image_refresh_target_url = SharedString::from("");
        self.about_sponsors_open = false;
        self.about_sponsors_loading = false;
        self.about_sponsors_error = None;
        self.about_sponsors = Default::default();
        self.about_sponsors_page = 0;
        self.about_sponsors_skeleton_phase = 0;
        self.about_sponsors_req_id = self.about_sponsors_req_id.saturating_add(1);
        self.about_dependencies_open = false;
        self.about_agreement_open = false;
        self.font_restart_confirm_open = false;
        self.selected_plugin_id = None;
        self.plugin_sub_tab = PluginSettingsSubTab::Readme;
        self.plugin_detail_scroll = ScrollHandle::new();
        self.plugin_config_draft = SharedString::from("");
        self.plugin_config_loaded_for = None;
        self.plugin_config_inputs.clear();
        self.plugin_config_inputs_for = None;
        self.plugin_cached_generation = 0;
        self.plugin_cached_locale = SharedString::from("");
        self.plugin_readme_cache.clear();
        self.plugin_config_cache.clear();
        self.plugin_config_schema_cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{LauncherDisplayMode, SettingsPageState};

    #[test]
    fn font_restart_confirm_can_open_and_close() {
        let mut state = SettingsPageState::default();

        assert!(!state.font_restart_confirm_open);

        state.open_font_restart_confirm();
        assert!(state.font_restart_confirm_open);

        state.close_font_restart_confirm();
        assert!(!state.font_restart_confirm_open);
    }

    #[test]
    fn about_dependencies_modal_can_open_and_close() {
        let mut state = SettingsPageState::default();

        assert!(!state.about_dependencies_open);

        state.open_about_dependencies();
        assert!(state.about_dependencies_open);

        state.close_about_dependencies();
        assert!(!state.about_dependencies_open);
    }

    #[test]
    fn default_settings_state_has_no_releasable_route_state() {
        let state = SettingsPageState::default();

        assert!(!state.has_releasable_route_state());
    }

    #[test]
    fn modal_state_forces_settings_route_release() {
        let mut state = SettingsPageState::default();
        state.open_font_restart_confirm();

        assert!(state.has_releasable_route_state());
    }

    #[test]
    fn default_state_uses_config_defaults_without_marking_loaded() {
        let config = crate::config::settings::default_config();
        let state = SettingsPageState::default();

        assert!(!state.loaded);
        assert_eq!(
            state.keep_downloaded_packages,
            config.game.keep_downloaded_game_package
        );
        assert_eq!(state.modify_appx_manifest, config.game.modify_appx_manifest);
        assert_eq!(state.auto_check_updates, config.launcher.auto_check_updates);
        assert_eq!(state.bloader_auto_update, config.launcher.bloader_auto_update);
        assert_eq!(state.theme_color.as_ref(), config.custom_style.theme_color);
        assert_eq!(
            state.background_option.as_ref(),
            config.custom_style.background_option
        );
        assert_eq!(
            state.launcher_display_mode,
            LauncherDisplayMode::KeepVisible
        );
    }
}

impl SettingsPageState {
    pub(crate) fn preview_dialog_open(&self) -> bool {
        self.tab == SettingsTab::Preview && self.preview_dialog.is_some()
    }

    pub(crate) fn preview_dialog_projection(&self) -> Option<u64> {
        use std::hash::Hash as _;
        if self.tab != SettingsTab::Preview {
            return None;
        }
        self.preview_dialog.map(|dialog| {
            let mut projection = gpui::RenderFingerprint::new();
            dialog.hash(&mut projection);
            projection.value()
        })
    }
}
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProtonGdkUpdateStatus {
    Current,
    Available,
    InstalledLater,
    NotInstalled,
    Unknown,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(crate) struct ProtonGdkUpdateResult {
    pub(crate) source: String,
    pub(crate) runner_path: String,
    pub(crate) installed: Option<String>,
    pub(crate) latest: Option<String>,
    pub(crate) status: ProtonGdkUpdateStatus,
}
