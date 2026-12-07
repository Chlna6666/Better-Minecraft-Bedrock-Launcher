use super::*;
use crate::ui::state::bedrock_auth::BedrockAuthState;
use crate::ui::state::navigation::{NAV_LABEL_BREAKPOINT, NavState, nav_labels_visible_for_width};
use crate::ui::theme::{ThemeColors, dark_colors, lerp_theme_colors, light_colors};

// Bubble-only fallback: inputs and editors keep their own Tab actions.
pub(super) fn navigate_focus(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let mut modifiers = event.keystroke.modifiers;
    modifiers.shift = false;
    if event.keystroke.key != "tab" || modifiers.modified() {
        return;
    }
    cx.stop_propagation();
    cx.update_global(|state: &mut BedrockAuthState, _| {
        if state.dialog_open {
            state.keyboard_navigation = true;
            state.dialog_motion.snap_to(1.0);
        }
    });
    if event.keystroke.modifiers.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
}

fn colors(window: &Window, cx: &App) -> (ThemeColors, bool) {
    let theme = cx.global::<ThemeState>();
    let now = window.animation_time();
    (
        lerp_theme_colors(
            light_colors(),
            dark_colors(),
            theme.factor(now),
            theme.accent,
        ),
        theme.is_animating(now),
    )
}

pub(super) struct AppChromeView {
    _subscriptions: Vec<Subscription>,
    brand: Entity<BrandChromeView>,
    nav: Entity<NavChromeView>,
    auth: Entity<AuthChromeView>,
    controls: Entity<WindowControlsView>,
    glass_effect_enabled: bool,
}

impl AppChromeView {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let brand = cx.new(BrandChromeView::new);
        let nav = cx.new(|cx| NavChromeView::new(window, cx));
        let auth = cx.new(|cx| AuthChromeView::new(window, cx));
        let controls = cx.new(WindowControlsView::new);
        let glass_effect_enabled = cx
            .global::<crate::ui::views::settings::state::SettingsPageState>()
            .glass_effect_enabled;
        let subscriptions = vec![
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<crate::ui::views::settings::state::SettingsPageState>(
                |this, cx| {
                    let enabled = cx
                        .global::<crate::ui::views::settings::state::SettingsPageState>()
                        .glass_effect_enabled;
                    if this.glass_effect_enabled != enabled {
                        this.glass_effect_enabled = enabled;
                        cx.notify();
                    }
                },
            ),
        ];
        Self {
            _subscriptions: subscriptions,
            brand,
            nav,
            auth,
            controls,
            glass_effect_enabled,
        }
    }

    pub(super) fn set_auth_blocked(
        &mut self,
        blocked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.auth
            .update(cx, |auth, cx| auth.set_blocked(blocked, window, cx));
    }
}

impl Render for AppChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, theme_animating) = colors(window, cx);
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "chrome-shell",
            theme_animating,
            "chrome view render"
        );
        if theme_animating {
            crate::ui::animation::request_layout_frame(window);
        }
        let compact_android = cfg!(target_os = "android") && content_width(window) < px(640.);
        chrome::render_shell(
            &colors,
            self.glass_effect_enabled,
            div()
                .w(if compact_android { px(0.) } else { px(300.) })
                .overflow_hidden()
                .h(crate::ui::components::page_shell::chrome_height())
                .flex_none()
                .when(!compact_android, |div| div.child(self.brand.clone()))
                .into_any_element(),
            div()
                .w(px(124.))
                .h(crate::ui::components::page_shell::chrome_height())
                .flex_none()
                .when(!cfg!(target_os = "android"), |div| div.child(self.controls.clone()))
                .into_any_element(),
            div().size_full().child(self.nav.clone()).into_any_element(),
            div()
                .absolute()
                .inset_0()
                .child(self.auth.clone())
                .into_any_element(),
        )
    }
}

struct BrandChromeView {
    _subscriptions: Vec<Subscription>,
    update_available: bool,
    update_modal_open: bool,
}

