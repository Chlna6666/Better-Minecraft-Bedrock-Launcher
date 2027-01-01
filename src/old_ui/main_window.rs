use crate::tasks::TaskStage;
use crate::core::minecraft::remote_versions;
use crate::plugins::events::InjectionSlot;
use crate::old_ui::components::color_picker::normalize_hex_color;
use crate::old_ui::components::input::{InputEvent, InputState};
use crate::old_ui::components::scroll::ScrollableElement as _;
use crate::old_ui::navigation::{AppRoute, RouteTarget};
use crate::old_ui::state::agreement::AgreementState;
use crate::old_ui::state::debug::DebugState;
use crate::old_ui::state::i18n::I18n;
use crate::old_ui::state::launcher::LauncherState;
use crate::old_ui::state::theme::ThemeState;
use crate::old_ui::state::update::UpdateState;
use crate::old_ui::theme::{DarkColors, LightColors, lerp_theme_colors};
use crate::utils::updater::ReleaseSummary;
use gpui::AnimationExt as _;
use gpui::*;
use std::any::type_name;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, trace, warn};

mod background;
mod background_support;
mod chrome;
mod chrome_view;
mod controls;
mod dropdown_overlay;
mod easter_egg;
mod page_loading;
mod page_overlay;
mod page_registry;
mod route_effects;
mod support;
mod update_flow;

use background_support::*;
use support::*;

pub(crate) use background::startup_trace_elapsed_ms;
pub(crate) use chrome::AppChromeState;

pub(crate) const MAIN_WINDOW_INITIAL_SIZE: Size<Pixels> = size(px(972.), px(600.));

const STARTUP_ROUTE_BOOTSTRAP_DELAY: Duration = Duration::from_millis(80);
const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_millis(900);
const STARTUP_TASKS_PREWARM_DELAY: Duration = Duration::from_millis(1580);

pub(crate) fn preload_background_bytes(
    background_option: &str,
    local_image_path: &str,
    network_image_url: &str,
    cx: &mut App,
) -> usize {
    let source =
        resolve_background_source(background_option, local_image_path, network_image_url, 0);

    background_resource(&source)
        .map(|resource| cx.preload_compressed_image_resources([resource]).len())
        .unwrap_or(0)
}

pub(crate) fn preload_background_image(
    background_option: &str,
    local_image_path: &str,
    network_image_url: &str,
    cx: &mut App,
) -> usize {
    let source =
        resolve_background_source(background_option, local_image_path, network_image_url, 0);

    // Match AppBackgroundView's source-based loader; a viewport-sized request is a separate
    // decode that the displayed background never consumes.
    background_resource(&source)
        .map(|resource| cx.preload_image_resources([resource]).len())
        .unwrap_or(0)
}

fn route_enter_animation_key(route: &RouteTarget) -> SharedString {
    match route {
        RouteTarget::Builtin(builtin) => SharedString::from(match builtin {
            AppRoute::Home => "main-route-page-enter:/",
            AppRoute::Download => "main-route-page-enter:/download",
            AppRoute::Manage => "main-route-page-enter:/list",
            AppRoute::Tasks => "main-route-page-enter:/tasks",
            AppRoute::Settings => "main-route-page-enter:/settings",
        }),
        RouteTarget::Plugin { .. } | RouteTarget::Tool { .. } | RouteTarget::Tools => {
            SharedString::from(format!("main-route-page-enter:{}", route.pathname()))
        }
    }
}

fn route_transition_direction(from_index: Option<usize>, to_index: usize) -> f32 {
    match from_index {
        Some(from_index) if to_index > from_index => 1.0,
        Some(from_index) if to_index < from_index => -1.0,
        _ => 0.0,
    }
}

fn route_page_enter_motion(direction: f32) -> Animation {
    Animation::from_spec(
        AnimationSpec::new(if direction == 0.0 {
            Duration::ZERO
        } else {
            Duration::from_millis(220)
        })
        .fill_mode(FillMode::Both)
        .ease(Easing::OutCubic),
    )
    .with_property(AnimationProperty::clipped_translation_opacity(
        point(px(18.0 * direction), px(0.0)),
        Point::default(),
        if direction == 0.0 { 1.0 } else { 0.94 },
        1.0,
    ))
}

fn render_route_page_transition(
    page: AnyElement,
    route: &RouteTarget,
    transition_direction: f32,
    transition_active: bool,
) -> AnyElement {
    let page = div().size_full().child(page);
    let direction = if transition_active && !crate::core::ui_prefs::reduced_motion() {
        transition_direction
    } else {
        0.0
    };
    // Keep this ancestor identity after completion: removing it rebuilds descendant animation
    // and image states. AnimationElement releases its composite binding when its track finishes.
    let animated_page = page
        .with_visual_animation(
            route_enter_animation_key(route),
            route_page_enter_motion(direction),
        )
        .expect("route page uses one retained subtree translation/opacity track");

    div()
        .absolute()
        .inset_0()
        .size_full()
        .child(animated_page)
        .into_any_element()
}

fn optional_page_view_element<T>(route_key: &str, view: Option<Entity<T>>) -> AnyElement
where
    T: Render + 'static,
{
    view.map_or_else(
        || Empty {}.into_any_element(),
        |view| {
            let _ = (route_key, type_name::<T>());
            div().size_full().child(view).into_any_element()
        },
    )
}

struct UpdateRenderState {
    suppress_background_animation_frames: bool,
}

#[derive(Clone)]
struct AgreementRenderState {
    visible: bool,
    document: std::sync::Arc<crate::old_ui::components::markdown::Document>,
    scroll_handle: ScrollHandle,
    accept_unlocked: bool,
}

struct MainWindowRenderModel {
    now: Instant,
    route: RouteTarget,
    builtin_route: AppRoute,
    theme_k: f32,
    theme_accent: Option<Hsla>,
    theme_colors: crate::old_ui::theme::ThemeColors,
    theme_animating: bool,
    debug_enabled: bool,
    window_width: Pixels,
    window_width_px: f32,
    window_height: Pixels,
    update_render_state: UpdateRenderState,
    agreement_render_state: Arc<AgreementRenderState>,
    show_update_modal: bool,
    update_modal_visible: bool,
    update_modal_animating: bool,
    diagnostics_visible: bool,
    launcher_snapshot: Arc<crate::old_ui::hooks::launcher::LauncherSnapshot>,
    #[cfg(target_os = "windows")]
    launch_prereq_visible: bool,
    toast_visible: bool,
    toast_breadcrumb_visible: bool,
    route_transition_direction: f32,
    route_transition_active: bool,
}

#[derive(Clone, Copy)]
struct ThemeColorCache {
    factor: f32,
    accent: Option<Hsla>,
    colors: crate::old_ui::theme::ThemeColors,
}

