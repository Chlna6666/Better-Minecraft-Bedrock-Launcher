pub(super) mod auth;

use crate::ui::components::chrome_material::{self, ChromeMaterial};
use crate::ui::components::{
    button::{command, icon_action_with_hover},
    icon::themed_icon,
    tooltip::Tooltip,
};
use crate::ui::hooks::local_versions::{VersionRefresh, ensure_loaded};
use crate::ui::navigation::{self, AppRoute, RouteTarget};
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::state::ManagePageState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::time::Instant;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    #[default]
    Closed,
    Launcher,
    Search,
    InstanceActions,
    AddInstance,
    InstanceIcon,
    InstanceCover,
    Notifications,
}

#[derive(Default)]
pub(crate) struct AppChromeState {
    pub(super) index: usize,
    pub(super) panel: Panel,
    pub(super) icon_target: Option<SharedString>,
    pub(crate) startup_replay_sequence: u64,
    pub(crate) heading_motion: Option<(u64, Instant, Instant)>,
    gesture: TitlebarGesture,
}

impl Global for AppChromeState {}

impl AppChromeState {
    pub(crate) fn navigate(&mut self, index: usize) {
        if self.index != index {
            let now = Instant::now();
            let sequence = self.heading_motion.map_or(1, |(id, _, _)| id.wrapping_add(1));
            let anchor = self.heading_motion
                .map(|(_, anchor, _)| anchor)
                .filter(|anchor| now.saturating_duration_since(*anchor) < crate::ui::components::page_shell::ROUTE_HEADING_DURATION)
                .unwrap_or(now);
            self.heading_motion = Some((sequence, anchor, now));
        }
        self.index = index;
        self.panel = Panel::Closed;
        self.icon_target = None;
    }
}

pub(super) fn show(panel: Panel, cx: &mut App) {
    cx.update_global(|state: &mut AppChromeState, _| {
        state.panel = panel;
        state.icon_target = None;
    });
}

pub(crate) fn replay_startup_preview(cx: &mut App) {
    let reduce_motion = crate::core::ui_prefs::reduced_motion();
    if crate::ui::navigation::current_route(cx) == AppRoute::Home {
        show(Panel::Closed, cx);
    } else {
        navigation::set_route(cx, AppRoute::Home);
    }
    if !reduce_motion {
        cx.update_global(|state: &mut AppChromeState, _| {
            state.startup_replay_sequence = state.startup_replay_sequence.wrapping_add(1);
        });
    }
}

pub(crate) fn show_launcher(cx: &mut App) {
    ensure_loaded(VersionRefresh::IfNeeded, cx);
    show(Panel::Launcher, cx);
}

pub(crate) fn show_instance_actions(cx: &mut App) {
    show(Panel::InstanceActions, cx);
}

pub(crate) fn show_instance_icon(cx: &mut App) {
    show(Panel::InstanceIcon, cx);
}

pub(crate) fn show_instance_icon_for(path: SharedString, cx: &mut App) {
    cx.update_global(|state: &mut AppChromeState, _| {
        state.icon_target = Some(path);
        state.panel = Panel::InstanceIcon;
    });
}

pub(crate) fn show_instance_cover_for(path: SharedString, cx: &mut App) {
    cx.update_global(|state: &mut AppChromeState, _| {
        state.icon_target = Some(path);
        state.panel = Panel::InstanceCover;
    });
}

pub(crate) fn show_add_instance(cx: &mut App) {
    show(Panel::AddInstance, cx);
}

pub(crate) fn finish_instance_switch(cx: &mut App) {
    if cx.global::<AppChromeState>().panel == Panel::Launcher {
        show(Panel::Closed, cx);
    }
}

pub(crate) fn launch_current_instance(cx: &mut App) {
    let state = cx.global::<ManagePageState>();
    if let Some(entry) = state.selected().cloned() {
        entry.launch(None, cx);
    } else if state.loaded && !state.loading && state.error.is_none() {
        navigation::set_route(cx, AppRoute::Download);
    } else {
        // Show the existing loading/error state rather than silently dropping a click.
        show_launcher(cx);
    }
}