impl BrandChromeView {
    fn new(cx: &mut Context<Self>) -> Self {
        let update = cx.global::<UpdateState>();
        let (update_available, update_modal_open) = (update.available.is_some(), update.show_modal);
        Self {
            _subscriptions: vec![
                cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
                cx.observe_global::<I18n>(|_, cx| cx.notify()),
                cx.observe_global::<UpdateState>(|this, cx| {
                    let update = cx.global::<UpdateState>();
                    let available = update.available.is_some();
                    let modal_open = update.show_modal;
                    if this.update_available != available || this.update_modal_open != modal_open {
                        this.update_available = available;
                        this.update_modal_open = modal_open;
                        cx.notify();
                    }
                }),
            ],
            update_available,
            update_modal_open,
        }
    }
}

impl Render for BrandChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, animating) = colors(window, cx);
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "chrome-brand",
            animating,
            "chrome view render"
        );
        if animating {
            crate::ui::animation::request_layout_frame(window);
        }
        div()
            .size_full()
            .flex()
            .items_center()
            .child(chrome::render_brand(
                &colors,
                self.update_available,
                self.update_modal_open,
            ))
    }
}

struct NavChromeView {
    _subscriptions: Vec<Subscription>,
    items: Vec<chrome::NavItem>,
    tools_visible: bool,
    locale_revision: u64,
    signature: (usize, usize, usize, bool),
    last_pill_target: Option<usize>,
    pill_epoch: u64,
    was_minimized: bool,
}