pub struct MainWindowView {
    window_id: u64,
    background_view: Entity<background::AppBackgroundView>,
    dropdown_overlay_view: Entity<dropdown_overlay::DropdownOverlayView>,
    settings_overlay_view: Entity<page_overlay::PageOverlayView>,
    download_overlay_view: Entity<page_overlay::PageOverlayView>,
    chrome_view: Option<Entity<chrome_view::AppChromeView>>,
    // 页面视图懒加载：首次进入路由时才创建，离开时可按需释放
    home_page_view: Option<Entity<crate::old_ui::views::home::HomePageView>>,
    download_page_view: Option<Entity<crate::old_ui::views::download::DownloadPageView>>,
    manage_page_view: Option<Entity<crate::old_ui::views::manage::ManagePageView>>,
    settings_page_view: Option<Entity<crate::old_ui::views::settings::SettingsPageView>>,
    tasks_page_view: Option<Entity<crate::old_ui::views::tasks::TasksPageView>>,
    plugin_page_view: Option<Entity<crate::old_ui::views::plugin::PluginPageView>>,
    plugin_page_key: Option<(String, String)>,
    recent_plugin_page_view: Option<Entity<crate::old_ui::views::plugin::PluginPageView>>,
    recent_plugin_page_key: Option<(String, String)>,
    download_controls_initialized: bool,
    download_controls_subscriptions: Vec<Subscription>,
    download_overlay_active: bool,
    settings_overlay_active: bool,
    download_prefs_last_save: Option<Instant>,
    download_prefs_load_started: bool,
    download_prefs_loaded: bool,
    download_prefs_cache: Option<crate::core::ui_prefs::DownloadUiPrefs>,
    download_curseforge_invalidate_seq_seen: u64,
    download_curseforge_invalidate_pending_seen: bool,
    manage_controls_initialized: bool,
    manage_controls_subscriptions: Vec<Subscription>,
    settings_controls_initialized: bool,
    settings_controls_subscriptions: Vec<Subscription>,
    _route_subscriptions: Vec<Subscription>,
    _reactor_subscriptions: Vec<Subscription>,
    _window_subscriptions: Vec<Subscription>,
    update_download_listener_running: bool,
    launcher_snapshot: Arc<crate::old_ui::hooks::launcher::LauncherSnapshot>,
    update_markdown_view: Option<Entity<crate::old_ui::overlays::update::UpdateMarkdownView>>,
    settings_load_started: bool,
    background_animation_suppressed: bool,
    last_route_for_side_effects: Option<RouteTarget>,
    // The residency policy is centralized: one inactive route may stay warm next to the active
    // route. Page implementations do not need cache hooks or special navigation code.
    recent_page_target: Option<RouteTarget>,
    route_transition_started_at: Option<Instant>,
    runtime_font_logged: bool,
    startup_route_bootstrapped: bool,
    startup_deferred_ready: bool,
    was_window_minimized: bool,
    theme_color_cache: Option<ThemeColorCache>,
    last_diagnostics_render_signature: (Option<String>, Option<String>, bool, bool),
    diagnostics_visible: bool,
    agreement_render_state: Arc<AgreementRenderState>,
    last_auth_blocked: Option<bool>,
    last_handled_game_launch: Option<String>,
    game_diagnostics_listener_installed: bool,
    #[cfg(any(windows, target_os = "linux"))]
    bloader_update_offers: Vec<crate::core::minecraft::launcher::bloader::UpdateOffer>,
    #[cfg(any(windows, target_os = "linux"))]
    _bloader_update_listener: Option<Task<()>>,
    easter_egg: easter_egg::EasterEggState,
}

impl MainWindowView {
    fn ensure_global_reactor_subscriptions(&mut self, window: &Window, cx: &mut Context<Self>) {
        // install_reactors() has already populated _reactor_subscriptions
        // before the first render. It must not control this listener's lifetime.
        if self.game_diagnostics_listener_installed {
            return;
        }
        self.game_diagnostics_listener_installed = true;

        self._reactor_subscriptions.push(
            cx.observe_global::<crate::old_ui::state::game_diagnostics::GameDiagnosticsState>(
                |_, cx| {
                    cx.notify();
                },
            ),
        );

        // Subscribe to game lifecycle events independently of the launch-task modal.
        // The native window handle can be restored even while frame rendering is occluded.
        let mut events = crate::core::minecraft::diagnostics::subscribe();
        let main_window = window.window_handle();
        cx.spawn(async move |handle, cx| {
            let interrupted = crate::tasks::runtime::blocking::run_io(|| {
                crate::core::minecraft::diagnostics::recover_interrupted_sessions()
            }).await.unwrap_or_default();
            #[cfg(target_os = "windows")]
            for report in interrupted {
                if let Err(error) = crate::tasks::runtime::spawn_io(async move {
                    crate::core::minecraft::diagnostics::enrich_windows_wer(report).await;
                }) {
                    warn!(%error, "无法调度中断会话的 Windows WER 恢复");
                }
            }
            #[cfg(not(target_os = "windows"))]
            let _ = interrupted;
            let pending = crate::tasks::runtime::blocking::run_io(|| {
                crate::core::minecraft::diagnostics::recent_reports(1, true)
                    .into_iter().next()
            }).await.ok().flatten();
            if let Some(report) = pending {
                handle.update(cx, |_, cx| {
                    cx.update_global(
                        |state: &mut crate::old_ui::state::game_diagnostics::GameDiagnosticsState, _| {
                            state.receive_report(report);
                        },
                    );
                    cx.notify();
                })?;
            }
            loop {
                let report = match events.recv().await {
                    Ok(report) => report,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if report.kind.is_abnormal() {
                    let opened = handle.update(cx, |_, cx| {
                        let was_open = cx.global::<crate::old_ui::state::game_diagnostics::GameDiagnosticsState>()
                            .pending.is_some();
                        cx.update_global(
                            |state: &mut crate::old_ui::state::game_diagnostics::GameDiagnosticsState, _| {
                                state.receive_report(report);
                            },
                        );
                        let is_open = cx.global::<crate::old_ui::state::game_diagnostics::GameDiagnosticsState>()
                            .pending.is_some();
                        cx.notify();
                        !was_open && is_open
                    })?;
                    if opened {
                        // Only the first newly-visible incident should steal focus.
                        // Concurrent sessions and late WER updates join the queue.
                        let _ = main_window.update(cx, |_, window, _| {
                            window.show_window();
                            window.restore_window();
                            window.activate_window();
                        });
                    }
                } else if crate::core::minecraft::diagnostics::active_sessions() == 0
                    && crate::config::settings::read()
                        .is_ok_and(|cfg| cfg.game.launcher_visibility == "close")
                {
                    // The user requested a closed window. Once the last game
                    // quits normally there is no reason to keep BMCBL hidden.
                    let _ = main_window.update(cx, |_, window, _| {
                        window.remove_window();
                    });
                }
            }
            Ok::<(), anyhow::Error>(())
        }).detach();
    }

    fn maybe_apply_launcher_visibility(
        &mut self,
        snapshot: &crate::old_ui::hooks::launcher::LauncherSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(task_id) = snapshot.task_id.as_deref() else {
            return;
        };
        let Some(task) = snapshot.last_snapshot.as_ref() else {
            return;
        };
        if task.status.as_ref() != "completed"
            || ![TaskStage::LAUNCHING, TaskStage::RUNNING_GAME].contains(&task.stage)
            || self.last_handled_game_launch.as_deref() == Some(task_id)
        {
            return;
        }
        self.last_handled_game_launch = Some(task_id.to_string());
        let mode = crate::config::settings::read()
            .map(|config| config.game.launcher_visibility)
            .unwrap_or_else(|_| "keep".to_string());
        if mode == "keep" {
            return;
        }
        let main_window = window.window_handle();
        cx.spawn(async move |_, cx| {
            Timer::after(Duration::from_millis(950)).await;
            let _ = main_window.update(cx, |_, window, cx| {
                if cx
                    .global::<crate::old_ui::state::game_diagnostics::GameDiagnosticsState>()
                    .pending
                    .is_some()
                {
                    return;
                }
                if mode == "minimize" {
                    window.minimize_window();
                } else if mode == "close" {
                    if crate::core::minecraft::diagnostics::active_sessions() == 0 {
                        window.remove_window();
                    } else {
                        // Preserve the process monitor without showing a launcher window.
                        window.hide_window();
                    }
                }
            });
        })
        .detach();
    }

    fn ensure_chrome_view_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chrome_view.is_some() {
            return;
        }

        self.chrome_view = Some(cx.new(|cx| chrome_view::AppChromeView::new(window, cx)));
    }

    fn ensure_startup_route_bootstrapped(&mut self, cx: &mut Context<Self>) {
        if self.startup_route_bootstrapped {
            return;
        }

        let initial_route = crate::old_ui::navigation::current_route_target(cx);
        self.handle_route_change(initial_route, cx);
        self.startup_route_bootstrapped = true;
    }

    fn is_window_minimized(window: &Window) -> bool {
        window.is_minimized()
    }