pub(super) fn destinations() -> [(RouteTarget, &'static str, SharedString); 5] {
    use AppRoute::*;
    use RouteTarget::Builtin;
    [
        (Builtin(Home), lucide_gpui::icon!(house), t!("TopNav.play")),
        (
            Builtin(Manage),
            lucide_gpui::icon!(box),
            t!("TopNav.library"),
        ),
        (
            Builtin(Download),
            lucide_gpui::icon!(download),
            t!("TopNav.explore"),
        ),
        (
            RouteTarget::Tools,
            lucide_gpui::icon!(hammer),
            t!("TopNav.toolbox"),
        ),
        (
            Builtin(Settings),
            lucide_gpui::icon!(sliders_horizontal),
            t!("Sidebar.settings"),
        ),
    ]
}

fn primary_navigation(c: &ThemeColors, index: usize, compact: bool, separate_row: bool) -> Div {
    h_stack()
        .gap(px(3.))
        .p(px(if separate_row { 3. } else { 5. }))
        .when(separate_row, |nav| nav.w_full())
        .items_center()
        .children(destinations().into_iter().take(4).enumerate().map(|(i, (target, _, label))| {
            let width = match (i, compact) {
                (0 | 2, true) => 54.,
                (_, true) => 64.,
                (0 | 2, false) => 66.,
                (_, false) => 79.,
            };
            let selected = i == index;
            div()
                .id(("primary-navigation", i))
                .flex()
                .items_center()
                .justify_center()
                .when(separate_row, |slot| slot.flex_1().min_w(px(0.)))
                .when(!separate_row, |slot| slot.w(px(width)))
                .h(px(if separate_row { 30. } else { 36. }))
                .rounded_full()
                .text_size(px(13.))
                .line_height(px(19.5))
                .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if selected { c.text_primary } else { c.text_secondary })
                .when(selected, |item| item.bg(c.surface))
                .hover(|style| style.bg(c.surface_hover))
                .active(|style| style.opacity(0.82))
                .focus_visible(|style| style.underline().text_color(c.accent_text))
                .cursor_pointer()
                .tab_index(0)
                .window_control_area(WindowControlArea::Client)
                .on_click(move |_, _, cx| {
                    if target == RouteTarget::Builtin(AppRoute::Manage) {
                        cx.update_global(|state: &mut ManagePageState, _| {
                            state.enter_from_home = false;
                            state.select_tab(crate::ui::views::manage::state::ManageTab::Overview);
                        });
                    }
                    navigation::navigate_target(cx, target.clone());
                })
                .child(label)
        }))
}

