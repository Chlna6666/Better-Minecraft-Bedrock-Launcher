use crate::ui::main_window::startup_entrance::{Frame, Zone};
use super::version_rail::VersionRail;
use crate::plugins::events::InjectionSlot;
use crate::ui::components::{
    icon::themed_icon, instance, page_shell::page_panel, tooltip::Tooltip,
};
use crate::ui::hooks::local_versions::{VersionRefresh, ensure_loaded};
use crate::ui::state::{i18n::I18n, theme::ThemeState};
use crate::ui::views::manage::state::ManagePageState;
use gpui::*;
use std::time::Instant;

pub(crate) struct HomePageView {
    pub(super) active: bool,
    selection: Option<SharedString>,
    selection_changed: Option<Instant>,
    startup: Frame,
    gesture_origin: Option<Pixels>,
    gesture_offset: Pixels,
    suppress_icon_click: bool,
    version_rail: VersionRail,
    _subscriptions: Vec<Subscription>,
}

impl HomePageView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let refresh = |this: &mut Self, cx: &mut Context<Self>| {
            if this.active {
                cx.notify()
            }
        };
        Self {
            active: false,
            selection: None,
            selection_changed: None,
            startup: Frame::default(),
            gesture_origin: None,
            gesture_offset: px(0.),
            suppress_icon_click: false,
            version_rail: VersionRail::default(),
            _subscriptions: vec![
                cx.observe_global::<ThemeState>(refresh),
                cx.observe_global::<I18n>(refresh),
                cx.observe_global::<ManagePageState>(refresh),
            ],
        }
    }

    pub(crate) fn set_startup_frame(&mut self, frame: Frame, cx: &mut Context<Self>) {
        if self.startup != frame {
            self.startup = frame;
            cx.notify();
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            ensure_loaded(VersionRefresh::IfNeeded, cx);
        } else {
            self.selection = None;
            self.selection_changed = None;
            self.gesture_origin = None;
            self.gesture_offset = px(0.);
            self.suppress_icon_click = false;
        }
        cx.notify();
    }
}

pub(crate) fn step(cx: &mut App, delta: isize) {
    let state = cx.global::<ManagePageState>();
    if state.versions.len() < 2 {
        return;
    }
    let index = state
        .selected()
        .and_then(|current| {
            state
                .versions
                .iter()
                .position(|entry| entry.path == current.path)
        })
        .unwrap_or_default();
    let next = (index as isize + delta).rem_euclid(state.versions.len() as isize) as usize;
    let entry = &state.versions[next];
    let (folder, path) = (entry.folder.clone(), entry.path.clone());
    cx.update_global(|state: &mut ManagePageState, _| state.select(&folder, &path));
}

fn label_overflows(
    window: &Window,
    text: &SharedString,
    font_size: Pixels,
    style: &TextStyle,
    available_width: Pixels,
) -> bool {
    window
        .text_system()
        .shape_text(text.clone(), font_size, &[style.to_run(text.len())], None, None)
        .is_ok_and(|lines| lines.iter().any(|line| line.size(px(0.)).width > available_width))
}