    fn maybe_request_memory_maintenance_on_minimize(&mut self, window: &Window, cx: &mut Context<Self>) {
        let is_minimized = Self::is_window_minimized(window);
        if is_minimized == self.was_window_minimized {
            return;
        }

        self.was_window_minimized = is_minimized;
        if !is_minimized {
            return;
        }

        // Keep active content available; release the inactive page and request
        // delayed, non-forced maintenance instead of emptying the OS working set.
        self.recent_page_target = None;
        let active_target = crate::old_ui::navigation::current_route_target(cx);
        self.evict_nonresident_pages(&active_target, None, cx);

        info!("window_minimized: requested idle memory maintenance");
        crate::utils::memory::request_after_minimize();
    }

    fn theme_colors_for_render(
        &mut self,
        now: Instant,
        cx: &App,
    ) -> (f32, Option<Hsla>, crate::old_ui::theme::ThemeColors, bool) {
        let (theme_k, theme_accent, theme_animating) = {
            let theme = cx.global::<ThemeState>();
            (theme.factor(now), theme.accent, theme.is_animating(now))
        };

        if !theme_animating
            && let Some(cache) = self.theme_color_cache
            && same_theme_factor(cache.factor, theme_k)
            && same_optional_hsla(cache.accent, theme_accent)
        {
            return (theme_k, theme_accent, cache.colors, false);
        }

        let theme_colors = lerp_theme_colors(
            &LightColors::theme(),
            &DarkColors::theme(),
            theme_k,
            theme_accent,
        );
        if !theme_animating {
            self.theme_color_cache = Some(ThemeColorCache {
                factor: theme_k,
                accent: theme_accent,
                colors: theme_colors,
            });
        }

        (theme_k, theme_accent, theme_colors, theme_animating)
    }

    fn build_render_model(
        &mut self,
        now: Instant,
        window: &Window,
        cx: &App,
    ) -> MainWindowRenderModel {
        let route = crate::old_ui::navigation::current_route_target(cx);
        let builtin_route = match &route {
            RouteTarget::Builtin(route) => *route,
            _ => AppRoute::Home,
        };
        let debug_enabled = cx.global::<DebugState>().enabled;
        let update_render_state = self.read_update_render_state(now, debug_enabled, cx);
        let (theme_k, theme_accent, theme_colors, theme_animating) =
            self.theme_colors_for_render(now, cx);
        let window_bounds = window.bounds();
        let window_width = window_bounds.size.width;
        let window_height = window_bounds.size.height;
        let agreement_render_state = self.agreement_render_state.clone();
        let (show_update_modal, update_modal_visible, update_modal_animating) = {
            let update_state: &UpdateState = cx.global::<UpdateState>();
            (
                update_state.should_render_modal(now),
                update_state.modal_visible,
                update_state.is_modal_render_animating(now),
            )
        };
        let diagnostics_visible = self.diagnostics_visible;
        let launcher_snapshot = self.launcher_snapshot.clone();
        #[cfg(target_os = "windows")]
        let launch_prereq_visible = cx
            .global::<crate::old_ui::state::launch_prereq::LaunchPrereqState>()
            .needs_attention();
        let (toast_visible, toast_breadcrumb_visible) = {
            let toast_state = cx.global::<crate::old_ui::components::toast::ToastState>();
            let window_id = window.window_handle().window_id();
            (
                crate::old_ui::components::toast::has_visible_toasts(window_id, now, toast_state),
                crate::old_ui::components::toast::has_visible_breadcrumb(window_id, now, toast_state),
            )
        };
        let route_transition_direction = route_transition_direction(
            self.recent_page_target
                .as_ref()
                .map(|previous| previous.visual_index(cx)),
            route.visual_index(cx),
        );
        // Stop declaring entrance motion after its completion; keep the ancestor element itself
        // stable so nested animations and image leases survive this update.
        let route_transition_active = self.route_transition_started_at.is_some_and(|started| {
            now.saturating_duration_since(started) < Duration::from_millis(260)
        });
        MainWindowRenderModel {
            now,
            route,
            builtin_route,
            theme_k,
            theme_accent,
            theme_colors,
            theme_animating,
            debug_enabled,
            window_width,
            window_width_px: window_width / px(1.0),
            window_height,
            update_render_state,
            agreement_render_state,
            show_update_modal,
            update_modal_visible,
            update_modal_animating,
            diagnostics_visible,
            launcher_snapshot,
            #[cfg(target_os = "windows")]
            launch_prereq_visible,
            toast_visible,
            toast_breadcrumb_visible,
            route_transition_direction,
            route_transition_active,
        }
    }

    fn render_active_page(
        &self,
        route: &RouteTarget,
        transition_direction: f32,
        transition_active: bool,
    ) -> AnyElement {
        let page = match route {
            RouteTarget::Builtin(AppRoute::Home) => {
                optional_page_view_element(AppRoute::Home.pathname(), self.home_page_view.clone())
            }
            RouteTarget::Builtin(AppRoute::Download) => optional_page_view_element(
                AppRoute::Download.pathname(),
                self.download_page_view.clone(),
            ),
            RouteTarget::Builtin(AppRoute::Manage) => optional_page_view_element(
                AppRoute::Manage.pathname(),
                self.manage_page_view.clone(),
            ),
            RouteTarget::Builtin(AppRoute::Tasks) => {
                optional_page_view_element(AppRoute::Tasks.pathname(), self.tasks_page_view.clone())
            }
            RouteTarget::Builtin(AppRoute::Settings) => optional_page_view_element(
                AppRoute::Settings.pathname(),
                self.settings_page_view.clone(),
            ),
            RouteTarget::Plugin { .. } | RouteTarget::Tool { .. } | RouteTarget::Tools => {
                let route_key = route.pathname();
                optional_page_view_element(route_key.as_ref(), self.plugin_page_view.clone())
            }
        };

        render_route_page_transition(page, route, transition_direction, transition_active)
    }

    fn compose_root(
        &mut self,
        model: &MainWindowRenderModel,
        page: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Div, bool) {
        let mut auth_blocked = false;
        let mut root = div()
            .relative()
            .size_full()
            .bg(gpui::transparent_black())
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(self.background_view.clone())
                    .into_any_element(),
            );

        root = root.child(page);
        if let Some(chrome_view) = &self.chrome_view {
            // Keep the chrome root as a normal reactive view so its brand/nav/auth/control
            // cache boundaries can reconcile independently. Caching or marking the whole surface
            // as a cache policy boundary can replay a stale blur/text scene after a partial frame.
            root = root.child(chrome_view.clone().into_any_element());
        }

