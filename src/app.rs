#![cfg_attr(
    windows,
    expect(
        unsafe_code,
        reason = "Windows shell identity API consumes a process-lifetime UTF-16 pointer"
    )
)]

#[cfg(target_os = "linux")]
mod linux_desktop;

use crate::http::gpui_client::create;
use crate::i18n::Locale;
use crate::launch::LaunchMode;
use crate::ui::state::i18n::{I18n, LanguageController};
use anyhow::Result;
use gpui::*;
use std::env;
use std::process;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

pub const APP_ID: &str = "com.bmcbl.app";
const STARTUP_WARMUP_DELAY: Duration = Duration::from_millis(1500);

/// Keystroke that opens the debug window immediately while debug logging is enabled.
///
/// The debug window also opens automatically, but only once the main window is
/// actually on screen. A second window means a second nova renderer, and creating it
/// while the main window is still starting competes with the main window's own first
/// frame, so this shortcut exists for opening it deliberately instead of waiting.
const DEBUG_WINDOW_KEYSTROKE: &str = "f12";

/// How long to wait for the main window to become visible before giving up on the
/// automatic debug window.
const DEBUG_WINDOW_VISIBLE_WAIT_TIMEOUT: Duration = Duration::from_secs(20);
/// Poll interval used while waiting for the main window to become visible.
const DEBUG_WINDOW_VISIBLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Settle delay applied after the main window becomes visible, so the debug window's
/// renderer does not land in the same moment the main window finishes revealing itself.
const DEBUG_WINDOW_VISIBLE_SETTLE_DELAY: Duration = Duration::from_millis(500);

actions!(debug_window, [OpenDebugWindow]);

pub(crate) struct AppBootstrap {
    debug_enabled: bool,
    gpui_trace_enabled: bool,
    theme_color_hex: String,
    theme_mode: String,
    initial_locale: Locale,
    renderer_backend: gpui::RendererBackend,
    gpu_adapter_name: Option<String>,
    startup_check_updates: bool,
    agreement_accepted: bool,
    agreement_in_onboarding: bool,
    onboarding_completed: bool,
    onboarding_system_locale: crate::i18n::Locale,
    #[cfg(windows)]
    storage_migration: Option<crate::utils::file_ops::windows::StorageMigration>,
    launch_mode: LaunchMode,
    font_source: String,
    local_font_path: String,
    local_font_family: String,
    system_font_family: String,
    config: crate::config::settings::Config,
}

impl AppBootstrap {
    pub(crate) async fn from_config(
        config: crate::config::settings::Config,
        launch_mode: LaunchMode,
        #[cfg(windows)] storage_migration: Option<
            crate::utils::file_ops::windows::StorageMigration,
        >,
    ) -> Self {
        let system_language = crate::utils::system_info::system_language();
        let onboarding_system_locale = crate::i18n::Locale::from_code(&system_language).unwrap_or(crate::i18n::Locale::EnUs);
        let initial_locale = crate::ui::state::i18n::startup_locale(
            &config.launcher.language,
            &system_language,
        );

        let renderer_backend = renderer_backend_from_config(&config.launcher.renderer_backend);
        let gpu_adapter_name =
            gpu_adapter_name_from_config(renderer_backend, &config.launcher.gpu_adapter_name);

        // Legacy agreement/onboarding migration may read, flush, and remove files. Resolve it on
        // the blocking pool before GPUI takes ownership of the foreground thread; UI globals below
        // then initialize from these in-memory booleans only.
        let config_agreement_fallback = config.app_state.agreement_accepted_version;
        let startup_gate_state = crate::tasks::runtime::blocking::run_io(move || {
            (
                crate::config::agreement::accepted_agreement_version().unwrap_or_else(|error| {
                    warn!(%error, "failed to read the accepted agreement version");
                    config_agreement_fallback
                }),
                crate::config::onboarding::is_complete(),
            )
        });
        let (gpu_adapter_name, startup_gate_state) =
            tokio::join!(gpu_adapter_name, startup_gate_state);
        let (agreement_version, onboarding_completed) = match startup_gate_state {
            Ok(state) => state,
            Err(error) => {
                warn!(%error, "failed to resolve startup agreement/onboarding state");
                (
                    config.app_state.agreement_accepted_version,
                    config.app_state.onboarding_completed_version
                        >= crate::config::onboarding::CURRENT_VERSION,
                )
            }
        };

        Self {
            debug_enabled: config.launcher.debug,
            gpui_trace_enabled: config.launcher.gpui_trace,
            theme_color_hex: config.custom_style.theme_color.clone(),
            theme_mode: config.custom_style.theme_mode.clone(),
            initial_locale,
            renderer_backend,
            gpu_adapter_name,
            startup_check_updates: config.launcher.auto_check_updates,
            agreement_accepted: agreement_version >= crate::config::agreement::CURRENT_AGREEMENT_VERSION,
            agreement_in_onboarding: cfg!(any(target_os = "windows", target_os = "linux"))
                && agreement_version == 0 && !onboarding_completed,
            onboarding_completed,
            onboarding_system_locale,
            #[cfg(windows)]
            storage_migration,
            launch_mode,
            font_source: config.custom_style.font_source.clone(),
            local_font_path: config.custom_style.local_font_path.clone(),
            local_font_family: config.custom_style.local_font_family.clone(),
            system_font_family: config.custom_style.system_font_family.clone(),
            config,
        }
    }
}