impl NavChromeView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tools_visible = crate::ui::navigation::tools_visible(cx);
        let locale_revision = cx.global::<I18n>().revision();
        let items = chrome::navigation_items(cx);
        let signature = Self::nav_signature(cx);
        let subscriptions = vec![
            cx.observe_global::<NavState>(|this, cx| {
                let signature = Self::nav_signature(cx);
                if this.signature != signature {
                    this.signature = signature;
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<I18n>(|this, cx| {
                let revision = cx.global::<I18n>().revision();
                if this.locale_revision != revision {
                    this.locale_revision = revision;
                    this.items = chrome::navigation_items(cx);
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::plugins::runtime::PluginRegistry>(|this, cx| {
                let visible = crate::ui::navigation::tools_visible(cx);
                if this.tools_visible != visible {
                    this.tools_visible = visible;
                    this.items = chrome::navigation_items(cx);
                    cx.notify();
                }
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                this.sync_minimized_pill(window, cx);
                let width = content_width(window) / px(1.0);
                let now = window.animation_time();
                let resizing = window.is_live_resizing();
                let nav = cx.global::<NavState>();
                let visible = nav.labels_target_visible;
                let next = nav_labels_visible_for_width(width, visible);
                // A native resize already changes the viewport constraints. Let the
                // responsive label layout follow those constraints immediately,
                // rather than starting an independent spring relayout clock for
                // every breakpoint crossing. Also settle a transition that was
                // running before the drag began, even if its target is unchanged.
                let needs_update = next != visible || (resizing && nav.labels_animating(now));
                if needs_update {
                    cx.update_global(|state: &mut NavState, _| {
                        if resizing {
                            state.set_labels_target_immediate(next);
                        } else {
                            state.set_labels_target(next, now);
                        }
                    });
                    cx.notify();
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.sync_minimized_pill(window, cx);
            }),
        ];
        let show_labels = content_width(window) >= px(NAV_LABEL_BREAKPOINT);
        cx.update_global(|state: &mut NavState, _| {
            state.set_labels_target_immediate(show_labels);
        });
        Self {
            _subscriptions: subscriptions,
            items,
            tools_visible,
            locale_revision,
            signature,
            last_pill_target: Some(signature.0),
            pill_epoch: 0,
            was_minimized: false,
        }
    }

    // A resize/hover rebuild must not replay the previous route transition.
    // Active tracks keep their presented value through GPUI retargeting.
    fn pill_from_index(&mut self, nav: &NavState) -> usize {
        let target = nav.visual_active_index();
        let previous = self.last_pill_target.replace(target);
        if previous == Some(target) {
            target
        } else {
            nav.pill_from_index
        }
    }

    fn sync_minimized_pill(&mut self, window: &Window, cx: &mut Context<Self>) {
        let target = cx.global::<NavState>().visual_active_index();
        if self.update_minimized_pill(window.is_minimized(), target) {
            cx.notify();
        }
    }

    fn update_minimized_pill(&mut self, minimized: bool, target: usize) -> bool {
        if minimized {
            self.was_minimized = true;
            return false;
        }
        if !std::mem::take(&mut self.was_minimized) {
            return false;
        }
        self.pill_epoch = self.pill_epoch.wrapping_add(1);
        self.last_pill_target = Some(target);
        true
    }

    fn nav_signature(cx: &App) -> (usize, usize, usize, bool) {
        let nav = cx.global::<NavState>();
        (
            nav.visual_active_index(),
            nav.pill_from_index,
            nav.pill_to_index,
            nav.labels_target_visible,
        )
    }
}

impl Render for NavChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        self.sync_minimized_pill(window, cx);
        let (colors, theme_animating) = colors(window, cx);
        // Retained layout animation requests are coalesced with native VSync.
        // Do not pause them merely because WM_EXITSIZEMOVE has not fired: a
        // stationary held border must still finish the navigation transition.
        if theme_animating {
            crate::ui::animation::request_layout_frame(window);
        }
        let nav = cx.global::<NavState>();
        let labels_animating = nav.labels_animating(now);
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "chrome-nav",
            theme_animating,
            labels_animating,
            active_route = nav.visual_active_index(),
            "chrome view render"
        );
        let state = chrome::NavRenderState {
            window_width: content_width(window),
            visual_active_index: nav.visual_active_index(),
            pill_from_index: self.pill_from_index(nav),
            pill_epoch: self.pill_epoch,
            labels_layout_factor: nav.labels_layout_factor(now),
            labels_opacity_factor: nav.labels_opacity_factor(now),
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .when(cfg!(target_os = "android") && content_width(window) < px(640.), |div| {
                div.justify_start().pl(px(8.))
            })
            .when(!cfg!(target_os = "android") || content_width(window) >= px(640.), |div| {
                div.justify_center()
            })
            .child(chrome::render_nav(state, &self.items, &colors))
            // Chrome-nav's cached boundary has a fixed full-size box. Label
            // expansion only rearranges descendants inside that box and never
            // changes the parent shell's flow geometry.
            .with_layout_animation_target(labels_animating)
    }
}

struct AuthChromeView {
    _subscriptions: Vec<Subscription>,
    trigger_focus: FocusHandle,
    panel_focus: FocusHandle,
    trigger_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    reduced_motion: bool,
    was_open: bool,
    blocked: bool,
    glass_effect_enabled: bool,
}

impl AuthChromeView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let trigger_focus = cx.focus_handle().tab_stop(true);
        let panel_focus = cx.focus_handle();
        let was_open = cx.global::<BedrockAuthState>().dialog_open;
        if was_open {
            window.focus(&panel_focus, cx);
        }
        let glass_effect_enabled = cx
            .global::<crate::ui::views::settings::state::SettingsPageState>()
            .glass_effect_enabled;
        let subscriptions = vec![
            cx.observe_global_in::<BedrockAuthState>(window, |this, window, cx| {
                let open = cx.global::<BedrockAuthState>().dialog_open;
                if open != this.was_open {
                    this.was_open = open;
                    if open && !this.blocked {
                        window.focus(&this.panel_focus, cx);
                    } else if !this.blocked && this.panel_focus.contains_focused(window, cx) {
                        window.focus(&this.trigger_focus, cx);
                    }
                }
                cx.notify();
            }),
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<I18n>(|_, cx| cx.notify()),
            cx.observe_global::<crate::ui::views::settings::state::SettingsPageState>(
                |this, cx| {
                    let enabled = cx
                        .global::<crate::ui::views::settings::state::SettingsPageState>()
                        .glass_effect_enabled;
                    if this.glass_effect_enabled != enabled {
                        this.glass_effect_enabled = enabled;
                        cx.notify();
                    }
                },
            ),
            cx.observe_window_bounds(window, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |this, _, cx| {
                this.reduced_motion = crate::core::ui_prefs::reduced_motion();
                cx.notify();
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            trigger_focus,
            panel_focus,
            trigger_bounds: Rc::new(std::cell::Cell::new(None)),
            reduced_motion: crate::core::ui_prefs::reduced_motion(),
            was_open,
            blocked: false,
            glass_effect_enabled,
        }
    }

    fn set_blocked(&mut self, blocked: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked == blocked {
            return;
        }
        self.blocked = blocked;

        if blocked && cx.global::<BedrockAuthState>().dialog_open {
            // A modal should close the auth popover, not blur the entire GPUI window. Keeping
            // window focus intact avoids stale hover/focus/material state on the account chip.
            cx.update_global(|state: &mut BedrockAuthState, _| state.close_dialog());
            self.was_open = false;
        }

        cx.notify();
    }
}

impl Render for AuthChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, theme_animating) = colors(window, cx);
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "chrome-auth",
            theme_animating,
            "chrome view render"
        );
        let state = chrome::auth::RenderState::new(
            cx.global::<BedrockAuthState>(),
            window.animation_time(),
            self.reduced_motion,
            (self.trigger_focus.clone(), self.panel_focus.clone()),
            self.trigger_bounds.clone(),
        )
        .blocked(self.blocked);
        if theme_animating {
            crate::ui::animation::request_layout_frame(window);
        }
        let trigger_height = if cfg!(target_os = "android") { px(44.) } else { px(38.) };
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .absolute()
                    .top((crate::ui::components::page_shell::chrome_height() - trigger_height) / 2.)
                    .right(if cfg!(target_os = "android") { px(10.) } else { px(147.) })
                    .w(if cfg!(target_os = "android") { px(52.) } else { px(180.) })
                    .h(trigger_height)
                    .flex()
                    .justify_end()
                    .child(chrome::auth::trigger(&state, &colors)),
            )
            .when(state.visible(), |root| {
                root.child(chrome::auth::panel(
                    &state,
                    &colors,
                    window.bounds().size,
                    self.glass_effect_enabled,
                ))
            })
    }
}