        if model.builtin_route == AppRoute::Download {
            auth_blocked |= self.download_overlay_active;
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(self.download_overlay_view.clone()),
            );
        }

        if model.builtin_route == AppRoute::Settings {
            auth_blocked |= self.settings_overlay_active;
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(self.settings_overlay_view.clone()),
            );
        }

        if model.builtin_route == AppRoute::Manage
            && let Some(manage_page_view) = &self.manage_page_view
            && let Some(manage_overlay) = crate::old_ui::views::manage::render_manage_overlay(
                &model.theme_colors,
                cx.global::<I18n>(),
                manage_page_view,
                cx,
            )
        {
            auth_blocked = true;
            root = root.child(manage_overlay);
        }

        if model.builtin_route == AppRoute::Tasks
            && let Some(tasks_page_view) = &self.tasks_page_view
            && let Some(tasks_overlay) =
                crate::old_ui::views::tasks::render_overlay(&model.theme_colors, tasks_page_view, cx)
        {
            auth_blocked = true;
            root = root.child(tasks_overlay);
        }

        if model.agreement_render_state.visible {
            auth_blocked = true;
            let agreement_title = t!("UserAgreement.title");
            let agreement_accept_label = t!("UserAgreement.accept_button");
            root = root.child(crate::old_ui::overlays::user_agreement::render(
                model.agreement_render_state.document.clone(),
                model.window_width,
                model.window_height,
                model.theme_k,
                model.theme_accent,
                agreement_title,
                agreement_accept_label,
                model.agreement_render_state.scroll_handle.clone(),
                model.agreement_render_state.accept_unlocked,
                crate::old_ui::overlays::user_agreement::UserAgreementModalOptions::required_acceptance(
                ),
            ));
        }

        if !model.agreement_render_state.visible && model.diagnostics_visible {
            crate::old_ui::overlays::diagnostics::trigger_auto_sentry_submit(cx);
        }

        if !model.agreement_render_state.visible
            && model.diagnostics_visible
            && let Some(diagnostics_overlay) =
                crate::old_ui::overlays::diagnostics::render_diagnostics_overlay(
                    &model.theme_colors,
                    model.window_width,
                    model.window_height,
                    cx.global::<I18n>(),
                    cx.global::<crate::old_ui::state::diagnostics::DiagnosticsState>(),
                    cx.global::<crate::old_ui::views::settings::state::SettingsPageState>()
                        .error_report_sentry_auto,
                )
        {
            auth_blocked = true;
            root = root.child(diagnostics_overlay);
        }

        let should_render_update_modal = !model.agreement_render_state.visible
            && !model.diagnostics_visible
            && model.show_update_modal;
        if should_render_update_modal {
            let (
                release,
                downloading,
                task_id,
                snap,
                download_error,
                markdown_document,
                changelog_scroll_handle,
            ) = {
                let update_state: &UpdateState = cx.global::<UpdateState>();
                (
                    update_state.available.clone(),
                    update_state.downloading,
                    update_state.task_id.clone(),
                    update_state.last_task_snapshot.clone(),
                    update_state.download_error.clone(),
                    update_state.cached_md_document(),
                    update_state.changelog_scroll_handle.clone(),
                )
            };

            if let Some(release) = release {
                auth_blocked = true;
                let modal_duration = cx.global::<UpdateState>().modal_animation_duration;
                if !model.update_modal_visible
                    && let Some(started_at) = cx.global::<UpdateState>().modal_animation_started_at
                {
                    window.request_invalidation_at(
                        started_at + modal_duration + Duration::from_millis(1),
                        cx,
                    );
                }
                let markdown_view = if downloading {
                    None
                } else {
                    Some(self.sync_update_markdown_view(
                        &release,
                        markdown_document,
                        model.theme_colors,
                        model.theme_k > 0.5,
                        cx,
                    ))
                };
                if markdown_view.is_none() {
                    self.pause_update_markdown_view(cx);
                }

                root = root.child(crate::old_ui::overlays::update::render_modal(
                    release,
                    markdown_view,
                    changelog_scroll_handle,
                    model.window_width,
                    model.window_height,
                    model.update_modal_visible,
                    downloading,
                    task_id,
                    snap,
                    download_error,
                    model.theme_k,
                    modal_duration,
                    model.theme_accent,
                    cx.global::<I18n>(),
                ));
            } else {
                self.pause_update_markdown_view(cx);
            }
        } else {
            self.pause_update_markdown_view(cx);
        }

        if !model.agreement_render_state.visible {
            #[cfg(target_os = "linux")]
            if cx
                .global::<crate::old_ui::state::linux_runtime::LinuxRuntimeState>()
                .visible
            {
                auth_blocked = true;
                root = root.child(crate::old_ui::overlays::linux_runtime::render(
                    cx.global::<crate::old_ui::state::linux_runtime::LinuxRuntimeState>(),
                    &model.theme_colors,
                ));
            }

            if model.launcher_snapshot.show_modal {
                auth_blocked = true;
                root = root.child(crate::old_ui::overlays::launcher::render_launcher_overlay(
                    &model.launcher_snapshot,
                    window,
                    cx,
                ));
            }

            #[cfg(target_os = "windows")]
            if model.launch_prereq_visible {
                auth_blocked = true;
                let launch_prereq_state =
                    cx.global::<crate::old_ui::state::launch_prereq::LaunchPrereqState>();
                root = root.child(crate::old_ui::overlays::launch_prereq::render(
                    launch_prereq_state,
                    window,
                    cx,
                ));
            }
        }

        if !model.agreement_render_state.visible
            && let Some(modal) = crate::plugins::runtime::active_modal(cx)
        {
            auth_blocked = true;
            root = root.child(self.render_plugin_modal(modal, model, window, cx));
        }

        if model.toast_visible {
            let toast_state = cx.global::<crate::old_ui::components::toast::ToastState>();
            root = root.child(crate::old_ui::components::toast::render_overlay(
                window,
                cx,
                &model.theme_colors,
                model.now,
                toast_state,
                toast_state.overlay_options(),
            ));
        }

        if model.toast_breadcrumb_visible {
            let toast_state = cx.global::<crate::old_ui::components::toast::ToastState>();
            root = root.child(crate::old_ui::components::toast::render_breadcrumb_overlay(
                window,
                cx,
                &model.theme_colors,
                model.now,
                toast_state,
            ));
        }

        let active_page_id = match &model.route {
            RouteTarget::Builtin(route) => route.pathname(),
            RouteTarget::Plugin { page_id, .. } | RouteTarget::Tool { page_id, .. } => page_id.as_str(),
            RouteTarget::Tools => "/tools",
        };
        for injection in crate::plugins::runtime::render_injections(
            cx,
            InjectionSlot::MainRootOverlay,
            Some(active_page_id),
        ) {
            root = root.child(crate::old_ui::views::plugin::elements::render_validated_view_tree(
                &injection.tree,
                &injection.plugin_id,
                None,
                window,
                cx,
            ));
        }

        if !model.agreement_render_state.visible
            && !model.diagnostics_visible
            && let Some(game_diagnostics) = crate::old_ui::overlays::game_diagnostics::render(
                &model.theme_colors,
                model.window_width,
                model.window_height,
                cx.global::<crate::old_ui::state::game_diagnostics::GameDiagnosticsState>(),
            )
        {
            auth_blocked = true;
            root = root.child(game_diagnostics);
        }

        (root, auth_blocked)
    }

    fn render_plugin_modal(
        &mut self,
        modal: crate::plugins::runtime::PluginModalState,
        model: &MainWindowRenderModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = px(modal.width as f32).min((px(model.window_width_px) - px(32.)).max(px(0.)));
        let height = px(modal.height as f32).min((model.window_height - px(40.)).max(px(0.)));
        let close = Rc::new(|cx: &mut App| {
            crate::plugins::runtime::close_modal(cx);
        });
        let page = {
            let retained = window.use_keyed_state(
                SharedString::from(format!(
                    "plugin-modal-page/{}/{}",
                    modal.plugin_id, modal.page_id
                )),
                cx,
                |_, _| None::<Arc<bmcbl_plugin_runtime::ViewTree>>,
            );
            crate::plugins::runtime::track_page(window, cx, &modal.plugin_id, &modal.page_id);
            let registry = cx.global::<crate::plugins::runtime::PluginRegistry>();
            let error = registry.cached_page_error(&modal.plugin_id, &modal.page_id);
            let tree = if error.is_some() {
                retained.update(cx, |page, _| *page = None);
                None
            } else if let Some(tree) = registry.cached_page(&modal.plugin_id, &modal.page_id) {
                retained.update(cx, |page, _| *page = Some(tree.clone()));
                Some(tree)
            } else {
                crate::plugins::runtime::request_page_render(cx, &modal.plugin_id, &modal.page_id);
                // Keep the inputs mounted while the guest processes the action and renders again.
                retained.read(cx).clone()
            };
            if let Some(error) = error {
                crate::old_ui::views::plugin::elements::fallback_panel(error.to_string())
                    .into_any_element()
            } else if let Some(tree) = tree {
                crate::old_ui::views::plugin::elements::render_validated_view_tree(
                    &tree,
                    &modal.plugin_id,
                    Some(&modal.page_id),
                    window,
                    cx,
                )
            } else {
                crate::old_ui::views::plugin::elements::loading_panel(t!("MainWindow.loading_dialog"))
                    .into_any_element()
            }
        };
        let title = modal.title.clone();
        let content = crate::old_ui::components::dialog::container(&model.theme_colors, width)
            .h(height)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(22.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(Hsla {
                        a: 0.24,
                        ..model.theme_colors.border
                    })
                    .child(
                        div()
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(model.theme_colors.text_primary)
                            .child(title),
                    )
                    .child(
                        crate::old_ui::components::button::ghost_button(
                            &model.theme_colors,
                            "plugin-modal-close",
                            t!("common.close"),
                        )
                        .on_click(|_, _, cx| {
                            crate::plugins::runtime::close_modal(cx);
                        }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .px(px(22.0))
                    .py(px(18.0))
                    .child(page),
            );

        crate::old_ui::components::modal::dismissible_layer(
            content,
            Hsla {
                a: 0.28,
                ..gpui::black()
            },
            close,
            crate::old_ui::components::modal::DismissOptions::default(),
        )
    }

    fn sync_animation_suppressed(&mut self, suppressed: bool, cx: &mut Context<Self>) -> bool {
        if self.background_animation_suppressed == suppressed {
            return false;
        }

        self.background_animation_suppressed = suppressed;
        let _ = self.background_view.update(cx, |view, cx| {
            if view.set_animation_suppressed(suppressed) {
                cx.notify();
            }
        });
        true
    }

    fn sync_animation_policy(
        &mut self,
        update_render_state: &UpdateRenderState,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_animation_suppressed(update_render_state.suppress_background_animation_frames, cx)
    }

    fn sync_current_animation_policy(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let debug_enabled = cx.global::<DebugState>().enabled;
        let update_render_state = self.read_update_render_state(now, debug_enabled, cx);
        self.sync_animation_policy(&update_render_state, cx)
    }

    fn sync_update_markdown_view(
        &mut self,
        release: &ReleaseSummary,
        document: Arc<crate::old_ui::components::markdown::Document>,
        colors: crate::old_ui::theme::ThemeColors,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Entity<crate::old_ui::overlays::update::UpdateMarkdownView> {
        if let Some(view) = &self.update_markdown_view {
            let matches = view
                .read(cx)
                .matches(&release.tag, &document, &colors, dark);
            if matches {
                view.update(cx, |view, cx| {
                    if view.set_active(true) {
                        cx.notify();
                    }
                });
                return view.clone();
            }

            view.update(cx, |view, cx| {
                view.sync(release.tag.clone(), document.clone(), colors, dark);
                cx.notify();
            });
            return view.clone();
        }

        let view = cx.new(|_cx| {
            crate::old_ui::overlays::update::UpdateMarkdownView::new(
                release.tag.clone(),
                document,
                colors,
                dark,
            )
        });
        self.update_markdown_view = Some(view.clone());
        view
    }

    fn pause_update_markdown_view(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.update_markdown_view {
            view.update(cx, |view, _cx| {
                view.set_active(false);
            });
        }
    }

    fn read_agreement_render_state(&self, cx: &App) -> AgreementRenderState {
        let agreement: &AgreementState = cx.global::<AgreementState>();
        AgreementRenderState {
            visible: agreement.is_visible(),
            document: agreement.cached_document(),
            scroll_handle: agreement.agreement_scroll_handle.clone(),
            accept_unlocked: agreement.accept_unlocked,
        }
    }

    fn ensure_download_page_loaded(&mut self, force_refresh: bool, cx: &mut Context<Self>) {
        self.ensure_downloads_index(cx);

        let (loaded, loading, has_error) = {
            let s: &crate::old_ui::views::download::state::DownloadPageState =
                cx.global::<crate::old_ui::views::download::state::DownloadPageState>();
            (s.loaded, s.loading, s.error.is_some())
        };
        if loading {
            if force_refresh {
                cx.update_global(
                    |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                        s.force_refresh_next = true;
                    },
                );
            }
            return;
        }
        if (loaded || has_error) && !force_refresh {
            return;
        }

        let request_id = cx.update_global(
            |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                s.loading = true;
                s.error = None;
                s.force_refresh_next = false;
                s.versions_request_id = s.versions_request_id.wrapping_add(1);
                s.versions_request_id
            },
        );
        self.notify_download_page(cx);

        let load_task = gpui_tokio::Tokio::spawn_result(cx, async move {
            let remote = remote_versions::load(force_refresh).await?;
            let versions = remote
                .into_iter()
                .map(
                    |v| crate::old_ui::views::download::state::DownloadRemoteVersion {
                        architecture: v.architecture,
                        version: SharedString::from(v.version),
                        package_id: SharedString::from(v.package_id),
                        version_type: v.version_type,
                        build_type: SharedString::from(v.build_type),
                        archival_status: v.archival_status,
                        meta_present: v.meta_present,
                        md5: v.md5.map(SharedString::from),
                        is_gdk: v.is_gdk,
                    },
                )
                .collect::<Vec<_>>();
            Ok::<_, anyhow::Error>(versions)
        });

        let download_page_view = self.download_page_view.as_ref().map(Entity::downgrade);
        cx.spawn(async move |handle, cx| {
            let result = load_task.await;

            match result {
                Ok(versions) => {
                    let (applied, refresh_again) = cx.update_global(
                        |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                            if s.versions_request_id != request_id {
                                return (false, false);
                            }
                            let refresh_again = s.force_refresh_next;
                            s.versions = versions;
                            s.local_path_by_package.clear();
                            s.loaded = true;
                            s.loading = false;
                            s.error = None;
                            s.force_refresh_next = false;
                            (true, refresh_again)
                        },
                    )?;
                    if applied {
                        if let Some(view) = &download_page_view {
                            notify_weak_view(view, cx)?;
                        }
                        if refresh_again {
                            handle.update(cx, |this, cx| {
                                this.ensure_download_page_loaded(true, cx);
                            })?;
                        }
                    }
                }
                Err(e) => {
                    let applied = cx.update_global(
                        |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                            if s.versions_request_id != request_id {
                                return false;
                            }
                            s.loading = false;
                            s.error = Some(SharedString::from(e.to_string()));
                            true
                        },
                    )?;
                    if applied {
                        if let Some(view) = &download_page_view {
                            notify_weak_view(view, cx)?;
                        }
                    }
                }
            }

            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn ensure_curseforge_loaded(&mut self, cx: &mut Context<Self>) {
        let (loaded, loading, has_error) = cx.read_global(
            |s: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                (
                    s.curseforge_loaded,
                    s.curseforge_loading,
                    s.curseforge_error.is_some(),
                )
            },
        );
        if loaded || loading {
            return;
        }
        // Avoid refetch loops when the API is down; user can press refresh to clear the error.
        if has_error {
            return;
        }

        let request_id = cx.update_global(
            |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                s.curseforge_loading = true;
                s.curseforge_error = None;
                s.curseforge_metadata_request_id = s.curseforge_metadata_request_id.wrapping_add(1);
                s.curseforge_metadata_request_id
            },
        );
        self.notify_download_page(cx);

        let categories_task = gpui_tokio::Tokio::spawn_result(cx, async move {
            let client =
                crate::core::curseforge::CurseForgeClient::new().map_err(anyhow::Error::msg)?;
            let mut entries = client.fetch_categories().await
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .map(
                    |c| crate::old_ui::views::download::state::CurseForgeCategoryEntry {
                        id: c.id,
                        name: SharedString::from(c.name),
                        slug: SharedString::from(c.slug),
                        icon_url: c.icon_url.map(SharedString::from),
                        is_class: c.is_class.unwrap_or(false),
                        class_id: c.class_id,
                        parent_category_id: c.parent_category_id,
                    },
                )
                .collect::<Vec<_>>();
            entries.sort_by_key(|entry| entry.id);
            Ok::<_, anyhow::Error>(entries)
        });
        let versions_task = gpui_tokio::Tokio::spawn_result(cx, async move {
            let client =
                crate::core::curseforge::CurseForgeClient::new().map_err(anyhow::Error::msg)?;
            let versions = client.fetch_game_versions().await.map_err(anyhow::Error::msg)?;
            Ok::<_, anyhow::Error>(versions.into_iter().map(SharedString::from).collect::<Vec<_>>())
        });

        let download_page_view = self.download_page_view.as_ref().map(Entity::downgrade);
        let curseforge_view_epoch = cx
            .global::<crate::old_ui::views::download::state::DownloadPageState>()
            .curseforge_view_epoch;
        cx.spawn(async move |_this, cx| {
            let categories = categories_task.await;
            let category_status = match categories {
                Ok(entries) => {
                    let applied = cx.update_global(
                        |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                            if s.curseforge_view_epoch != curseforge_view_epoch
                                || s.curseforge_metadata_request_id != request_id
                            {
                                return false;
                            }
                            s.curseforge_categories = entries;
                            s.curseforge_categories_revision = s.curseforge_categories_revision.wrapping_add(1);
                            true
                        },
                    )?;
                    if !applied {
                        return Ok(());
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            };
            let versions = versions_task.await;
            match category_status.and(versions) {
                Ok(version_entries) => {
                    match cx.update_global(
                        |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                            if s.curseforge_view_epoch != curseforge_view_epoch
                                || s.curseforge_metadata_request_id != request_id
                            {
                                return false;
                            }
                            s.curseforge_versions = version_entries;
                            s.curseforge_loaded = true;
                            s.curseforge_loading = false;
                            s.curseforge_error = None;
                            true
                        },
                    ) {
                        Ok(true) => {
                            if let Some(view) = &download_page_view {
                                notify_weak_view(view, cx)?;
                            }
                        }
                        Ok(false) => {}
                        Err(err) => tracing::warn!("update_global failed: {err:?}"),
                    }
                }
                Err(e) => {
                    match cx.update_global(
                        |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                            if s.curseforge_view_epoch != curseforge_view_epoch
                                || s.curseforge_metadata_request_id != request_id
                            {
                                return false;
                            }
                            s.curseforge_loading = false;
                            s.curseforge_error = Some(SharedString::from(e.to_string()));
                            true
                        },
                    ) {
                        Ok(true) => {
                            if let Some(view) = &download_page_view {
                                notify_weak_view(view, cx)?;
                            }
                        }
                        Ok(false) => {}
                        Err(err) => tracing::warn!("update_global failed: {err:?}"),
                    }
                }
            }

            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn ensure_curseforge_controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn ensure_downloads_index(&mut self, cx: &mut Context<Self>) {
        let (loaded, loading) = {
            let s: &crate::old_ui::views::download::state::DownloadPageState =
                cx.global::<crate::old_ui::views::download::state::DownloadPageState>();
            (s.downloads_index_loaded, s.downloads_index_loading)
        };
        if loaded || loading {
            return;
        }

        let request_id = cx.update_global(
            |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                s.downloads_index_loading = true;
                s.downloads_index_request_id = s.downloads_index_request_id.wrapping_add(1);
                s.downloads_index_request_id
            },
        );
        self.notify_download_page(cx);

        let download_page_view = self.download_page_view.as_ref().map(Entity::downgrade);
        cx.spawn(async move |handle, cx| {
            let dir = crate::utils::file_ops::game_downloads_dir();
            let result = crate::tasks::runtime::blocking::run_io(move || {
                let mut out = std::collections::HashSet::new();
                let rd = std::fs::read_dir(dir).map_err(|error| error.to_string())?;
                for entry in rd {
                    let entry = entry.map_err(|error| error.to_string())?;
                    if entry
                        .file_type()
                        .map_err(|error| error.to_string())?
                        .is_file()
                    {
                        if let Some(name) = entry.file_name().to_str() {
                            out.insert(SharedString::from(name.to_string()));
                        }
                    }
                }
                Ok::<_, String>(out)
            })
            .await;

            let applied = cx.update_global(
                |s: &mut crate::old_ui::views::download::state::DownloadPageState, _cx| {
                    if s.downloads_index_request_id != request_id {
                        return false;
                    }
                    s.downloads_index_loading = false;
                    match result {
                        Ok(Ok(set)) => {
                            s.local_files = set;
                            s.downloads_index_loaded = true;
                        }
                        Ok(Err(error)) | Err(error) => {
                            tracing::warn!(%error, "download index refresh failed");
                            s.downloads_index_loaded = false;
                        }
                    }
                    true
                },
            )?;
            if applied {
                if let Some(view) = &download_page_view {
                    notify_weak_view(view, cx)?;
                }
                handle.update(cx, |_, cx| cx.notify())?;
            }

            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn ensure_download_prefs_loaded(&mut self, cx: &mut Context<Self>) -> bool {
        if self.download_prefs_loaded {
            return true;
        }
        if self.download_prefs_load_started {
            return false;
        }

        self.download_prefs_load_started = true;
        cx.spawn(async move |handle, cx| {
            let result = crate::tasks::runtime::blocking::run_io(
                crate::core::ui_prefs::load_download_ui_prefs,
            )
            .await;

            handle.update(cx, |this, cx| {
                this.download_prefs_load_started = false;
                this.download_prefs_loaded = true;
                match result {
                    Ok(prefs) => this.download_prefs_cache = prefs,
                    Err(error) => {
                        tracing::warn!(%error, "load download ui prefs failed");
                        this.download_prefs_cache = None;
                    }
                }
                cx.notify();
            })?;

            Ok::<(), anyhow::Error>(())
        })
        .detach_logged(cx);

        false
    }

    fn ensure_download_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.download_controls_initialized {
            return;
        }
        if !self.ensure_download_prefs_loaded(cx) {
            return;
        }

        let prefs = self.download_prefs_cache.as_ref();
        let initial_page_size = prefs
            .as_ref()
            .map(|p| p.page_size)
            .unwrap_or(10)
            // Keep per-page rendering cheap while still allowing small user tweaks.
            .clamp(8, 12);
        let initial_filter = prefs
            .as_ref()
            .map(|p| p.channel_filter.as_str())
            .unwrap_or("release");
        let initial_filter = match initial_filter {
            "release" => crate::old_ui::views::download::state::DownloadChannelFilter::Release,
            "beta" => crate::old_ui::views::download::state::DownloadChannelFilter::Beta,
            "preview" => crate::old_ui::views::download::state::DownloadChannelFilter::Preview,
            _ => crate::old_ui::views::download::state::DownloadChannelFilter::All,
        };
        let initial_loader_filter = prefs
            .as_ref()
            .map(|prefs| prefs.loader_filter.as_str())
            .filter(|filter| !filter.is_empty())
            .unwrap_or_else(|| {
                prefs
                    .as_ref()
                    .is_some_and(|prefs| prefs.channel_filter == "loader_supported")
                    .then_some("levilamina")
                    .unwrap_or("all")
            });
        let initial_loader_filter = match initial_loader_filter {
            "vanilla" => crate::old_ui::views::download::state::DownloadLoaderFilter::Vanilla,
            "levilamina" => crate::old_ui::views::download::state::DownloadLoaderFilter::LeviLamina,
            _ => crate::old_ui::views::download::state::DownloadLoaderFilter::All,
        };

        // Create search input and channel select once and keep subscriptions alive in MainWindowView.
        let search_placeholder = t!("DownloadPage.search_game");
        let (search_input, page_jump_input) = cx.update_global(
            |s: &mut crate::old_ui::views::download::state::DownloadPageState, cx| {
                s.page_size = initial_page_size;
                s.channel_filter = initial_filter;
                s.loader_filter = initial_loader_filter;
                s.search_query = SharedString::from("");
                s.page_index = 0;

                if s.search_input.is_none() {
                    let input = cx.new(|cx| {
                        let mut st = InputState::new(window, cx);
                        st.set_placeholder(search_placeholder.clone(), cx);
                        st
                    });
                    s.search_input = Some(input);
                }

                if s.page_jump_input.is_none() {
                    let input = cx.new(|cx| {
                        let mut st = InputState::new(window, cx);
                        st.set_placeholder(SharedString::from("1/1"), cx);
                        st
                    });
                    s.page_jump_input = Some(input);
                }

                (s.search_input.clone(), s.page_jump_input.clone())
            },
        );
        if let Some(input) = page_jump_input {
            self.download_controls_subscriptions.push(
                crate::old_ui::views::download::subscribe_page_jump(&input, cx),
            );
        }
        let (initial_invalidate_seq, initial_invalidate_pending) = cx.read_global(
            |s: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                (
                    s.curseforge_invalidate_seq,
                    s.curseforge_invalidate_task.is_some(),
                )
            },
        );
        self.download_curseforge_invalidate_seq_seen = initial_invalidate_seq;
        self.download_curseforge_invalidate_pending_seen = initial_invalidate_pending;

        let sub = cx.observe_global::<crate::old_ui::views::download::state::DownloadPageState>(
            |this, cx| {
                let route = crate::old_ui::navigation::current_route(cx);
                let (
                    tab,
                    invalidate_seq,
                    invalidate_pending,
                    curseforge_loaded,
                    curseforge_loading,
                ) = cx.read_global(
                    |s: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                        (
                            s.tab,
                            s.curseforge_invalidate_seq,
                            s.curseforge_invalidate_task.is_some(),
                            s.curseforge_loaded,
                            s.curseforge_loading,
                        )
                    },
                );

                if route != AppRoute::Download
                    || tab != crate::old_ui::views::download::state::DownloadTab::ResourcePack
                {
                    return;
                }

                let invalidate_changed =
                    this.download_curseforge_invalidate_seq_seen != invalidate_seq;
                let pending_changed =
                    this.download_curseforge_invalidate_pending_seen != invalidate_pending;
                if !invalidate_changed && !pending_changed {
                    return;
                }

                this.download_curseforge_invalidate_seq_seen = invalidate_seq;
                this.download_curseforge_invalidate_pending_seen = invalidate_pending;

                if invalidate_pending {
                    return;
                }

                if !curseforge_loaded && !curseforge_loading {
                    this.ensure_curseforge_loaded(cx);
                }
                crate::old_ui::views::download::curseforge::ensure_results_loaded(cx);
                this.notify_download_page(cx);
            },
        );
        self.download_controls_subscriptions.push(sub);

        let refresh_sub = cx
            .observe_global::<crate::old_ui::views::download::state::DownloadPageState>(|this, cx| {
                let route = crate::old_ui::navigation::current_route(cx);
                if route != AppRoute::Download {
                    return;
                }

                let (tab, force_refresh_next, loading) = cx.read_global(
                    |s: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                        (s.tab, s.force_refresh_next, s.loading)
                    },
                );

                if tab != crate::old_ui::views::download::state::DownloadTab::Game
                    || !force_refresh_next
                    || loading
                {
                    return;
                }

                this.ensure_download_page_loaded(true, cx);
                this.notify_download_page(cx);
            });
        self.download_controls_subscriptions.push(refresh_sub);

        let overlay_sub = cx
            .observe_global::<crate::old_ui::views::download::state::DownloadPageState>(|this, cx| {
                let route = crate::old_ui::navigation::current_route(cx);
                let active = page_overlay::download_visible(
                    cx.global::<crate::old_ui::views::download::state::DownloadPageState>(),
                );
                let should_notify = this.download_overlay_active != active;
                this.download_overlay_active = active;

                if should_notify && route == AppRoute::Download {
                    cx.notify();
                }
            });
        self.download_controls_subscriptions.push(overlay_sub);

        if let Some(input) = search_input {
            let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let query = input.read(cx).value();
                    cx.update_global(|s: &mut crate::old_ui::views::download::state::DownloadPageState, cx| {
                        if matches!(s.tab, crate::old_ui::views::download::state::DownloadTab::ResourcePack) {
                            s.curseforge_search_commit_task.take();
                            s.curseforge_search_commit_seq =
                                s.curseforge_search_commit_seq.wrapping_add(1);
                            let seq = s.curseforge_search_commit_seq;
                            let query = query.clone();
                            let task = cx.spawn(async move |_this, cx| {
                                Timer::after(Duration::from_millis(180)).await;
                                let _ = cx.update_global(
                                    |s: &mut crate::old_ui::views::download::state::DownloadPageState, cx| {
                                        if s.curseforge_search_commit_seq != seq
                                            || !matches!(
                                                s.tab,
                                                crate::old_ui::views::download::state::DownloadTab::ResourcePack
                                            )
                                        {
                                            return;
                                        }
                                        s.curseforge_search_commit_task = None;
                                        if s.search_query.as_ref() == query.as_ref() {
                                            return;
                                        }
                                        s.search_query = query;
                                        s.page_index = 0;
                                        s.curseforge_page_index = 0;
                                        crate::old_ui::views::download::curseforge::
                                            schedule_invalidation(s, cx);
                                    },
                                );
                            });
                            s.curseforge_search_commit_task = Some(task);
                            return;
                        }
                        if s.search_query.as_ref() == query.as_ref() {
                            return;
                        }
                        s.search_query = query;
                        s.page_index = 0;
                        s.curseforge_page_index = 0;
                    });
                    if cx.global::<crate::old_ui::views::download::state::DownloadPageState>().tab == crate::old_ui::views::download::state::DownloadTab::Plugin {
                        crate::old_ui::views::download::plugins::load(cx,false);
                    }
                    this.notify_download_page(cx);
                    this.save_download_ui_prefs_throttled(cx);
                }
            });
            self.download_controls_subscriptions.push(sub);
        }

        self.download_controls_initialized = true;
    }

    fn save_download_ui_prefs_throttled(&mut self, cx: &mut Context<Self>) {
        const MIN_INTERVAL_MS: u64 = 900;
        let now = Instant::now();
        if let Some(last) = self.download_prefs_last_save {
            if now.duration_since(last).as_millis() as u64 <= MIN_INTERVAL_MS {
                return;
            }
        }

        let (search_query, channel_filter, loader_filter, page_size) = cx.read_global(
            |s: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                (
                    s.search_query.to_string(),
                    s.channel_filter,
                    s.loader_filter,
                    s.page_size,
                )
            },
        );

        let filter_str = match channel_filter {
            crate::old_ui::views::download::state::DownloadChannelFilter::All => "all",
            crate::old_ui::views::download::state::DownloadChannelFilter::Release => "release",
            crate::old_ui::views::download::state::DownloadChannelFilter::Beta => "beta",
            crate::old_ui::views::download::state::DownloadChannelFilter::Preview => "preview",
        }
        .to_string();
        let loader_filter = match loader_filter {
            crate::old_ui::views::download::state::DownloadLoaderFilter::All => "all",
            crate::old_ui::views::download::state::DownloadLoaderFilter::Vanilla => "vanilla",
            crate::old_ui::views::download::state::DownloadLoaderFilter::LeviLamina => "levilamina",
        }
        .to_string();

        let prefs = crate::core::ui_prefs::DownloadUiPrefs {
            search_query,
            channel_filter: filter_str,
            loader_filter,
            page_size,
        };

        self.download_prefs_cache = Some(prefs.clone());
        self.download_prefs_loaded = true;
        self.download_prefs_last_save = Some(now);
        cx.spawn(async move |_this, cx| {
            let result = cx
                .background_spawn(
                    async move { crate::core::ui_prefs::save_download_ui_prefs(&prefs) },
                )
                .await;

            match result {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!("save download ui prefs failed: {error}");
                }
            }
        })
        .detach();
    }
}