pub(crate) fn renderer_backend_from_config(renderer_backend: &str) -> gpui::RendererBackend {
    let normalized = crate::config::settings::normalize_renderer_backend(renderer_backend);
    let configured = normalized
        .parse::<gpui::RendererBackend>()
        .unwrap_or_default();

    // An older full build can leave a preference for a backend that a DX11-only
    // distribution does not ship. Keep the preference on disk for optional builds.
    #[cfg(target_os = "windows")]
    if !gpui::RendererBackend::available_backends().contains(&configured) {
        return gpui::RendererBackend::NovaDx11;
    }

    match configured {
        #[cfg(not(target_os = "windows"))]
        gpui::RendererBackend::Auto => gpui::RendererBackend::platform_default(),
        backend => backend,
    }
}

async fn gpu_adapter_name_from_config(
    renderer_backend: gpui::RendererBackend,
    gpu_adapter_name: &str,
) -> Option<String> {
    let gpu_adapter_name = crate::config::settings::normalize_gpu_adapter_name(gpu_adapter_name);
    if gpu_adapter_name == crate::config::settings::default_gpu_adapter_name() {
        return None;
    }

    let adapters = match crate::tasks::runtime::blocking::run_io(move || {
        gpui_platform::enumerate_gpu_adapters(renderer_backend)
    })
    .await
    {
        Ok(adapters) => adapters,
        Err(error) => {
            warn!(
                ?error,
                gpu_adapter_name = %gpu_adapter_name,
                "failed to enumerate GPU adapters; resetting configured adapter to automatic selection"
            );
            reset_gpu_adapter_name_to_auto(&gpu_adapter_name);
            return None;
        }
    };

    if adapters.iter().any(|adapter| {
        adapter
            .name
            .trim()
            .eq_ignore_ascii_case(gpu_adapter_name.as_str())
    }) {
        return Some(gpu_adapter_name);
    }

    let available_gpu_adapters = adapters
        .iter()
        .map(|adapter| adapter.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    warn!(
        gpu_adapter_name = %gpu_adapter_name,
        available_gpu_adapters = %available_gpu_adapters,
        "configured GPU adapter is unavailable; resetting to automatic selection"
    );
    reset_gpu_adapter_name_to_auto(&gpu_adapter_name);
    None
}

fn reset_gpu_adapter_name_to_auto(gpu_adapter_name: &str) {
    let default_gpu_adapter_name = crate::config::settings::default_gpu_adapter_name();
    if let Err(error) = crate::config::settings::update(|config| {
        config.launcher.gpu_adapter_name = default_gpu_adapter_name;
    }) {
        warn!(
            ?error,
            gpu_adapter_name = %gpu_adapter_name,
            "failed to persist GPU adapter automatic reset"
        );
    }
}

fn application_default_font(bootstrap: &AppBootstrap) -> gpui::DefaultFontConfig {
    crate::utils::font_settings::resolve_config(
        &bootstrap.font_source,
        &bootstrap.local_font_path,
        &bootstrap.local_font_family,
        &bootstrap.system_font_family,
    )
}

fn gpu_power_preference_for_adapter(gpu_adapter_name: Option<&str>) -> gpui::GpuPowerPreference {
    if gpu_adapter_name.is_some() {
        gpui::GpuPowerPreference::HighPerformance
    } else {
        gpui::GpuPowerPreference::AutoLowPower
    }
}

fn image_pipeline_config() -> gpui::ImagePipelineConfig {
    let mut animated = gpui::AnimatedImageConfig::default();
    animated.play = true;
    animated.max_gpu_frame_slots = 3;
    animated.max_fps = 90.0;
    animated.inactive_max_fps = 1.0;
    animated.prefetch_frames = 4;
    animated.max_resident_frames = 16;

    let mut config = gpui::ImagePipelineConfig::default();
    config.animated = animated;
    config.bounds_policy = gpui::ImageBoundsPolicy::Visible;
    config.trim_memory_on_hidden = true;
    config.slow_image_threshold = Duration::from_millis(16);
    config.slow_upload_bytes = 8 * 1024 * 1024;
    config.slow_upload_threshold = Duration::from_millis(4);
    config
}

#[derive(Default)]
pub(crate) struct AppSubscriptions {
    window_close: Option<Subscription>,
    _memory_maintenance: Option<Task<()>>,
}

impl Global for AppSubscriptions {}

#[cfg(windows)]
fn configure_platform_identity() {
    use std::ffi::OsStr;
    #[cfg(target_os = "windows")]
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = OsStr::new(APP_ID)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `wide` is NUL-terminated and remains alive for the duration of the call.
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(wide.as_ptr()));
    }
}

#[cfg(not(windows))]
fn configure_platform_identity() {}