struct WindowControlsView {
    _subscriptions: Vec<Subscription>,
}

impl WindowControlsView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            _subscriptions: vec![cx.observe_global::<ThemeState>(|_, cx| cx.notify())],
        }
    }
}

impl Render for WindowControlsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, animating) = colors(window, cx);
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "chrome-controls",
            animating,
            "chrome view render"
        );
        if animating {
            crate::ui::animation::request_layout_frame(window);
        }
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_end()
            .child(chrome::render_controls(
                cx.global::<ThemeState>().target_dark,
                &colors,
            ))
    }
}

#[cfg(test)]
mod nav_pill_tests {
    use super::{I18n, NavChromeView, NavState, ThemeState};
    use crate::plugins::runtime::PluginRegistry;
    use crate::ui::navigation::{RouteTarget, resolve_tool_route};
    use gpui::BorrowAppContext;

    #[test]
    fn layout_rebuilds_do_not_replay_the_previous_route() {
        let mut view = NavChromeView {
            _subscriptions: Vec::new(),
            items: Vec::new(),
            tools_visible: false,
            locale_revision: 0,
            signature: (0, 0, 0, true),
            last_pill_target: Some(0),
            pill_epoch: 0,
            was_minimized: false,
        };
        let mut nav = NavState::default();
        assert_eq!(view.pill_from_index(&nav), 0);
        nav.start_pill_animation(1);
        nav.confirm_route(1);
        assert_eq!(view.pill_from_index(&nav), 0);
        for _ in 0..8 {
            assert_eq!(view.pill_from_index(&nav), 1);
        }
        nav.start_pill_animation(0);
        nav.confirm_route(0);
        assert_eq!(view.pill_from_index(&nav), 1);
        for _ in 0..8 {
            assert_eq!(view.pill_from_index(&nav), 0);
        }
    }

