use crate::core::minecraft::remote_versions;
use crate::plugins::events::InjectionSlot;
use crate::tasks::TaskStage;
use crate::ui::components::color_picker::normalize_hex_color;
use crate::ui::components::input::{InputEvent, InputState};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::navigation::{AppRoute, RouteTarget};
use crate::ui::state::agreement::AgreementState;
use crate::ui::state::debug::DebugState;
use crate::ui::state::i18n::I18n;
use crate::ui::state::launcher::LauncherState;
use crate::ui::state::theme::ThemeState;
use crate::ui::state::update::UpdateState;
use crate::utils::updater::ReleaseSummary;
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
pub(crate) mod startup_entrance;
mod support;
mod update_flow;

use background_support::*;
use support::*;

pub(crate) use background::startup_trace_elapsed_ms;
pub(crate) use chrome_view::notifications::notification_preview;
pub(crate) use chrome::{
    AppChromeState, finish_instance_switch, launch_current_instance, replay_startup_preview,
    show_add_instance,
    show_instance_actions, show_instance_cover_for, show_instance_icon, show_instance_icon_for, show_launcher,
};
pub(crate) fn show_tasks(cx: &mut gpui::App) {
    crate::ui::navigation::set_route(cx, AppRoute::Tasks);
}

pub(crate) const MAIN_WINDOW_INITIAL_SIZE: Size<Pixels> = size(px(1069.), px(660.));
pub(crate) const MAIN_WINDOW_MIN_SIZE: Size<Pixels> = size(px(760.), px(600.));

const STARTUP_ROUTE_BOOTSTRAP_DELAY: Duration = Duration::from_millis(80);
const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_millis(900);
const STARTUP_INTERACTION_WARMUP_DELAY: Duration = Duration::from_millis(1500);
const STARTUP_INTERACTION_WARMUP_STEP_DELAY: Duration = Duration::from_millis(80);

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

fn route_transition_direction(from_index: Option<usize>, to_index: usize) -> f32 {
    match from_index {
        Some(from_index) if to_index > from_index => 1.0,
        Some(from_index) if to_index < from_index => -1.0,
        _ => 0.0,
    }
}

const ROUTE_ENTRANCE_DURATION: Duration = Duration::from_millis(240);

#[derive(Default)]
struct RouteEntrance {
    observed: Option<Instant>,
    generation: usize,
    flight: Option<(Instant, Pixels)>,
}