impl Render for HomePageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.active {
            return div();
        }
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let c = theme.colors(now);
        if theme.is_animating(now) {
            crate::ui::animation::request_layout_frame(window);
        }
        let reduced = crate::core::ui_prefs::reduced_motion();
        let state = cx.global::<ManagePageState>();
        let selected = state.selected();
        let selection = selected.map(|entry| entry.path.clone());
        if selection != self.selection {
            if self.selection.is_some() && selection.is_some() && !reduced {
                self.selection_changed = Some(now);
            }
            self.selection = selection;
        }
        let opacity = if let Some(changed) = self.selection_changed.filter(|_| !reduced) {
            let t = now.saturating_duration_since(changed).as_secs_f32() / 0.16;
            if t < 1. {
                crate::ui::animation::request_layout_frame(window);
                1. - 0.48 * (1. - t).powi(3)
            } else {
                self.selection_changed = None;
                1.
            }
        } else {
            1.
        };
        let size = window.viewport_size();
        let art_size = (size.height / px(1.) * 0.114).clamp(76., 115.);
        let color = c.text_primary;
        let wallpaper = cx.global::<crate::ui::views::settings::state::SettingsPageState>();
        let has_photo = matches!(wallpaper.background_option.as_ref(), "local" | "network")
            && wallpaper.background_opacity_preview > 0.22
            && selected.and_then(|instance| instance.game_info.home_cover()).is_none();
        let muted = if has_photo { c.text_primary } else { c.text_secondary };
        let flat_button = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.))
                .tab_index(0)
                .cursor_pointer()
                .hover(|s| s.bg(c.surface_hover))
                .focus_visible(|s| s.underline().text_color(c.accent_text))
        };
        let step_button = |id, arrow, detail, delta| {
            Tooltip::new(detail).attach(
                flat_button(id)
                    .size(px(36.))
                    .rounded_full()
                    .child(themed_icon(arrow, 21., muted))
                    .on_click(move |_, _, cx| step(cx, delta)),
            )
        };
        let stage = h_stack()
            .relative()
            .w(px(490.).min(size.width * 0.92))
            .h(px(art_size * 1.8))
            .items_center()
            .justify_center()
            .child(
                div()
                    .relative()
                    .left(if reduced { px(0.) } else { self.gesture_offset })
                    .opacity(opacity)
                    .child(selected.map_or_else(
                        || {
                            crate::ui::interface::logo(cx, true, window.scale_factor())
                                .size(px(124.))
                                .object_fit(ObjectFit::Contain)
                                .into_any_element()
                        },
                        |entry| {
                            let edit = Tooltip::new(t!("TopNav.edit_icon")).attach(
                                div()
                                    .id("home-edit-instance-icon")
                                    .absolute()
                                    .right(px(art_size * 1.48 * 0.03))
                                    .bottom(px(art_size * 1.48 * 0.05))
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(c.paper)
                                    .border_1()
                                    .border_color(c.border)
                                    .opacity(0.)
                                    .group_hover("home-instance-art", |style| style.opacity(1.))
                                    .hover(|style| style.opacity(1.).bg(c.surface_hover))
                                    .focus_visible(|style| style.opacity(1.).border_color(c.accent))
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .child(themed_icon(lucide_gpui::icon!(pencil), 14., color))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(|_, _, cx| {
                                        cx.stop_propagation();
                                        crate::ui::main_window::show_instance_icon(cx);
                                    }),
                            );
                            div()
                                .id("home-instance-art")
                                .group("home-instance-art")
                                .relative()
                                .size(px(art_size * 1.48))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(instance::art(
                                    entry,
                                    px(art_size * 1.2),
                                    px(art_size * 1.2 * 0.21),
                                ))
                                .child(edit)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, _| {
                                        this.gesture_origin = Some(event.position.x);
                                        this.gesture_offset = px(0.);
                                        this.suppress_icon_click = false;
                                    }),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.suppress_icon_click {
                                        crate::ui::main_window::show_instance_icon(cx);
                                    }
                                }))
                                .into_any_element()
                        },
                    )),
            )
            .when(state.versions.len() > 1, |stage| {
                stage
                    .child(div().absolute().left_0().child(step_button(
                        "home-prev",
                        lucide_gpui::icon!(chevron_left),
                        t!("TopNav.previous"),
                        -1,
                    )))
                    .child(div().absolute().right_0().child(step_button(
                        "home-next",
                        lucide_gpui::icon!(chevron_right),
                        t!("TopNav.next"),
                        1,
                    )))
            });
        let title = selected
            .map(|entry| entry.display_name())
            .unwrap_or_else(|| "Minecraft".into());
        let detail = state
            .error
            .clone()
            .or_else(|| selected.map(|entry| entry.subtitle()))
            .unwrap_or_else(|| {
                if state.loading {
                    t!("common.loading")
                } else {
                    t!("common.no_installed")
                }
            });
        let launch = h_stack()
            .items_center()
            .rounded(px(14.))
            .px(px(3.))
            .bg(color)
            .shadow(vec![BoxShadow {
                color: rgba(0x11111122).into(),
                blur_radius: px(7.),
                spread_radius: px(0.),
                offset: point(px(0.), px(3.)),
            }])
            .text_color(c.paper)
            .child(
                div()
                    .id("home-launch")
                    .h(px(43.))
                    .min_w(px(132.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .rounded(px(11.))
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(0x88888824)))
                    .focus_visible(|s| s.underline())
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .when_else(
                        selected.is_some(),
                        |button| {
                            button.child(crate::ui::components::icon::filled_play(15., c.paper))
                        },
                        |button| {
                            button.child(themed_icon(lucide_gpui::icon!(download), 15., c.paper))
                        },
                    )
                    .child(if selected.is_some() {
                        t!("TopNav.launch_game")
                    } else {
                        t!("common.go_download")
                    })
                    .on_click(|_, _, cx| crate::ui::main_window::launch_current_instance(cx)),
            )
            .when(selected.is_some(), |group| {
                group
                    .child(div().h(px(16.)).w(px(1.)).bg(c.paper.alpha(0.30)))
                    .child(
                        Tooltip::new(t!("TopNav.library")).attach(
                            div()
                                .id("home-instance-actions")
                                .tab_index(0)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(41.))
                                .rounded(px(11.))
                                .hover(|s| s.bg(rgba(0x88888824)))
                                .focus_visible(|s| s.underline())
                                .child(themed_icon(lucide_gpui::icon!(ellipsis), 18., c.paper))
                                .on_click(|_, _, cx| {
                                    crate::ui::main_window::show_instance_actions(cx)
                                }),
                        ),
                    )
            });
        let info_width = px(540.).min(size.width * 0.92);
        let label_inset = px(12.);
        let title_gap = px(9.);
        let chevron_size = 16.;
        let chevron_width = if selected.is_some() {
            px(chevron_size) + title_gap
        } else {
            px(0.)
        };
        let detail_width = (info_width - label_inset * 2.).max(px(0.));
        let title_width = (detail_width - chevron_width).max(px(0.));
        let detail_style = window.text_style();
        let mut title_style = detail_style.clone();
        title_style.font_weight = FontWeight::SEMIBOLD;
        // Truncate against the card's actual space, not the shrink-to-fit measurement
        // of the same label. Keep fitting labels intrinsic so their hit area stays compact.
        let title_overflows = label_overflows(window, &title, px(26.), &title_style, title_width);
        let detail_overflows = label_overflows(window, &detail, px(13.), &detail_style, detail_width);
        let labels = v_stack()
            .items_center()
            .w_full()
            .child(
                flat_button("home-instance-picker")
                    .h(px(47.))
                    .max_w_full()
                    .px(label_inset)
                    .gap(title_gap)
                    .text_size(px(26.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .opacity(opacity)
                    .child(
                        div()
                            .min_w(px(0.))
                            .whitespace_nowrap()
                            .when(title_overflows, |text| text.w(title_width).truncate())
                            .child(title),
                    )
                    .when(selected.is_some(), |button| {
                        button.child(themed_icon(lucide_gpui::icon!(chevron_down), chevron_size, muted))
                    })
                    .on_click(|_, _, cx| crate::ui::main_window::show_launcher(cx)),
            )
            .child(
                div()
                    .h(px(20.))
                    .max_w_full()
                    .whitespace_nowrap()
                    .when(detail_overflows, |text| text.w(info_width).truncate())
                    .mt(px(4.))
                    .mb(px(8.))
                    .px(label_inset)
                    .opacity(opacity)
                    .text_size(px(13.))
                    .text_color(muted)
                    .child(detail),
            );
        let info = v_stack()
            .items_center()
            .w(info_width)
            .mt(px(12.))
            .child(labels.mb(px(20.)))
            .child(launch);
        let strip = self.version_rail.render(window, state, &c);
        let mut content = div()
            .id("home-stage")
            .absolute()
            .inset_0()
            .text_color(color)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(origin) = this.gesture_origin else {
                    return;
                };
                if !event.dragging() {
                    return;
                }
                let delta = event.position.x - origin;
                if delta.abs() >= px(8.) {
                    this.suppress_icon_click = true;
                    this.gesture_offset = delta.clamp(-px(72.), px(72.));
                    cx.notify();
                } else if this.gesture_offset != px(0.) {
                    this.gesture_offset = px(0.);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if let Some(origin) = this.gesture_origin.take() {
                        let delta = event.position.x - origin;
                        let direction = if delta >= px(34.) {
                            -1
                        } else if delta <= -px(34.) {
                            1
                        } else {
                            0
                        };
                        this.gesture_offset = px(0.);
                        if direction != 0 {
                            this.suppress_icon_click = true;
                            step(cx, direction);
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.gesture_origin.take().is_some() {
                        this.gesture_offset = px(0.);
                        this.suppress_icon_click = true;
                        cx.notify();
                    }
                }),
            )
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "left" => -1,
                    "right" => 1,
                    _ => return,
                };
                step(cx, delta);
                cx.stop_propagation();
            })
            .child(self.startup.paint(
                Zone::Center,
                v_stack()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(crate::ui::components::page_shell::PAGE_INSET_TOP)
                    .bottom(px(85.))
                    .justify_center()
                    .items_center()
                    .child(stage)
                    .child(info),
            ))
            .child(self.startup.paint(
                Zone::Rail,
                h_stack()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px((size.height / px(1.) * 0.058).clamp(16., 66.)))
                    .justify_center()
                    .child(strip),
            ));
        let injections =
            crate::plugins::runtime::render_injections(cx, InjectionSlot::HomeSidebar, Some("/"));
        if !injections.is_empty() {
            let mut panel = page_panel(&c)
                .id("home-extensions")
                .mt(px(12.))
                .flex_none()
                .p(px(12.));
            for item in injections {
                panel = panel.child(
                    crate::ui::views::plugin::elements::render_validated_view_tree(
                        &item.tree,
                        &item.plugin_id,
                        Some("/"),
                        window,
                        cx,
                    ),
                );
            }
            content = content.child(panel.absolute().right(px(12.)).top(px(12.)).max_w(px(280.)));
        }
        div().absolute().inset_0().child(content)
    }
}