fn same_theme_factor(left: f32, right: f32) -> bool {
    (left - right).abs() <= f32::EPSILON
}

fn same_optional_hsla(left: Option<Hsla>, right: Option<Hsla>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => same_hsla(left, right),
        (None, None) => true,
        _ => false,
    }
}

fn same_hsla(left: Hsla, right: Hsla) -> bool {
    same_theme_factor(left.h, right.h)
        && same_theme_factor(left.s, right.s)
        && same_theme_factor(left.l, right.l)
        && same_theme_factor(left.a, right.a)
}

impl Render for MainWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_started = Instant::now();
        let frame_now = window.animation_time();
        self.ensure_global_reactor_subscriptions(window, cx);
        if !self.runtime_font_logged {
            self.runtime_font_logged = true;
            info!(
                "runtime_text_style: window_font_family={}",
                window.text_style().font_family
            );
        }
        let update_state_changed = self.sync_update_state(frame_now, cx);
        let model = self.build_render_model(frame_now, window, cx);
        self.maybe_apply_launcher_visibility(&model.launcher_snapshot, window, cx);
        let _ = self.sync_animation_policy(&model.update_render_state, cx);
        crate::old_ui::hooks::launcher::sync_state(frame_now, cx);
        self.ensure_chrome_view_loaded(window, cx);
        if self.startup_deferred_ready {
            self.ensure_startup_route_bootstrapped(cx);
            self.ensure_route_controls(model.builtin_route, window, cx);
        }
        if update_state_changed {
            cx.notify();
        }

        let page = self.render_active_page(
            &model.route,
            model.route_transition_direction,
            model.route_transition_active,
        );
        let (root, mut auth_blocked) = self.compose_root(&model, page, window, cx);
        #[cfg(windows)]
        {
            auth_blocked |= crate::old_ui::overlays::storage_migration::visible(cx);
        }
        let root = self
            .compose_easter_egg(root, &model, window, cx)
            .on_drop(cx.listener(|_, paths: &ExternalPaths, window, cx| {
                #[cfg(windows)]
                if crate::old_ui::overlays::storage_migration::visible(cx) {
                    return;
                }
                crate::old_ui::window::import::open_dropped_import_any(paths.paths(), window, cx);
            }));
        auth_blocked |= self.easter_egg.is_active();

        let import_overlay =
            crate::old_ui::window::import::render_import_overlay(&model.theme_colors, window, cx);
        let plugin_modal_open = !model.agreement_render_state.visible
            && crate::plugins::runtime::active_modal(cx).is_some();
        let plugin_details_open = model.builtin_route == AppRoute::Download
            && cx
                .global::<crate::old_ui::views::download::state::DownloadPageState>()
                .plugin_details_open();
        let root = root.when(
            import_overlay.is_none() && (plugin_modal_open || plugin_details_open),
            |root| {
                root.capture_key_down(move |event, _, cx| {
                    if event.keystroke.key == "escape" {
                        if plugin_modal_open {
                            crate::plugins::runtime::close_modal(cx);
                        } else {
                            crate::old_ui::views::download::plugins::close_details(cx);
                        }
                        cx.stop_propagation();
                    }
                })
            },
        );
        let root = if let Some(import_overlay) = import_overlay {
            auth_blocked = true;
            root.child(import_overlay)
        } else {
            root
        };

        // Optional runtime notices wait until the old UI's existing agreement,
        // update, explicit launch, diagnostics, import, and other overlays are clear.
        // The backend keeps the request until a specific offer is accepted/dismissed.
        #[cfg(any(windows, target_os = "linux"))]
        let root = {
            let visible = crate::old_ui::overlays::bloader_update::can_present(
                self.startup_deferred_ready,
                auth_blocked,
                !self.bloader_update_offers.is_empty(),
            );
            let offers = if visible { self.bloader_update_offers.clone() } else { Vec::new() };
            let layer = if visible {
                crate::old_ui::overlays::bloader_update::render(&model.theme_colors, &offers)
            } else {
                Empty.into_any_element()
            };
            auth_blocked |= visible;
            root.child(crate::ui::components::modal::retained_dialog_keyboard(
                layer,
                "legacy-bloader-update-keyboard",
                visible,
                move |_| crate::core::minecraft::launcher::bloader::dismiss_updates(&offers),
                window,
                cx,
            ))
        };

        // Dropdown menus are a window-level overlay surface. Render them after every modal,
        // including the Import overlay, so a trigger inside a modal cannot paint its menu below
        // the modal backdrop/card or be clipped by the modal's scrolling content.
        let root = root.child(
            div()
                .absolute()
                .inset_0()
                .child(self.dropdown_overlay_view.clone()),
        );

        if let Some(chrome) = &self.chrome_view
            && self.last_auth_blocked != Some(auth_blocked)
        {
            chrome.update(cx, |chrome, cx| {
                chrome.set_auth_blocked(auth_blocked, window, cx)
            });
            self.last_auth_blocked = Some(auth_blocked);
        }
        let root = root.when(!auth_blocked, |root| {
            root.on_key_down(chrome_view::navigate_focus)
        });

        let render_elapsed = render_started.elapsed();
        if render_elapsed >= Duration::from_millis(16) {
            warn!(
                route = ?model.route,
                elapsed_ms = render_elapsed.as_millis(),
                width = model.window_width_px,
                height = model.window_height / px(1.),
                update_modal_animating = model.update_modal_animating,
                update_state_changed,
                "main window render slow"
            );
        } else {
            trace!(
                route = ?model.route,
                elapsed_ms = render_elapsed.as_millis(),
                width = model.window_width_px,
                height = model.window_height / px(1.),
                update_modal_animating = model.update_modal_animating,
                update_state_changed,
                "main window render"
            );
        }

        if model.debug_enabled {
            crate::old_ui::window::debug::state::record_main_window_render_finished(
                render_started.elapsed(),
            );
        }

        if model.theme_animating {
            crate::old_ui::animation::request_layout_frame(window);
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::route_transition_direction;
    use crate::old_ui::navigation::{AppRoute, RouteTarget};

    #[test]
    fn c4_easter_egg_logic() {
        super::easter_egg::verify_easter_egg_logic();
    }

    #[test]
    fn route_transition_follows_navigation_order() {
        assert_eq!(route_transition_direction(Some(0), 5), 1.0);
        assert_eq!(route_transition_direction(Some(5), 0), -1.0);
        assert_eq!(route_transition_direction(Some(2), 3), 1.0);
        assert_eq!(route_transition_direction(Some(3), 2), -1.0);
        assert_eq!(route_transition_direction(Some(3), 3), 0.0);
        assert_eq!(route_transition_direction(None, 3), 0.0);
    }

    struct TransitionProbe {
        states: std::rc::Rc<std::cell::RefCell<Vec<gpui::EntityId>>>,
    }

    impl gpui::Render for TransitionProbe {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let state = window.use_keyed_state("nested-page-state", cx, |_, _| ());
            self.states.borrow_mut().push(state.entity_id());
            gpui::div()
        }
    }

    struct TransitionPage {
        child: gpui::Entity<TransitionProbe>,
        transition_active: bool,
    }

    impl gpui::Render for TransitionPage {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{IntoElement as _, ParentElement as _};
            super::render_route_page_transition(
                gpui::div().child(self.child.clone()).into_any_element(),
                &RouteTarget::Builtin(AppRoute::Download),
                1.,
                self.transition_active,
            )
        }
    }

    #[gpui::test]
    fn route_completion_preserves_nested_page_state(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let states = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let child = cx.new(|_| TransitionProbe {
            states: states.clone(),
        });
        let (root, visual) = cx.add_window_view(|_, _| TransitionPage {
            child,
            transition_active: true,
        });
        let before = *states.borrow().last().expect("initial page state");
        root.update(visual, |root, cx| {
            root.transition_active = false;
            cx.notify();
        });
        assert_eq!(
            *states.borrow().last().expect("updated page state"),
            before,
            "finishing the outer transition must preserve nested image and animation state"
        );
    }
}