impl RouteEntrance {
    fn update(
        &mut self,
        changed: Option<Instant>,
        now: Instant,
        direction: f32,
        enabled: bool,
    ) {
        if !enabled {
            self.observed = changed;
            self.flight = None;
            return;
        }
        if self.observed == changed {
            return;
        }
        self.observed = changed;
        if changed.is_none() {
            return;
        }
        // Let the renderer keep sampling the same track on interruption. A new
        // page is interactive immediately and inherits the in-flight transform.
        if self.flight.is_some_and(|(started, _)| {
            now.saturating_duration_since(started) < ROUTE_ENTRANCE_DURATION
        }) {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        // Registered routes may share one slot, so zero still gets an entrance.
        self.flight = Some((now, px(7. * if direction == 0. { 1. } else { direction })));
    }
}

fn render_route_page_transition(page: AnyElement, entrance: &RouteEntrance) -> AnyElement {
    let (animation, offset, alpha) = entrance.flight.map_or_else(
        || (crate::ui::animation::settled_animation(), px(0.), 1.),
        |(_, offset)| (crate::ui::animation::ease_out_cubic_motion(ROUTE_ENTRANCE_DURATION), offset, 0.62),
    );
    // Keep layout, hitboxes and chrome fixed. Capture the clipped page once so
    // text, SVGs and scroll masks all move with one subpixel presentation sample.
    div()
        .absolute().inset_0().size_full().overflow_hidden()
        .child(
            div().size_full().child(page)
                .with_visual_animation(
                    ("main-route-entrance", entrance.generation),
                    animation.with_property(AnimationProperty::clipped_translation_opacity(
                        point(offset, px(0.)), Point::default(), alpha, 1.,
                    )),
                )
                .expect("route entrance is presentation-only"),
        )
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
    document: std::sync::Arc<crate::ui::components::markdown::Document>,
    scroll_handle: ScrollHandle,
    accept_unlocked: bool,
}

struct MainWindowRenderModel {
    now: Instant,
    route: RouteTarget,
    builtin_route: AppRoute,
    theme_k: f32,
    theme_accent: Option<Hsla>,
    theme_colors: crate::ui::theme::ThemeColors,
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
    launcher_snapshot: Arc<crate::ui::hooks::launcher::LauncherSnapshot>,
    #[cfg(target_os = "windows")]
    launch_prereq_visible: bool,
    toast_visible: bool,
    toast_breadcrumb_visible: bool,
    route_transition_direction: f32,
}

pub struct MainWindowView {
    window_id: u64,
    background_view: Entity<background::AppBackgroundView>,
    dropdown_overlay_view: Entity<dropdown_overlay::DropdownOverlayView>,
    settings_overlay_view: Entity<page_overlay::PageOverlayView>,
    download_overlay_view: Entity<page_overlay::PageOverlayView>,
    chrome_view: Option<Entity<chrome_view::AppChromeView>>,
    // 页面视图懒加载：首次进入路由时才创建，离开时可按需释放
    account_page_view: Option<Entity<chrome::auth::AccountPage>>,
    home_page_view: Option<Entity<crate::ui::views::home::HomePageView>>,
    download_page_view: Option<Entity<crate::ui::views::download::DownloadPageView>>,
    manage_page_view: Option<Entity<crate::ui::views::manage::ManagePageView>>,
    settings_page_view: Option<Entity<crate::ui::views::settings::SettingsPageView>>,
    tasks_page_view: Option<Entity<crate::ui::views::tasks::TasksPageView>>,
    plugin_page_view: Option<Entity<crate::ui::views::plugin::PluginPageView>>,
    plugin_page_key: Option<(String, String)>,
    recent_plugin_page_view: Option<Entity<crate::ui::views::plugin::PluginPageView>>,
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
    launcher_snapshot: Arc<crate::ui::hooks::launcher::LauncherSnapshot>,
    update_markdown_view: Option<Entity<crate::ui::overlays::update::UpdateMarkdownView>>,
    settings_load_started: bool,
    background_animation_suppressed: bool,
    last_route_for_side_effects: Option<RouteTarget>,
    // The residency policy is centralized: one inactive route may stay warm next to the active
    // route. Page implementations do not need cache hooks or special navigation code.
    recent_page_target: Option<RouteTarget>,
    route_transition_started_at: Option<Instant>,
    route_entrance: RouteEntrance,
    startup_entrance: startup_entrance::Entrance,
    startup_frame: startup_entrance::Frame,
    runtime_font_logged: bool,
    startup_route_bootstrapped: bool,
    startup_deferred_ready: bool,
    was_window_minimized: bool,
    last_diagnostics_render_signature: (Option<String>, Option<String>, bool, bool),
    diagnostics_visible: bool,
    agreement_render_state: Arc<AgreementRenderState>,
    last_auth_blocked: Option<bool>,
    last_handled_game_launch: Option<String>,
    game_diagnostics_listener_installed: bool,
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
            cx.observe_global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>(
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
                        |state: &mut crate::ui::state::game_diagnostics::GameDiagnosticsState, _| {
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
                        let was_open = cx.global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>()
                            .pending.is_some();
                        cx.update_global(
                            |state: &mut crate::ui::state::game_diagnostics::GameDiagnosticsState, _| {
                                state.receive_report(report);
                            },
                        );
                        let is_open = cx.global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>()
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
        snapshot: &crate::ui::hooks::launcher::LauncherSnapshot,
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
                    .global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>()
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

        let initial_route = crate::ui::navigation::current_route_target(cx);
        self.handle_route_change(initial_route, cx);
        self.startup_route_bootstrapped = true;
    }

    fn is_window_minimized(window: &Window) -> bool {
        window.is_minimized()
    }

    fn maybe_trim_working_set_on_minimize(&mut self, window: &Window, cx: &mut Context<Self>) {
        let is_minimized = Self::is_window_minimized(window);
        if is_minimized == self.was_window_minimized {
            return;
        }

        self.was_window_minimized = is_minimized;
        if !is_minimized {
            return;
        }

        // Memory pressure wins over navigation locality. The active page remains available while
        // the single inactive resident is released before the OS working-set trim.
        self.recent_page_target = None;
        let active_target = crate::ui::navigation::current_route_target(cx);
        self.evict_nonresident_pages(&active_target, None, cx);

        info!("window_minimized: scheduling working set trim");
        crate::utils::memory::spawn_working_set_trim_task("window_minimized");
    }

    fn build_render_model(
        &mut self,
        now: Instant,
        window: &Window,
        cx: &App,
    ) -> MainWindowRenderModel {
        let route = crate::ui::navigation::current_route_target(cx);
        let builtin_route = match &route {
            RouteTarget::Builtin(route) => *route,
            _ => AppRoute::Home,
        };
        let debug_enabled = cx.global::<DebugState>().enabled;
        let update_render_state = self.read_update_render_state(now, debug_enabled, cx);
        let theme = cx.global::<ThemeState>();
        let (theme_k, theme_accent) = (theme.factor(now), theme.accent);
        let theme_colors = theme.colors(now);
        let theme_animating = theme.is_animating(now);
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
            .global::<crate::ui::state::launch_prereq::LaunchPrereqState>()
            .needs_attention();
        let (toast_visible, toast_breadcrumb_visible) = {
            let toast_state = cx.global::<crate::ui::components::toast::ToastState>();
            let window_id = window.window_handle().window_id();
            (
                crate::ui::components::toast::has_visible_toasts(window_id, now, toast_state),
                crate::ui::components::toast::has_visible_breadcrumb(window_id, now, toast_state),
            )
        };
        let route_transition_direction = route_transition_direction(
            self.recent_page_target
                .as_ref()
                .map(|previous| previous.visual_index(cx)),
            route.visual_index(cx),
        );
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
        }
    }