pub(crate) fn run(bootstrap: AppBootstrap) -> Result<()> {
    configure_platform_identity();
    let io_handle = crate::tasks::runtime::io_handle().map_err(anyhow::Error::msg)?;

    let fps_override = crate::startup_args::frame_rate_override();
    let frame_mode =
        crate::frame_rate::effective_mode(&bootstrap.config.launcher.frame_rate_mode, fps_override);
    let frame_fps =
        crate::frame_rate::effective_fps(bootstrap.config.launcher.frame_rate_limit, fps_override);
    // All BMCBL windows share one default frame clock; frame requests still
    // coalesce per window. Only unlimited selects Immediate before GPU creation.
    gpui::set_default_frame_clock(crate::frame_rate::frame_clock(frame_mode, frame_fps));
    let renderer_options = gpui::RendererOptions {
        present_mode: crate::frame_rate::renderer_present_mode(frame_mode, bootstrap.renderer_backend),
        backend: bootstrap.renderer_backend,
        adapter_name: bootstrap.gpu_adapter_name.clone(),
        power_preference: gpu_power_preference_for_adapter(bootstrap.gpu_adapter_name.as_deref()),
        pipeline_cache_dir: Some(crate::utils::file_ops::cache_subdir("gpu/pipelines")),
        // Detailed GPU compositor diagnostics are an explicit application
        // setting, not the general debug-window flag.
        frame_metrics: bootstrap.gpui_trace_enabled,
        ..gpui::RendererOptions::default()
    };
    let image_pipeline = image_pipeline_config();
    let default_font = application_default_font(&bootstrap);
    let launch = move |cx: &mut App| {
        crate::utils::ui_thread::mark_event_loop_thread();
        let launch_started_at = Instant::now();
        gpui_tokio::init_from_handle(cx, io_handle);

        let configure_runtime_started_at = Instant::now();
        configure_runtime(cx, &bootstrap.launch_mode);
        let configure_runtime_elapsed = configure_runtime_started_at.elapsed();

        let app_state_started_at = Instant::now();
        build_state(cx, &bootstrap);
        let app_state_elapsed = app_state_started_at.elapsed();

        if bootstrap.debug_enabled || bootstrap.gpui_trace_enabled {
            crate::utils::gpui_debug_log::start(cx);
        }
        start_domain_event_bridges(cx);

        let plugin_init_started_at = Instant::now();
        if bootstrap.launch_mode.is_main() {
            crate::plugins::runtime::init_deferred(cx);
        } else {
            crate::plugins::runtime::init(cx);
        }
        let plugin_init_elapsed = plugin_init_started_at.elapsed();

        gpui_router::init(cx);
        if bootstrap.launch_mode.is_main() {
            let preloaded_backgrounds = if bootstrap.config.custom_style.background_opacity > 0. {
                crate::ui::main_window::preload_background_bytes(
                    &bootstrap.config.custom_style.background_option,
                    &bootstrap.config.custom_style.local_image_path,
                    &bootstrap.config.custom_style.network_image_url,
                    cx,
                )
            } else {
                0
            };
            if preloaded_backgrounds > 0 {
                debug!("startup background compressed image bytes preload scheduled");
            }
            crate::ui::navigation::set_route(cx, crate::ui::navigation::AppRoute::Home);
            let open_window_started_at = Instant::now();
            let main_window_opened = open_main_window(
                bootstrap.startup_check_updates,
                &bootstrap.config.custom_style,
                cx,
            )
            .is_some();
            let open_window_elapsed = open_window_started_at.elapsed();
            tracing::info!(
                "startup_trace: pre_window total_ms={:.3} configure_runtime_ms={:.3} app_state_ms={:.3} plugin_init_ms={:.3} open_window_ms={:.3}",
                launch_started_at.elapsed().as_secs_f64() * 1000.0,
                configure_runtime_elapsed.as_secs_f64() * 1000.0,
                app_state_elapsed.as_secs_f64() * 1000.0,
                plugin_init_elapsed.as_secs_f64() * 1000.0,
                open_window_elapsed.as_secs_f64() * 1000.0,
            );
            if main_window_opened {
                direct_launch(&bootstrap, cx);
                start_services_when_visible(cx);
                warmup(cx);
                if bootstrap.debug_enabled {
                    debug_window(cx);
                }
            }
        } else if let LaunchMode::Import(ref import_context) = bootstrap.launch_mode {
            crate::ui::interface::open_import(import_context.file_path.clone(), cx);
        }

        register_lifecycle(cx);
        if bootstrap.launch_mode.is_main() {
            start_background_maintenance(cx);
        }
    };

    // Native events and GPUI run on the HWND-owning thread. RenderOwner is independent.
    let application = gpui_platform::application_with_renderer_options(renderer_options);
    #[cfg(target_os = "linux")]
    let application = linux_desktop::configure(application);
    application
        .with_image_pipeline_config(image_pipeline)
        .with_platform_default_font(default_font)
        .with_assets(crate::assets::asset_source::AppAssets)
        .run(launch);

    Ok(())
}