pub(super) fn titlebar(
    c: &ThemeColors,
    auth: AnyElement,
    glass: ChromeMaterial,
    over_photo: bool,
    index: usize,
    viewport_width: Pixels,
    scale_factor: f32,
    cx: &App,
) -> Div {
    let gutter = px((viewport_width / px(1.) * 0.031).clamp(24., 64.));
    let update = cx.global::<UpdateState>();
    let available = update.available.is_some() && !update.show_modal;
    let compact = viewport_width <= px(840.);
    let separate_row = crate::ui::components::page_shell::compact_chrome_extra(viewport_width) > px(0.);
    let nav_left = if compact { gutter + px(if available { 153. } else { 105. }) } else { px(0.) };
    let nav_right = if compact { gutter + px(253.) } else { px(0.) };
    let identity = h_stack()
        .id("app-brand")
        .window_control_area(WindowControlArea::Client)
        .tab_index(0)
        .cursor_pointer()
        .on_click(|_, _, cx| navigation::set_route(cx, AppRoute::Home))
        .h(px(36.))
        .flex_none()
        .items_center()
        .gap(px(11.))
        .child(
            div().size(px(31.)).flex_none().child(
                crate::ui::interface::logo(cx, false, scale_factor)
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
        )
        .child(
            div()
                .text_size(px(17.))
                .font_weight(FontWeight::BOLD)
                .text_color(c.text_primary)
                .whitespace_nowrap()
                .child("BMCBL"),
        );
    // The optional update action stays a separate hit target. The identity itself
    // remains part of the draggable title bar, not a button.
    let brand = h_stack()
        .items_center()
        .gap(px(7.))
        .child(identity)
        .when(available, |row| {
            row.child(
                command(c, "topbar-update-badge", true)
                    .h(px(26.))
                    .rounded_full()
                    .window_control_area(WindowControlArea::Client)
                    .child(themed_icon(
                        lucide_gpui::icon!(circle_arrow_up),
                        16.,
                        c.btn_primary_text,
                    ))
                    .on_click(|_, _, cx| {
                        cx.update_global(|s: &mut UpdateState, _| {
                            s.request_open_modal(Instant::now())
                        })
                    }),
            )
        });
    let action = |id, path| {
        chrome_material::apply(
            icon_action_with_hover(c, id, path, None)
                .rounded_full()
                .border_color(transparent_black())
                .occlude()
                .window_control_area(WindowControlArea::Client),
            c,
            glass,
            false,
        )
    };
    let control = |id, path, closing: bool| {
        let hover = match glass.mode {
            _ if closing => c.danger.alpha(0.13),
            crate::config::settings::GlassMaterial::Blur => c.surface_hover.alpha(0.28),
            crate::config::settings::GlassMaterial::Off => c.surface_hover,
        };
        let mut ink = *c;
        if closing {
            ink.text_primary = c.danger;
        }
        let button = icon_action_with_hover(&ink, id, path, Some(hover))
            .w(px(36.))
            .rounded(px(8.))
            .border_color(transparent_black())
            .occlude()
            .window_control_area(WindowControlArea::Client);
        chrome_material::apply(button, c, glass, false)
    };
    let buttons = h_stack()
        .items_center()
        .gap(px(5.))
        .child(
            Tooltip::new(format!("{}  Ctrl+K", t!("Dock.jump"))).attach(
                action("open-jump", lucide_gpui::icon!(search))
                    .on_click(|_, _, cx| show(Panel::Search, cx)),
            ),
        )
        .child(
            Tooltip::new(t!("Tasks.nav_title")).attach(
                action("open-tasks", lucide_gpui::icon!(arrow_down_to_line))
                    .on_click(|_, _, cx| navigation::set_route(cx, AppRoute::Tasks)),
            ),
        )
        .child(
            Tooltip::new(t!("Sidebar.settings")).attach(
                action("open-settings", lucide_gpui::icon!(settings))
                    .on_click(|_, _, cx| {
                        cx.update_global(|state: &mut crate::ui::views::settings::state::SettingsPageState, _| {
                            state.tab = crate::ui::views::settings::state::SettingsTab::Overview;
                        });
                        navigation::set_route(cx, AppRoute::Settings);
                    }),
            ),
        )
        .child(auth)
        .child(
            h_stack()
                .items_center()
                .gap(px(4.))
                .child(
                    control("window-minimize", lucide_gpui::icon!(minus), false).on_click(
                        |_, window, _| {
                            window.refresh();
                            window.minimize_window();
                        },
                    ),
                )
                .child(
                    control("window-close", lucide_gpui::icon!(x), true).on_click(
                        |_, window, _cx| {
                            #[cfg(windows)]
                            if crate::ui::overlays::storage_migration::working(_cx) {
                                return;
                            }
                            window.remove_window();
                        },
                    ),
                ),
        );
    h_stack()
        .absolute()
        .left_0()
        .right_0()
        .top_0()
        .px(gutter)
        .h(crate::ui::components::page_shell::PAGE_INSET_TOP)
        .when(!over_photo, |bar| bar.bg(c.bg))
        .items_center()
        .justify_between()
        .when(cfg!(target_os = "windows"), |bar| {
            bar.window_control_area(WindowControlArea::Drag)
        })
        .when(!cfg!(target_os = "windows"), |bar| {
            bar.on_mouse_down(MouseButton::Left, |e, w, cx| {
                cx.update_global(|s: &mut AppChromeState, _| {
                    s.gesture.handle_mouse_down(e, w, Instant::now())
                })
            })
            .on_mouse_move(|e, w, cx| {
                if e.dragging() {
                    cx.update_global(|s: &mut AppChromeState, _| s.gesture.handle_mouse_move(e, w));
                }
            })
            .on_mouse_up(MouseButton::Left, |_, _, cx| {
                cx.update_global(|s: &mut AppChromeState, _| s.gesture.handle_mouse_up())
            })
        })
        .child(brand)
        .child(
            h_stack()
                .absolute()
                .when(separate_row, |row| row
                    .left(gutter).right(gutter).top(crate::ui::components::page_shell::PAGE_INSET_TOP)
                    .h(crate::ui::components::page_shell::compact_chrome_extra(viewport_width))
                    .when(!over_photo, |row| row.bg(c.bg)))
                .when(!separate_row, |row| row.left(nav_left).right(nav_right).top_0().bottom_0())
                .items_center()
                .justify_center()
                .child(primary_navigation(c, index, compact, separate_row)),
        )
        .child(buttons)
}