    fn render_active_page(
        &self,
        route: &RouteTarget,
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
            RouteTarget::Builtin(AppRoute::Account) => optional_page_view_element(
                AppRoute::Account.pathname(), self.account_page_view.clone(),
            ),
            RouteTarget::Tools => crate::ui::views::tools::ToolsPage.into_any_element(),
            RouteTarget::Diagnostics => crate::ui::views::tools::DiagnosticsPage.into_any_element(),
            RouteTarget::Plugin { .. } | RouteTarget::Tool { .. } => {
                let route_key = route.pathname();
                optional_page_view_element(route_key.as_ref(), self.plugin_page_view.clone())
            }
        };

        render_route_page_transition(page, &self.route_entrance)
    }

    fn compose_root(
        &mut self,
        model: &MainWindowRenderModel,
        page: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Div, bool) {
        let mut auth_blocked = false;
        // Keep the photo in a single reactive layer beneath every page. Switching
        // sources in Settings must not depend on a route change or a modal opening.
        let mut root = div()
            .relative()
            .size_full()
            .bg(model.theme_colors.bg)
            .text_color(model.theme_colors.text_primary)
            .child(self.background_view.clone());
        let page_top = crate::ui::components::page_shell::compact_chrome_extra(model.window_width);
        root = if page_top > px(0.) {
            root.child(div().absolute().left_0().right_0().top(page_top).bottom_0().child(page))
        } else {
            root.child(page)
        };
        // Like the HTML top layer, modal surfaces and their hit targets sit above
        // page notifications. A stale actionable toast must not intercept the
        // primary button in a newly opened dialog or right-side sheet.
        if model.toast_visible {
            use crate::ui::components::toast::{
                ToastPlacement, ToastSlideDirection, ToastStackDirection,
            };
            let toast_state = cx.global::<crate::ui::components::toast::ToastState>();
            let mut options = toast_state.overlay_options();
            if matches!(&model.route, RouteTarget::Builtin(AppRoute::Home)) {
                if model.window_width <= px(860.) {
                    options.placement = ToastPlacement::TopCenter;
                    options.stack_direction = ToastStackDirection::Down;
                    options.slide_direction = ToastSlideDirection::FromTop;
                    options.insets.top = px(70.) + page_top;
                } else {
                    options.placement = ToastPlacement::BottomRight;
                    // Long notifications must not grow over the launch button
                    // or the centered instance strip.
                    options.insets.left = model.window_width * 0.5 + px(145.);
                }
            }
            root = root.child(crate::ui::components::toast::render_overlay(
                window,
                cx,
                &model.theme_colors,
                model.now,
                toast_state,
                options,
            ));
        }

        if model.toast_breadcrumb_visible {
            let toast_state = cx.global::<crate::ui::components::toast::ToastState>();
            root = root.child(crate::ui::components::toast::render_breadcrumb_overlay(
                window,
                cx,
                &model.theme_colors,
                model.now,
                toast_state,
            ));
        }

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

        #[cfg(target_os = "windows")]
        if model.route == RouteTarget::Diagnostics
            && let Some(overlay) = crate::ui::views::tools::render_diagnostics_preflight(
                &model.theme_colors, size(model.window_width, model.window_height), cx,
            )
        {
            auth_blocked = true;
            root = root.child(overlay);
        }

        if matches!(model.route, RouteTarget::Tools | RouteTarget::Diagnostics)
            && let Some(console) = crate::ui::views::tools::render_console(&model.theme_colors, model.window_width, cx)
        {
            auth_blocked = true;
            root = root.child(console);
        }

        if (model.route == RouteTarget::Diagnostics
            || (model.route == RouteTarget::Tools
                && cx.global::<crate::ui::state::diagnostics::DiagnosticsState>().tools_console_logs_here))
            && let Some(overlay) = crate::ui::views::settings::render_diagnostics_tools_overlay(
                &model.theme_colors, model.window_width, model.window_height, cx,
            )
        {
            auth_blocked = true;
            root = root.child(overlay);
        }

        if model.builtin_route == AppRoute::Manage
            && let Some(manage_page_view) = &self.manage_page_view
            && let Some(manage_overlay) = crate::ui::views::manage::render_manage_overlay(
                &model.theme_colors,
                cx.global::<I18n>(),
                manage_page_view,
                size(model.window_width, model.window_height),
                cx,
            )
        {
            auth_blocked = true;
            root = root.child(manage_overlay);
        }

        if model.builtin_route == AppRoute::Account
            && let Some(page) = &self.account_page_view
            && let Some(overlay) =
                chrome::auth::render_login_overlay(&model.theme_colors, page, model.now, cx)
        {
            auth_blocked = true;
            root = root.child(overlay);
        }

        if model.builtin_route == AppRoute::Tasks
            && let Some(tasks_page_view) = &self.tasks_page_view
            && let Some(tasks_overlay) =
                crate::ui::views::tasks::render_overlay(&model.theme_colors, tasks_page_view, cx)
        {
            auth_blocked = true;
            root = root.child(tasks_overlay);
        }

        auth_blocked |= model.agreement_render_state.visible;
        let agreement_open = cx.global::<AgreementState>().shows_standalone();
        let agreement_layer = if agreement_open {
            let agreement_title = t!("UserAgreement.title");
            let agreement_accept_label = t!("UserAgreement.accept_button");
            crate::ui::overlays::user_agreement::render(
                model.agreement_render_state.document.clone(),
                model.window_width,
                model.window_height,
                model.theme_k,
                model.theme_accent,
                agreement_title,
                agreement_accept_label,
                model.agreement_render_state.scroll_handle.clone(),
                model.agreement_render_state.accept_unlocked,
                crate::ui::overlays::user_agreement::UserAgreementModalOptions::required_acceptance(
                ),
            ).into_any_element()
        } else {
            Empty.into_any_element()
        };
        root = root.child(crate::ui::components::modal::retained_dialog_keyboard(
            agreement_layer,
            "required-agreement-keyboard",
            agreement_open,
            |_| {},
            window,
            cx,
        ));

        if !model.agreement_render_state.visible && model.diagnostics_visible {
            crate::ui::overlays::diagnostics::trigger_auto_sentry_submit(cx);
        }

        let diagnostics_overlay = (!model.agreement_render_state.visible && model.diagnostics_visible)
            .then(|| crate::ui::overlays::diagnostics::render_diagnostics_overlay(
                &model.theme_colors,
                model.window_width,
                model.window_height,
                cx.global::<I18n>(),
                cx.global::<crate::ui::state::diagnostics::DiagnosticsState>(),
                cx.global::<crate::ui::views::settings::state::SettingsPageState>().error_report_sentry_auto,
            )).flatten();
        let diagnostics_open = diagnostics_overlay.is_some();
        auth_blocked |= diagnostics_open;
        root = root.child(crate::ui::components::modal::retained_dialog_keyboard(
            diagnostics_overlay.unwrap_or_else(|| Empty.into_any_element()),
            "diagnostics-report-keyboard", diagnostics_open,
            crate::ui::overlays::diagnostics::close_operation_report, window, cx,
        ));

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

                let update_layer = crate::ui::overlays::update::render_modal(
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
                );
                root = root.child(crate::ui::components::modal::retained_dialog_keyboard(
                    update_layer,
                    "update-dialog-keyboard",
                    model.update_modal_visible,
                    crate::ui::overlays::update::dismiss_if_idle,
                    window,
                    cx,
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
                .global::<crate::ui::state::linux_runtime::LinuxRuntimeState>()
                .visible
            {
                auth_blocked = true;
                root = root.child(crate::ui::overlays::linux_runtime::render(
                    cx.global::<crate::ui::state::linux_runtime::LinuxRuntimeState>(),
                    &model.theme_colors,
                    cx.global::<I18n>(),
                ));
            }

            if model.launcher_snapshot.show_modal {
                auth_blocked = true;
                root = root.child(crate::ui::overlays::launcher::render_launcher_overlay(
                    &model.launcher_snapshot,
                    window,
                    cx,
                ));
            }

            #[cfg(target_os = "windows")]
            {
                auth_blocked |= model.launch_prereq_visible;
                root = root.child(crate::ui::overlays::launch_prereq::render(window, cx));
            }
        }

        if !model.agreement_render_state.visible
            && let Some(modal) = crate::plugins::runtime::active_modal(cx)
        {
            auth_blocked = true;
            root = root.child(self.render_plugin_modal(modal, model, window, cx));
        }

        if !model.agreement_render_state.visible {
            let active_page_id = match &model.route {
                RouteTarget::Builtin(route) => route.pathname(),
                RouteTarget::Plugin { page_id, .. } | RouteTarget::Tool { page_id, .. } => {
                    page_id.as_str()
                }
                RouteTarget::Tools => "/tools",
                RouteTarget::Diagnostics => "/tools/diagnostics",
            };
            for injection in crate::plugins::runtime::render_injections(
                cx,
                InjectionSlot::MainRootOverlay,
                Some(active_page_id),
            ) {
                root = root.child(
                    crate::ui::views::plugin::elements::render_validated_view_tree(
                        &injection.tree,
                        &injection.plugin_id,
                        None,
                        window,
                        cx,
                    ),
                );
            }
        }

        if !model.agreement_render_state.visible
            && !model.diagnostics_visible
            && let Some(game_diagnostics) = crate::ui::overlays::game_diagnostics::render(
                &model.theme_colors,
                model.window_width,
                model.window_height,
                cx.global::<crate::ui::state::game_diagnostics::GameDiagnosticsState>(),
            )
        {
            auth_blocked = true;
            root = root.child(game_diagnostics);
        }

        #[cfg(target_os = "linux")]
        if let Decorations::Client { tiling } = window.window_decorations() {
            if tiling.is_tiled() {
                window.set_client_inset(px(0.));
            } else {
                window.set_client_inset(px(6.));
                root = root
                    .rounded(px(crate::ui::theme::tokens::radius::MD))
                    .overflow_hidden();
            }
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
        let dismiss = window.use_keyed_state(
            SharedString::from(format!("plugin-dialog-close/{}/{}", modal.plugin_id, modal.page_id)),
            cx,
            |_, _| crate::ui::components::modal::DismissHandle::new(),
        ).read(cx).clone();
        let close_button = dismiss.clone();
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
                crate::ui::views::plugin::elements::fallback_panel(error.to_string())
                    .into_any_element()
            } else if let Some(tree) = tree {
                crate::ui::views::plugin::elements::render_validated_view_tree(
                    &tree,
                    &modal.plugin_id,
                    Some(&modal.page_id),
                    window,
                    cx,
                )
            } else {
                crate::ui::views::plugin::elements::loading_panel(t!("MainWindow.loading_dialog"))
                    .into_any_element()
            }
        };
        let title = modal.title.clone();
        let content = crate::ui::components::dialog::container(&model.theme_colors, width)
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
                        crate::ui::components::button::ghost_button(
                            &model.theme_colors,
                            "plugin-modal-close",
                            t!("common.close"),
                        )
                        .on_click(move |_, _, cx| close_button.dismiss(cx)),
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

        crate::ui::components::modal::dismissible_layer(
            content,
            Hsla {
                a: 0.28,
                ..gpui::black()
            },
            close,
            crate::ui::components::modal::DismissOptions::default().with_handle(dismiss),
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
        document: Arc<crate::ui::components::markdown::Document>,
        colors: crate::ui::theme::ThemeColors,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Entity<crate::ui::overlays::update::UpdateMarkdownView> {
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
            crate::ui::overlays::update::UpdateMarkdownView::new(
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
            let s: &crate::ui::views::download::state::DownloadPageState =
                cx.global::<crate::ui::views::download::state::DownloadPageState>();
            (s.loaded, s.loading, s.error.is_some())
        };
        if loading {
            if force_refresh {
                cx.update_global(
                    |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
            |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
                    |v| crate::ui::views::download::state::DownloadRemoteVersion {
                        version: SharedString::from(v.version),
                        date: v.date.map(SharedString::from),
                        package_version: v.package_version.map(SharedString::from),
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
                        |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
                        |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
            |s: &crate::ui::views::download::state::DownloadPageState, _cx| {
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
            |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
            let mut entries = client
                .fetch_categories()
                .await
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .map(
                    |c| crate::ui::views::download::state::CurseForgeCategoryEntry {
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
            let versions = client
                .fetch_game_versions()
                .await
                .map_err(anyhow::Error::msg)?;
            Ok::<_, anyhow::Error>(
                versions
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            )
        });

        let download_page_view = self.download_page_view.as_ref().map(Entity::downgrade);
        let curseforge_view_epoch = cx
            .global::<crate::ui::views::download::state::DownloadPageState>()
            .curseforge_view_epoch;
        cx.spawn(async move |_this, cx| {
            let categories = categories_task.await;
            let category_status = match categories {
                Ok(entries) => {
                    let applied = cx.update_global(
                        |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
                            if s.curseforge_view_epoch != curseforge_view_epoch
                                || s.curseforge_metadata_request_id != request_id
                            {
                                return false;
                            }
                            s.curseforge_categories = entries;
                            s.curseforge_categories_revision =
                                s.curseforge_categories_revision.wrapping_add(1);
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
            let (versions, error) = match versions_task.await {
                Ok(versions) => (Some(versions), category_status.err()),
                Err(error) => (None, Some(error)),
            };
            // Versions and categories are independent. A failure on either
            // route must not discard a valid snapshot returned by the other.
            match cx.update_global(
                |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
                    if s.curseforge_view_epoch != curseforge_view_epoch
                        || s.curseforge_metadata_request_id != request_id
                    {
                        return false;
                    }
                    if let Some(versions) = versions {
                        s.curseforge_versions = versions;
                    }
                    s.curseforge_loaded = error.is_none();
                    s.curseforge_loading = false;
                    s.curseforge_error = error.map(|error| SharedString::from(error.to_string()));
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

            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn ensure_curseforge_controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    fn ensure_downloads_index(&mut self, cx: &mut Context<Self>) {
        let (loaded, loading) = {
            let s: &crate::ui::views::download::state::DownloadPageState =
                cx.global::<crate::ui::views::download::state::DownloadPageState>();
            (s.downloads_index_loaded, s.downloads_index_loading)
        };
        if loaded || loading {
            return;
        }

        let request_id = cx.update_global(
            |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
                |s: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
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
            .unwrap_or(6)
            .clamp(6, 12);
        let initial_filter = prefs
            .as_ref()
            .map(|p| p.channel_filter.as_str())
            .unwrap_or("release");
        let initial_filter = match initial_filter {
            "release" => crate::ui::views::download::state::DownloadChannelFilter::Release,
            "beta" => crate::ui::views::download::state::DownloadChannelFilter::Beta,
            "preview" => crate::ui::views::download::state::DownloadChannelFilter::Preview,
            "all" | "loader_supported" => crate::ui::views::download::state::DownloadChannelFilter::All,
            _ => crate::ui::views::download::state::DownloadChannelFilter::Release,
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
            "vanilla" => crate::ui::views::download::state::DownloadLoaderFilter::Vanilla,
            "levilamina" => crate::ui::views::download::state::DownloadLoaderFilter::LeviLamina,
            _ => crate::ui::views::download::state::DownloadLoaderFilter::All,
        };

        // Create search input and channel select once and keep subscriptions alive in MainWindowView.
        let search_placeholder = t!("DownloadPage.search_game");
        let search_input = cx.update_global(
            |s: &mut crate::ui::views::download::state::DownloadPageState, cx| {
                s.page_size = initial_page_size;
                s.channel_filter = initial_filter;
                s.loader_filter = initial_loader_filter;
                s.search_query = SharedString::from("");
                s.set_page_index(0);

                if s.search_input.is_none() {
                    let input = cx.new(|cx| {
                        let mut st = InputState::new(window, cx);
                        st.set_placeholder(search_placeholder.clone(), cx);
                        st
                    });
                    s.search_input = Some(input);
                }

                if s.page_jump.is_none() {
                    s.page_jump = Some(cx.new(|cx| {
                        crate::ui::views::download::page_jump::PageJumpView::new(window, cx)
                    }));
                }
                s.search_input.clone()
            },
        );
        let (initial_invalidate_seq, initial_invalidate_pending) = cx.read_global(
            |s: &crate::ui::views::download::state::DownloadPageState, _cx| {
                (
                    s.curseforge_invalidate_seq,
                    s.curseforge_invalidate_task.is_some(),
                )
            },
        );
        self.download_curseforge_invalidate_seq_seen = initial_invalidate_seq;
        self.download_curseforge_invalidate_pending_seen = initial_invalidate_pending;

        let sub = cx.observe_global::<crate::ui::views::download::state::DownloadPageState>(
            |this, cx| {
                let route = crate::ui::navigation::current_route(cx);
                let (
                    tab,
                    invalidate_seq,
                    invalidate_pending,
                    curseforge_loaded,
                    curseforge_loading,
                ) = cx.read_global(
                    |s: &crate::ui::views::download::state::DownloadPageState, _cx| {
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
                    || tab != crate::ui::views::download::state::DownloadTab::ResourcePack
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
                crate::ui::views::download::curseforge::ensure_results_loaded(cx);
                this.notify_download_page(cx);
            },
        );
        self.download_controls_subscriptions.push(sub);

        let refresh_sub = cx
            .observe_global::<crate::ui::views::download::state::DownloadPageState>(|this, cx| {
                let route = crate::ui::navigation::current_route(cx);
                if route != AppRoute::Download {
                    return;
                }

                let (tab, force_refresh_next, loading) = cx.read_global(
                    |s: &crate::ui::views::download::state::DownloadPageState, _cx| {
                        (s.tab, s.force_refresh_next, s.loading)
                    },
                );

                if tab != crate::ui::views::download::state::DownloadTab::Game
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
            .observe_global::<crate::ui::views::download::state::DownloadPageState>(|this, cx| {
                let route = crate::ui::navigation::current_route(cx);
                let active = page_overlay::download_visible(
                    cx.global::<crate::ui::views::download::state::DownloadPageState>(),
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
                    cx.update_global(|s: &mut crate::ui::views::download::state::DownloadPageState, cx| {
                        if matches!(s.tab, crate::ui::views::download::state::DownloadTab::ResourcePack) {
                            s.curseforge_search_commit_task.take();
                            s.curseforge_search_commit_seq =
                                s.curseforge_search_commit_seq.wrapping_add(1);
                            let seq = s.curseforge_search_commit_seq;
                            let query = query.clone();
                            let task = cx.spawn(async move |_this, cx| {
                                Timer::after(Duration::from_millis(180)).await;
                                let _ = cx.update_global(
                                    |s: &mut crate::ui::views::download::state::DownloadPageState, cx| {
                                        if s.curseforge_search_commit_seq != seq
                                            || !matches!(
                                                s.tab,
                                                crate::ui::views::download::state::DownloadTab::ResourcePack
                                            )
                                        {
                                            return;
                                        }
                                        s.curseforge_search_commit_task = None;
                                        if s.search_query.as_ref() == query.as_ref() {
                                            return;
                                        }
                                        s.search_query = query;
                                        s.set_page_index(0);
                                        s.curseforge_page_index = 0;
                                        crate::ui::views::download::curseforge::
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
                        s.set_page_index(0);
                        if s.tab == crate::ui::views::download::state::DownloadTab::Mod {
                            s.reset_mod_pagination();
                        }
                        s.curseforge_page_index = 0;
                    });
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
            |s: &crate::ui::views::download::state::DownloadPageState, _cx| {
                (
                    s.search_query.to_string(),
                    s.channel_filter,
                    s.loader_filter,
                    s.page_size,
                )
            },
        );

        let filter_str = match channel_filter {
            crate::ui::views::download::state::DownloadChannelFilter::All => "all",
            crate::ui::views::download::state::DownloadChannelFilter::Release => "release",
            crate::ui::views::download::state::DownloadChannelFilter::Beta => "beta",
            crate::ui::views::download::state::DownloadChannelFilter::Preview => "preview",
        }
        .to_string();
        let loader_filter = match loader_filter {
            crate::ui::views::download::state::DownloadLoaderFilter::All => "all",
            crate::ui::views::download::state::DownloadLoaderFilter::Vanilla => "vanilla",
            crate::ui::views::download::state::DownloadLoaderFilter::LeviLamina => "levilamina",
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
        crate::ui::hooks::launcher::sync_state(frame_now, cx);
        self.ensure_chrome_view_loaded(window, cx);
        if self.startup_deferred_ready {
            self.ensure_startup_route_bootstrapped(cx);
            self.ensure_route_controls(model.builtin_route, window, cx);
        }
        if update_state_changed {
            cx.notify();
        }

        // Library and Explore animate their non-interactive headings instead of
        // translating the whole tab rail and its hit targets.
        let page_slide = !matches!(
            &model.route,
            RouteTarget::Builtin(AppRoute::Manage | AppRoute::Download)
        );
        self.route_entrance.update(
            self.route_transition_started_at,
            frame_now,
            model.route_transition_direction,
            // The interface host already presents the whole scene. An inner
            // route animation would restart after removing the outer clip.
            page_slide && !crate::ui::interface::changing(cx) && !crate::core::ui_prefs::reduced_motion(),
        );
        let startup_frame = self.startup_entrance.prepare(
            model.route == RouteTarget::Builtin(AppRoute::Home)
                && !model.agreement_render_state.visible,
            self.home_page_view.is_some(),
            !crate::core::ui_prefs::reduced_motion(),
            window,
            cx,
        );
        if startup_frame != self.startup_frame {
            self.startup_frame = startup_frame;
            if let Some(home) = &self.home_page_view {
                home.update(cx, |home, cx| home.set_startup_frame(startup_frame, cx));
            }
            if let Some(chrome) = &self.chrome_view {
                chrome.update(cx, |chrome, cx| chrome.set_startup_frame(startup_frame, cx));
            }
        } else if startup_frame == startup_entrance::Frame::Waiting {
            // Home is lazy; let it inherit the pending pose even if the title was built first.
            if let Some(home) = &self.home_page_view {
                home.update(cx, |home, cx| home.set_startup_frame(startup_frame, cx));
            }
        }
        let page = self.render_active_page(&model.route);
        let (root, mut auth_blocked) = self.compose_root(&model, page, window, cx);
        #[cfg(windows)]
        {
            auth_blocked |= crate::ui::overlays::storage_migration::visible(cx);
        }
        let root = self
            .compose_easter_egg(root, &model, window, cx)
            .on_drop(cx.listener(|_, paths: &ExternalPaths, window, cx| {
                if cx.global::<AgreementState>().is_visible() {
                    return;
                }
                #[cfg(windows)]
                if crate::ui::overlays::storage_migration::visible(cx) {
                    return;
                }
                crate::ui::window::import::open_dropped_import_any(paths.paths(), window, cx);
            }));
        auth_blocked |= self.easter_egg.is_active();

        let import_overlay = if model.agreement_render_state.visible {
            None
        } else {
            crate::ui::window::import::render_import_overlay(&model.theme_colors, window, cx)
        };
        let plugin_modal_open = !model.agreement_render_state.visible
            && crate::plugins::runtime::active_modal(cx).is_some();
        let download = cx.global::<crate::ui::views::download::state::DownloadPageState>();
        // The permission review owns Escape while it is on top of the project.
        let plugin_details_open = model.builtin_route == AppRoute::Download
            && download.plugin_details_open()
            && download.plugin_install_review_revision().is_none();
        let root = root.when(
            !model.agreement_render_state.visible
                && import_overlay.is_none() && !plugin_modal_open && plugin_details_open,
            |root| {
                root.capture_key_down(move |event, _, cx| {
                    if event.keystroke.key == "escape" {
                        crate::ui::views::download::plugins::close_details(cx);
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

        // Dropdown menus are a window-level overlay surface. Render them after every modal,
        // including the Import overlay, so a trigger inside a modal cannot paint its menu below
        // the modal backdrop/card or be clipped by the modal's scrolling content.
        let root = root.children((!model.agreement_render_state.visible).then(|| {
            div()
                .absolute()
                .inset_0()
                .child(self.dropdown_overlay_view.clone())
        }));

        if let Some(chrome) = &self.chrome_view
            && self.last_auth_blocked != Some(auth_blocked)
        {
            chrome.update(cx, |chrome, cx| {
                chrome.set_auth_blocked(auth_blocked, window, cx)
            });
            self.last_auth_blocked = Some(auth_blocked);
        }
        let color_picker_open = cx.global::<crate::ui::views::settings::state::SettingsPageState>()
            .theme_color_picker_popup_open;
        let root = root
            .when(color_picker_open, |root| {
                root.capture_key_down(|event, _, cx| {
                    if event.keystroke.key == "escape"
                        && crate::ui::components::color_picker::dismiss_active(cx)
                    {
                        cx.stop_propagation();
                    }
                })
            })
            .when(!auth_blocked, |root| root.on_key_down(chrome_view::navigate_focus));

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
            crate::ui::window::debug::state::record_main_window_render_finished(
                render_started.elapsed(),
            );
        }

        if model.theme_animating {
            crate::ui::animation::request_layout_frame(window);
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use super::route_transition_direction;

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

    #[test]
    fn route_entrance_respects_interruption_and_reduced_motion() {
        use super::{RouteEntrance, ROUTE_ENTRANCE_DURATION};
        use std::time::{Duration, Instant};
        let mut entrance = RouteEntrance::default();
        let now = Instant::now();
        entrance.update(Some(now), now, 1., true);
        let flight = entrance.flight;
        let generation = entrance.generation;
        let interrupt = now + Duration::from_millis(50);
        entrance.update(Some(interrupt), interrupt, -1., true);
        assert_eq!(entrance.flight, flight);
        assert_eq!(entrance.generation, generation);
        let after = now + ROUTE_ENTRANCE_DURATION;
        entrance.update(Some(after), after, -1., true);
        assert_eq!(entrance.flight, Some((after, gpui::px(-7.))));
        assert_ne!(entrance.generation, generation);
        entrance.update(Some(after), after, -1., false);
        assert!(entrance.flight.is_none());
        entrance.update(Some(after), after, -1., true);
        assert!(entrance.flight.is_none());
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
                &super::RouteEntrance {
                    flight: self.transition_active.then(|| (std::time::Instant::now(), gpui::px(7.))),
                    ..Default::default()
                },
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