fn start_domain_event_bridges(cx: &mut App) {
    crate::ui::window::cloud_saves::initialize(cx);
    crate::ui::views::download::start_task_event_bridge(cx);
    crate::ui::state::bedrock_auth::start_event_bridge(cx);
    crate::ui::views::manage::snapshots::start_asset_change_bridge(cx);
    cx.spawn_stream(
        crate::core::version::game_info::changes(),
        |(path, info), cx| {
            crate::ui::hooks::local_versions::update_game_info(path, info, cx);
        },
    )
    .detach();
    cx.spawn_stream(
        crate::core::version::catalog_events::local_version_changes(),
        |generation, cx| {
            tracing::info!(generation, "refreshing local versions after catalog change");
            crate::ui::hooks::local_versions::ensure_loaded(
                crate::ui::hooks::local_versions::VersionRefresh::IfNeeded,
                cx,
            );
        },
    )
    .detach();
}

fn configure_runtime(cx: &mut App, launch_mode: &LaunchMode) {
    if let Err(error) = crate::assets::load_startup_fonts(cx) {
        eprintln!("Failed to load startup fonts: {error:?}");
    }
    if !launch_mode.is_main() {
        crate::assets::spawn_deferred_font_load(cx);
    }

    crate::ui::components::input::init(cx);
    crate::ui::components::code_editor::init(cx);
    crate::ui::window::map_viewer::init(cx);
    if launch_mode.is_main() {
        crate::ui::views::download::init(cx);
        install_http_client(cx);
    }
}

fn install_http_client(cx: &mut App) {
    cx.set_http_client(create());
}

fn build_state(cx: &mut App, bootstrap: &AppBootstrap) {
    let config = &bootstrap.config;
    if bootstrap.launch_mode.is_main() {
        tracing::info!(
            "startup_trace: config_ready t={:.3}ms background_option={} local_path_len={} network_url_len={} phase=app_state",
            crate::ui::main_window::startup_trace_elapsed_ms(),
            config.custom_style.background_option,
            config.custom_style.local_image_path.len(),
            config.custom_style.network_image_url.len()
        );
    }

    cx.default_global::<I18n>();
    let global_i18n = cx.global::<I18n>().clone();
    if global_i18n.register_global().is_err() {
        panic!("application I18n must be registered once");
    }
    cx.default_global::<LanguageController>();
    cx.default_global::<crate::ui::views::download::state::DownloadPageState>();
    cx.default_global::<crate::ui::state::local_versions::LocalVersionsState>();
    cx.default_global::<crate::ui::state::import::AssetChangeState>();
    cx.default_global::<crate::ui::state::import::ImportOverlayState>();
    cx.default_global::<crate::ui::state::launcher::LauncherState>();
    #[cfg(target_os = "linux")]
    cx.default_global::<crate::ui::state::linux_runtime::LinuxRuntimeState>();
    #[cfg(target_os = "windows")]
    cx.default_global::<crate::ui::state::launch_prereq::LaunchPrereqState>();
    cx.default_global::<crate::ui::views::manage::state::ManagePageState>();
    cx.set_global(crate::ui::views::settings::state::SettingsPageState::from_config(config));
    cx.default_global::<crate::ui::state::theme::ThemeState>();
    cx.default_global::<crate::ui::state::update::UpdateState>();
    cx.default_global::<crate::ui::state::agreement::AgreementState>();
    #[cfg(windows)]
    cx.set_global(
        crate::ui::overlays::storage_migration::StorageMigrationState::new(
            bootstrap.storage_migration.clone(),
        ),
    );
    cx.default_global::<crate::ui::onboarding::state::OnboardingTourState>();
    cx.default_global::<crate::ui::state::diagnostics::DiagnosticsState>();
    cx.default_global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>();
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    cx.default_global::<crate::ui::state::bedrock_auth::BedrockAuthState>();
    cx.default_global::<crate::ui::main_window::AppChromeState>();
    cx.default_global::<crate::ui::components::toast::ToastState>();
    cx.default_global::<crate::ui::components::dropdown::DropdownOverlayState>();
    cx.default_global::<crate::ui::window::debug::DebugState>();
    cx.default_global::<crate::plugins::runtime::PluginRegistry>();
    cx.default_global::<AppSubscriptions>();
    crate::ui::interface::initialize(
        config.app_state.interface,
        bootstrap.launch_mode.is_main() && bootstrap.launch_mode.direct_launch().is_none(),
        cx,
    );

    cx.update_global(|i18n: &mut I18n, _cx| {
        i18n.set_locale(bootstrap.initial_locale);
    });
    cx.update_global(|language: &mut LanguageController, _cx| {
        language.initialize(
            &bootstrap.config.launcher.language,
            bootstrap.initial_locale,
        );
    });

    crate::ui::state::theme::ThemeState::apply_startup_config(
        &bootstrap.theme_color_hex,
        &bootstrap.theme_mode,
        cx,
    );

    cx.update_global(
        |agreement: &mut crate::ui::state::agreement::AgreementState, _cx| {
            agreement.initialize(bootstrap.agreement_accepted, bootstrap.agreement_in_onboarding);
        },
    );
    cx.update_global(
        |onboarding: &mut crate::ui::onboarding::state::OnboardingTourState, _cx| {
            onboarding.initialize(bootstrap.onboarding_completed, bootstrap.onboarding_system_locale);
        },
    );

    cx.update_global(
        |debug_state: &mut crate::ui::window::debug::DebugState, _cx| {
            debug_state.enabled = bootstrap.debug_enabled;
            debug_state.main_window_id = None;
            debug_state.debug_window_id = None;
            debug_state.reset_runtime_state();

            if bootstrap.debug_enabled
                && let Ok(exe_path) = env::current_exe()
            {
                debug_state.exe_path = SharedString::from(exe_path.to_string_lossy().to_string());
                if let Ok(metadata) = std::fs::metadata(&exe_path) {
                    debug_state.exe_size_bytes = metadata.len();
                }
            }
        },
    );

    if bootstrap.debug_enabled {
        crate::ui::window::debug::devtools::configure_devtools(cx);
        cx.bind_keys([KeyBinding::new(
            DEBUG_WINDOW_KEYSTROKE,
            OpenDebugWindow,
            None,
        )]);
        cx.on_action(|_: &OpenDebugWindow, cx: &mut App| open_debug_window(cx));
    }
}