    #[test]
    fn restoring_minimized_window_resets_pill_to_current_route_once() {
        let mut view = NavChromeView {
            _subscriptions: Vec::new(),
            items: Vec::new(),
            tools_visible: false,
            locale_revision: 0,
            signature: (0, 0, 0, true),
            last_pill_target: Some(0),
            pill_epoch: 0,
            was_minimized: false,
        };
        assert!(!view.update_minimized_pill(true, 0));
        assert!(view.update_minimized_pill(false, 5));
        assert_eq!(view.pill_epoch, 1);
        assert_eq!(view.last_pill_target, Some(5));
        assert!(!view.update_minimized_pill(false, 5));
        assert_eq!(view.pill_epoch, 1);
    }

    #[test]
    #[ignore = "requires BMCBL_TOOL_FIXTURE_PACKAGE, BMCBL_TOOL_FIXTURE_ID and a second tool fixture"]
    fn tool_registration_updates_navigation_without_rescanning() {
        let package = std::env::var_os("BMCBL_TOOL_FIXTURE_PACKAGE").unwrap();
        let plugin_id = std::env::var("BMCBL_TOOL_FIXTURE_ID").unwrap();
        let other_package = std::env::var_os("BMCBL_SECOND_TOOL_FIXTURE_PACKAGE").unwrap();
        let other_id = std::env::var("BMCBL_SECOND_TOOL_FIXTURE_ID").unwrap();
        let directory = tempfile::tempdir().unwrap();
        let plugins = directory.path().join("plugins");
        std::fs::create_dir(&plugins).unwrap();
        std::fs::copy(package, plugins.join("tool.bmcblx")).unwrap();
        std::fs::copy(other_package, plugins.join("other.bmcblx")).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|app| {
            app.set_global(I18n::new());
            app.set_global(NavState::default());
            app.set_global(ThemeState::default());
            let mut registry = PluginRegistry::new(
                plugins,
                directory.path().join("cache"),
                directory.path().join("package-cache"),
            );
            registry.reload_all().unwrap();
            app.set_global(registry);
        });
        let window = cx.add_window(NavChromeView::new);
        let count = || cx.update(|app| window.update(app, |view, _, _| view.items.len()).unwrap());
        let initial = count();

        cx.update(|app| {
            app.update_global(|registry: &mut PluginRegistry, _| {
                registry.render_page(&plugin_id, "main").unwrap();
            });
        });
        assert_eq!(count(), initial + 1);

        cx.update(|app| {
            app.update_global(|registry: &mut PluginRegistry, _| {
                registry.render_page(&other_id, "main").unwrap();
                assert_eq!(registry.tool_pages().len(), 2);
            });
        });
        assert_eq!(count(), initial + 1);
        let tool = |id: &str| RouteTarget::Tool {
            plugin_id: id.to_owned(),
            page_id: "main".to_owned(),
        };
        cx.read(|app| {
            assert_eq!(resolve_tool_route(tool(&plugin_id), app), tool(&plugin_id));
            assert_eq!(resolve_tool_route(tool(&other_id), app), tool(&other_id));
        });

        cx.update(|app| {
            app.update_global(|registry: &mut PluginRegistry, _| {
                registry.set_plugin_enabled(&plugin_id, false).unwrap();
            });
        });
        assert_eq!(count(), initial + 1);
        cx.read(|app| assert_eq!(resolve_tool_route(tool(&plugin_id), app), tool(&other_id)));

        cx.update(|app| {
            app.update_global(|registry: &mut PluginRegistry, _| {
                registry.set_plugin_enabled(&other_id, false).unwrap();
            });
        });
        assert_eq!(count(), initial);
    }
}

fn content_width(window: &Window) -> Pixels {
    let size = window.bounds().size;
    #[cfg(target_os = "android")]
    let size = crate::android::content_size(size);
    size.width
}