pub(crate) fn show_main_window(cx: &mut App) -> Option<gpui::AnyWindowHandle> {
    let main_id = cx
        .global::<crate::ui::window::debug::DebugState>()
        .main_window_id;
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find(|window| Some(window.window_id().as_u64()) == main_id)
    {
        return Some(window);
    }
    let config = crate::config::settings::read()
        .unwrap_or_else(|_| crate::config::settings::default_config());
    crate::ui::views::download::init(cx);
    install_http_client(cx);
    let window = open_main_window(false, &config.custom_style, cx)?;
    start_services_when_visible(cx);
    warmup(cx);
    Some(window)
}

#[cfg(windows)]
mod windows_entrance;

fn open_main_window(
    startup_check_updates: bool,
    style: &crate::config::settings::CustomStyle,
    cx: &mut App,
) -> Option<gpui::AnyWindowHandle> {
    let startup_background_visible = style.background_opacity > 0.;
    let startup_background_option = style.background_option.clone();
    let startup_local_image_path = style.local_image_path.clone();
    let startup_network_image_url = style.network_image_url.clone();
    #[cfg(windows)]
    let custom_intro = style.show_launch_animation && !crate::core::ui_prefs::reduced_motion();
    let window_title = crate::utils::app_info::runtime_app_name();
    let window_options = main_window_options(#[cfg(windows)] &window_title, cx);
    let main_window = cx.open_window(window_options, move |window, cx| {
        window.set_title(&window_title);
        // Keep startup, launch animations and dirty UI updating while another app is
        // foreground, capped at 24 FPS and only while there is work to render.
        window.set_inactive_animation_engine_enabled(true);
        window.set_inactive_dirty_redraw_enabled(true);
        window.set_inactive_frame_clock(Some(
            FrameClock::fixed_fps(24).expect("24 FPS is non-zero"),
        ));
        #[cfg(windows)]
        if custom_intro {
            windows_entrance::prepare(window, cx);
        }
        #[cfg(windows)]
        window.on_window_should_close(cx, |_, cx| {
            !crate::ui::overlays::storage_migration::working(cx)
        });
        let preloaded_images = if startup_background_visible {
            crate::ui::main_window::preload_background_image(
                &startup_background_option,
                &startup_local_image_path,
                &startup_network_image_url,
                cx,
            )
        } else {
            0
        };
        if preloaded_images > 0 {
            debug!("startup background preload scheduled");
        }

        cx.new(|cx| crate::ui::interface::Host::new(startup_check_updates, window, cx))
    });

    match main_window {
        Ok(handle) => {
            cx.update_global(
                |debug_state: &mut crate::ui::window::debug::DebugState, _cx| {
                    debug_state.main_window_id = Some(handle.window_id().as_u64());
                },
            );
            Some(handle.into())
        }
        Err(error) => {
            eprintln!("Failed to open window: {error:?}");
            crate::result::show_application_error_in_app(
                cx,
                "主窗口打开失败",
                "open_main_window",
                format!("Failed to open window: {error:#?}"),
            );
            None
        }
    }
}

/// Starts the version requested by the command line after the main window is
/// ready, so the normal UI launch flow (prerequisite checks, modals and error
/// reporting) is reused instead of duplicating it in the CLI layer.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn direct_launch(bootstrap: &AppBootstrap, cx: &mut App) {
    const GATE_WAIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
    const GATE_POLL_INTERVAL: Duration = Duration::from_millis(500);

    let Some(context) = bootstrap.launch_mode.direct_launch() else {
        return;
    };
    if context.silent {
        return;
    }

    let descriptor = crate::ui::hooks::launcher::LaunchVersionDescriptor {
        folder: context.target.folder.clone().into(),
        name: context.target.name.clone().into(),
        version: context.target.version.clone().into(),
        kind: context.target.kind.clone().into(),
        path: context.target.package_folder.clone().into(),
        launch_args: context.game_args.clone().map(SharedString::from),
    };

    if bootstrap.agreement_accepted && bootstrap.onboarding_completed {
        start_direct_launch(descriptor, cx);
        return;
    }

    warn!(
        version_folder = %context.target.folder,
        "command-line GUI launch is waiting for the agreement and onboarding gates"
    );
    cx.spawn(async move |cx| {
        let started_at = Instant::now();
        let mut descriptor = Some(descriptor);
        loop {
            let gates_complete = cx
                .update(|cx| {
                    let agreement_accepted = cx
                        .try_global::<crate::ui::state::agreement::AgreementState>()
                        .is_some_and(|state| state.accepted);
                    let onboarding_completed = cx
                        .try_global::<crate::ui::onboarding::state::OnboardingTourState>()
                        .is_some_and(|state| !state.blocks_startup());
                    agreement_accepted && onboarding_completed
                })
                .unwrap_or(false);
            if gates_complete {
                if let Some(descriptor) = descriptor.take() {
                    let started = cx
                        .update(move |cx| start_direct_launch(descriptor, cx))
                        .unwrap_or(());
                    let _ = started;
                }
                break;
            }
            if started_at.elapsed() >= GATE_WAIT_TIMEOUT {
                warn!(
                    "command-line GUI launch timed out waiting for the agreement and onboarding gates"
                );
                break;
            }
            Timer::after(GATE_POLL_INTERVAL).await;
        }
    })
    .detach();
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn start_direct_launch(
    descriptor: crate::ui::hooks::launcher::LaunchVersionDescriptor,
    cx: &mut App,
) {
    if crate::ui::hooks::launcher::start(descriptor, cx).is_none() {
        warn!("command-line launch was ignored because another launch flow is active");
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn direct_launch(_bootstrap: &AppBootstrap, _cx: &mut App) {}

pub(crate) fn start_services_when_visible(cx: &mut App) {
    #[cfg(windows)]
    if crate::ui::overlays::storage_migration::visible(cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + DEBUG_WINDOW_VISIBLE_WAIT_TIMEOUT;
        while !cx.update(main_window_is_visible).unwrap_or(false) {
            if Instant::now() >= deadline {
                warn!("starting deferred startup services after visibility wait timeout");
                break;
            }
            Timer::after(DEBUG_WINDOW_VISIBLE_POLL_INTERVAL).await;
        }

        if let Err(error) = cx.update(|cx| {
            crate::plugins::runtime::start_deferred_initial_reload(cx);
            crate::plugins::runtime::start_watcher(cx);
            crate::assets::spawn_deferred_font_load(cx);
            load_pending_diagnostics(cx);
        }) {
            warn!("deferred post-visible startup services failed: {error:?}");
        }

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn load_pending_diagnostics(cx: &mut App) {
    cx.spawn(async move |cx| {
        let report =
            crate::tasks::runtime::blocking::run_io(crate::utils::diagnostics::load_pending_report)
                .await;
        cx.update(|cx| match report {
            Ok(Ok(report)) => {
                cx.update_global(
                    |diagnostics: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                        diagnostics.set_pending_report(report);
                    },
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(?error, "failed to load pending diagnostics report");
            }
            Err(error) => {
                tracing::warn!(%error, "pending diagnostics report load task failed: {error}");
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

/// Opens the debug window automatically once the main window is actually on screen.
///
/// The gate is [`Window::is_window_visible`] rather than "the main view finished a
/// render pass": visibility and content readiness must both hold, so an early startup
/// background does not release the gate before the first submitted GPU frame. Creating the
/// debug window's second nova renderer before that competes with the main window's own
/// first frame — the previous delay-and-first-render gate let the second renderer start
/// roughly 280ms before the main window appeared.
fn debug_window(cx: &mut App) {
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + DEBUG_WINDOW_VISIBLE_WAIT_TIMEOUT;
        while !cx.update(main_window_is_visible).unwrap_or(false) {
            if Instant::now() >= deadline {
                warn!(
                    "skipping automatic debug window because the main window never became visible"
                );
                return Ok::<(), anyhow::Error>(());
            }
            Timer::after(DEBUG_WINDOW_VISIBLE_POLL_INTERVAL).await;
        }

        Timer::after(DEBUG_WINDOW_VISIBLE_SETTLE_DELAY).await;

        // The shortcut may already have opened the window while this task waited.
        match cx.update(|cx| open_debug_window(cx)) {
            Ok(()) => {}
            Err(error) => warn!("deferred debug window open failed: {error:?}"),
        }

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

/// Returns whether the main window is visible and its initial content handoff is complete.
fn main_window_is_visible(cx: &mut App) -> bool {
    let main_window_id =
        cx.read_global(|state: &crate::ui::window::debug::DebugState, _cx| state.main_window_id);
    let Some(main_window) =
        crate::ui::window::debug::devtools::find_window_by_id(main_window_id, cx)
    else {
        return false;
    };

    main_window
        .update(cx, |_root, window, _cx| {
            window.is_window_visible() && window.is_content_ready()
        })
        .unwrap_or(false)
}

fn warmup(cx: &mut App) {
    cx.spawn(async move |_cx| {
        Timer::after(STARTUP_WARMUP_DELAY).await;

        let http_warmup =
            crate::tasks::runtime::blocking::run_io(crate::http::proxy::clients::prewarm);

        match http_warmup.await {
            Ok(Ok(())) => debug!("post-startup HTTP client warmup finished"),
            Ok(Err(error)) => warn!("post-startup HTTP client warmup failed: {error}"),
            Err(error) => warn!("post-startup HTTP client warmup task failed: {error}"),
        }

        if let Err(error) = crate::core::curseforge::prewarm() {
            debug!("post-startup CurseForge prewarm was not scheduled: {error}");
        }

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

pub(crate) fn open_debug_window(cx: &mut App) {
    let already_open = cx.read_global(|state: &crate::ui::window::debug::DebugState, _cx| {
        state.debug_window_id.is_some()
    });
    if already_open {
        return;
    }

    let window_title = format!("{} Debug", crate::utils::app_info::runtime_app_name());
    let window_options = debug_window_options(#[cfg(windows)] &window_title, cx);
    let debug_window = cx.open_window(window_options, move |window, cx| {
        window.set_title(&window_title);

        let view = cx.new(|cx| crate::ui::window::debug::DebugView::new(window, cx));
        cx.new(|cx| crate::ui::runtime::root_view::RootView::new(view, window, cx))
    });

    match debug_window {
        Ok(handle) => {
            cx.update_global(
                |debug_state: &mut crate::ui::window::debug::DebugState, _cx| {
                    debug_state.debug_window_id = Some(handle.window_id().as_u64());
                },
            );
        }
        Err(error) => {
            eprintln!("Failed to open debug window: {error:?}");
            crate::result::show_application_error_in_app(
                cx,
                "调试窗口打开失败",
                "open_debug_window",
                format!("Failed to open window: {error:#?}"),
            );
        }
    }
}

/// The window-system compositor alpha policy is independent of gpui_3d's
/// offscreen premultiplied scene textures.
#[cfg(any(windows, target_os = "linux"))]
fn main_window_surface_background() -> WindowBackgroundAppearance {
    #[cfg(windows)]
    {
        WindowBackgroundAppearance::Opaque
    }
    #[cfg(target_os = "linux")]
    {
        WindowBackgroundAppearance::Transparent
    }
}

fn main_window_options(#[cfg(windows)] window_title: &str, cx: &mut App) -> WindowOptions {
    let mut options = WindowOptions::default();
    let initial_size = crate::ui::main_window::MAIN_WINDOW_INITIAL_SIZE;
    options.window_bounds = Some(WindowBounds::centered(initial_size, cx));
    options.window_min_size = Some(crate::ui::main_window::MAIN_WINDOW_MIN_SIZE);
    options.is_resizable = true;
    options.is_minimizable = true;
    options.is_movable = true;

    #[cfg(windows)]
    {
        options.titlebar = Some(TitlebarOptions {
            title: Some(SharedString::from(window_title.to_string())),
            appears_transparent: true,
            ..Default::default()
        });
        options.window_corner_preference = WindowCornerPreference::Rounded;
        // The main view paints every client pixel itself, so the native
        // surface must stay opaque, regardless of 3D sidecar transparency.
        // HWND flip-swapchain, Vulkan WSI alpha and DWM policy are separate
        // from any composited in-window rounded or backdrop effects.
        options.window_background = main_window_surface_background();
    }

    #[cfg(target_os = "linux")]
    {
        options.window_decorations = Some(WindowDecorations::Client);
        options.window_corner_preference = WindowCornerPreference::Rounded;
        // GPUI's managed client frame needs alpha outside the outer rounded
        // shape. The 3D sidecar still cannot alter the native alpha mode.
        options.window_background = main_window_surface_background();
    }

    options
}

fn debug_window_options(#[cfg(windows)] window_title: &str, cx: &mut App) -> WindowOptions {
    let mut options = WindowOptions::default();
    options.window_bounds = Some(WindowBounds::centered(size(px(1100.), px(720.)), cx));
    options.window_min_size = Some(size(px(760.), px(560.)));
    // The debug window is an observer. Auto-opening it must not change the main window's
    // active/inactive scheduling policy (notably the 24 FPS inactive animation cap).
    options.focus = false;
    options.is_resizable = true;
    options.is_minimizable = true;
    options.is_movable = true;

    #[cfg(windows)]
    {
        options.titlebar = Some(TitlebarOptions {
            title: Some(SharedString::from(window_title.to_string())),
            appears_transparent: false,
            ..Default::default()
        });
        options.window_background = WindowBackgroundAppearance::Opaque;
    }

    options
}

// The identity of the closed window is authoritative. Remaining windows can be
// temporarily removed from the slotmap during reentrant GPUI updates.
fn should_quit_after_window_close(closed: u64, main: Option<u64>, remaining: usize) -> bool {
    match main {
        Some(main_id) => closed == main_id,
        None => remaining == 0,
    }
}

fn register_lifecycle(cx: &mut App) {
    let subscription = cx.on_window_closed_id(|closed_id, cx| {
        let closed_id = closed_id.as_u64();
        crate::ui::interface::release_window_overlays(closed_id, cx);
        let (main_id, debug_id) =
            cx.read_global(|state: &crate::ui::window::debug::DebugState, _| {
                (state.main_window_id, state.debug_window_id)
            });
        let remaining = cx.windows().len();
        let main_closed = main_id == Some(closed_id);
        let debug_closed = debug_id == Some(closed_id);
        cx.update_global(|state: &mut crate::ui::window::debug::DebugState, _| {
            if main_closed {
                state.main_window_id = None;
            }
            if debug_closed {
                state.debug_window_id = None;
                state.reset_runtime_state();
            }
        });
        let should_quit = should_quit_after_window_close(closed_id, main_id, remaining);
        debug!(
            "window closed id={} main_id={:?} debug_id={:?} remaining={} quit={}",
            closed_id, main_id, debug_id, remaining, should_quit
        );
        if should_quit {
            if let Err(error) = crate::utils::diagnostics::mark_clean_shutdown() {
                warn!(?error, "failed to mark clean shutdown");
            }
            cx.quit();
            force_exit_after_delay(Duration::from_millis(1500));
        }
    });
    cx.update_global(|subscriptions: &mut AppSubscriptions, _| {
        subscriptions.window_close = Some(subscription);
    });
}

fn start_background_maintenance(cx: &mut App) {
    let task = crate::utils::memory::start_application_maintenance(cx, main_window_is_visible);
    cx.update_global(|subscriptions: &mut AppSubscriptions, _| {
        subscriptions._memory_maintenance = Some(task);
    });
}

fn force_exit_after_delay(delay: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        process::exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::{gpu_power_preference_for_adapter, should_quit_after_window_close};

    #[gpui::test]
    fn closing_child_window_releases_open_dropdown(cx: &mut gpui::TestAppContext) {
        use crate::ui::{components::dropdown::{Dropdown, DropdownOverlayState}, theme::ThemeColors};
        use gpui::{prelude::*, *};
        use std::rc::Rc;

        struct Probe(Rc<()>);
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let marker = self.0.clone();
                div().size(px(160.)).debug_selector(|| "dropdown-owner".into()).child(Dropdown::new(
                    "close-menu", &ThemeColors::new(0., None), px(160.), "One".into(),
                    vec!["One".into()], 0, true, move |_, _, _| { let _ = &marker; },
                ))
            }
        }
        cx.update(|cx| {
            cx.set_global(DropdownOverlayState::default());
            cx.default_global::<crate::ui::window::debug::DebugState>();
            cx.default_global::<super::AppSubscriptions>();
            super::register_lifecycle(cx);
        });
        let _main = cx.add_window(|_, _| Probe(Rc::new(())));
        let marker = Rc::new(());
        let weak = Rc::downgrade(&marker);
        let (view, visual) = cx.add_window_view(|_, _| Probe(marker));
        let bounds = visual.debug_bounds("dropdown-owner").unwrap();
        visual.simulate_click(bounds.origin + point(px(15.), px(15.)), Modifiers::default());
        visual.update(|window, cx| {
            assert!(cx.global::<DropdownOverlayState>().revision_for_window(window.window_handle().window_id().as_u64()).is_some());
        });
        drop(view);
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
        assert!(weak.upgrade().is_none(), "closed window retained a menu callback");
    }

    #[cfg(windows)]
    #[test]
    fn windows_main_window_swapchain_stays_opaque_when_sidecar_is_enabled() {
        assert_eq!(
            super::main_window_surface_background(),
            gpui::WindowBackgroundAppearance::Opaque,
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_client_side_window_preserves_rounded_transparency() {
        assert_eq!(
            super::main_window_surface_background(),
            gpui::WindowBackgroundAppearance::Transparent,
        );
    }

    #[test]
    fn closing_child_never_closes_main() {
        assert!(!should_quit_after_window_close(2, Some(1), 1));
        assert!(!should_quit_after_window_close(2, Some(1), 0));
        assert!(!should_quit_after_window_close(3, Some(1), 2));
    }

    #[test]
    fn only_main_close_quits_application_with_other_windows_open() {
        assert!(should_quit_after_window_close(1, Some(1), 1));
        assert!(!should_quit_after_window_close(2, Some(1), 1));
    }

    #[test]
    fn no_main_window_quits_only_after_last_close() {
        assert!(!should_quit_after_window_close(4, None, 1));
        assert!(should_quit_after_window_close(4, None, 0));
    }
    use gpui::GpuPowerPreference;

    #[test]
    fn automatic_gpu_adapter_uses_low_power_preference() {
        assert_eq!(
            gpu_power_preference_for_adapter(None),
            GpuPowerPreference::AutoLowPower
        );
    }

    #[test]
    fn explicit_gpu_adapter_uses_high_performance_preference() {
        assert_eq!(
            gpu_power_preference_for_adapter(Some("NVIDIA GeForce RTX 4060")),
            GpuPowerPreference::HighPerformance
        );
    }
}
