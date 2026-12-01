use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{DownloadPageState, DownloadTab};
use gpui::{AnimationExt as _, *};
use std::f32::consts::TAU;
use std::time::Duration;

const MOD_PULSE_DURATION: Duration = Duration::from_millis(1050);

const MOD_CARD_HEIGHT: f32 = 160.0;

pub(super) fn should_render_loading(state: &DownloadPageState, tab: DownloadTab) -> bool {
    match tab {
        DownloadTab::Plugin | DownloadTab::Game | DownloadTab::ResourcePack => false,
        // LeviLamina owns its list skeleton; only the native card catalog
        // uses this legacy card-shaped placeholder.
        DownloadTab::Mod => state.levilauncher_selected_loader == "native"
            && !state.native_mods_loaded && state.native_mods_error.is_none(),
    }
}

fn visible_count(viewport_height: Pixels, pitch: f32, min: usize, max: usize) -> usize {
    let height = (viewport_height / px(1.0)).max(pitch);
    ((height / pitch).ceil() as usize).clamp(min, max)
}

pub(super) fn static_block(width: Pixels, height: Pixels, radius: Pixels, color: Hsla, alpha: f32) -> Div {
    div()
        .w(width)
        .h(height)
        .rounded(radius)
        .bg(Hsla { a: alpha, ..color })
}

/// Bound placeholder work by the current window and the requested page size.
/// The window is a conservative upper bound before the list has a measured scroll extent.
pub(super) fn skeleton_count(window_height: Pixels, pitch: f32, page_size: usize) -> usize {
    let height = (window_height / px(1.)).max(0.);
    ((height / pitch.max(1.)).ceil() as usize).max(1).min(page_size)
}

/// Only text placeholders pulse; thumbnails and action slots remain static.
pub(super) fn skeleton_text(id: SharedString, content: Div) -> AnyElement {
    if crate::core::ui_prefs::reduced_motion() {
        return content.into_any_element();
    }
    content
        .with_visual_animation(
            id,
            Animation::new(Duration::from_millis(1400))
                .repeat()
                .with_easing(|t| (0.5 - 0.5 * (TAU * t).cos()).clamp(0.0, 1.0))
                .with_property(AnimationProperty::opacity(0.70, 1.0)),
        )
        .expect("animation declares presentation properties")
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{should_render_loading, skeleton_count, DownloadPageState, DownloadTab};
    use gpui::px;

    #[test]
    fn levilamina_uses_its_own_list_skeleton_not_native_cards() {
        let mut state = DownloadPageState::default();
        assert!(!should_render_loading(&state, DownloadTab::Mod));
        state.levilauncher_selected_loader = gpui::SharedString::from("native");
        assert!(should_render_loading(&state, DownloadTab::Mod));
    }

    #[test]
    fn skeleton_count_covers_initial_and_resized_windows() {
        assert_eq!(skeleton_count(px(600.), 84., 12), 8);
        assert_eq!(skeleton_count(px(1080.), 84., 12), 12);
        assert_eq!(skeleton_count(px(600.), 96., 2), 2);
        assert_eq!(skeleton_count(px(0.), 84., 12), 1);
    }
}

fn mod_pulse_block(
    id: SharedString,
    width: Pixels,
    height: Pixels,
    radius: Pixels,
    color: Hsla,
    min_alpha: f32,
    max_alpha: f32,
    phase: f32,
) -> AnyElement {
    let base_opacity = if max_alpha > f32::EPSILON {
        (min_alpha / max_alpha).clamp(0.0, 1.0)
    } else {
        0.0
    };

    div()
        .w(width)
        .h(height)
        .rounded(radius)
        .bg(Hsla {
            a: max_alpha,
            ..color
        })
        .with_visual_animation(
            id,
            Animation::new(MOD_PULSE_DURATION)
                .repeat()
                .with_easing(move |t| {
                    let p = (t + phase).fract();
                    (0.5 - 0.5 * (TAU * p).cos()).clamp(0.0, 1.0)
                })
                .with_property(AnimationProperty::opacity(base_opacity, 1.0)),
        )
        .expect("animation declares presentation properties")
        .into_any_element()
}

fn render_mod_loading(colors: &ThemeColors, viewport_height: Pixels) -> Div {
    let rows = visible_count(viewport_height, MOD_CARD_HEIGHT + 16.0, 2, 4);
    let card_count = (rows * 3).clamp(6, 12);
    let cards = (0..card_count)
        .map(|card| {
            let phase = (card % 3) as f32 * 0.08 + (card / 3) as f32 * 0.025;
            let id = |name: &str| SharedString::from(format!("mod-loading-{card}-{name}"));
            div()
                .w(px(320.0))
                .flex_grow()
                .min_h(px(MOD_CARD_HEIGHT))
                .rounded(px(crate::ui::theme::tokens::radius::MD))
                .border_1()
                .border_color(Hsla {
                    a: 0.18,
                    ..colors.border
                })
                .bg(Hsla {
                    a: 0.45,
                    ..colors.surface
                })
                .p(px(14.0))
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(12.0))
                                .child(mod_pulse_block(
                                    id("avatar"),
                                    px(48.0),
                                    px(48.0),
                                    px(crate::ui::theme::tokens::radius::SM),
                                    colors.accent,
                                    0.05,
                                    0.16,
                                    phase,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(5.0))
                                        .child(mod_pulse_block(
                                            id("name"),
                                            px(168.0),
                                            px(14.0),
                                            px(crate::ui::theme::tokens::radius::FULL),
                                            colors.text_secondary,
                                            0.05,
                                            0.17,
                                            phase + 0.06,
                                        ))
                                        .child(mod_pulse_block(
                                            id("package"),
                                            px(118.0),
                                            px(10.0),
                                            px(crate::ui::theme::tokens::radius::FULL),
                                            colors.text_secondary,
                                            0.04,
                                            0.13,
                                            phase + 0.12,
                                        )),
                                ),
                        )
                        .child(mod_pulse_block(
                            id("desc-a"),
                            px(250.0),
                            px(10.0),
                            px(crate::ui::theme::tokens::radius::FULL),
                            colors.text_secondary,
                            0.04,
                            0.12,
                            phase + 0.18,
                        ))
                        .child(mod_pulse_block(
                            id("desc-b"),
                            px(205.0),
                            px(10.0),
                            px(crate::ui::theme::tokens::radius::FULL),
                            colors.text_secondary,
                            0.04,
                            0.12,
                            phase + 0.22,
                        )),
                )
                .child(
                    div()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(Hsla {
                            a: 0.06,
                            ..colors.border
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(mod_pulse_block(
                                    id("version"),
                                    px(54.0),
                                    px(18.0),
                                    px(crate::ui::theme::tokens::radius::XS),
                                    colors.accent,
                                    0.05,
                                    0.14,
                                    phase + 0.28,
                                ))
                                .child(mod_pulse_block(
                                    id("stars"),
                                    px(42.0),
                                    px(10.0),
                                    px(crate::ui::theme::tokens::radius::FULL),
                                    colors.text_secondary,
                                    0.04,
                                    0.12,
                                    phase + 0.32,
                                )),
                        )
                        .child(mod_pulse_block(
                            id("detail"),
                            px(68.0),
                            px(28.0),
                            px(crate::ui::theme::tokens::radius::SM),
                            colors.accent,
                            0.05,
                            0.15,
                            phase + 0.36,
                        )),
                )
                .into_any_element()
        })
        .collect::<Vec<_>>();

    div()
        .size_full()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .px(px(20.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(Hsla {
                    a: 0.08,
                    ..colors.border
                })
                .flex()
                .items_center()
                .justify_between()
                .child(static_block(
                    px(180.0),
                    px(18.0),
                    px(crate::ui::theme::tokens::radius::SM),
                    colors.text_secondary,
                    0.06,
                ))
                .child(static_block(
                    px(230.0),
                    px(10.0),
                    px(crate::ui::theme::tokens::radius::FULL),
                    colors.text_secondary,
                    0.045,
                )),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden()
                .p(px(20.0))
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .items_stretch()
                .children(cards),
        )
}

#[derive(IntoElement)]
struct DownloadLoadingPlaceholder {
    colors: ThemeColors,
    viewport_height: Pixels,
}

impl RenderOnce for DownloadLoadingPlaceholder {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        render_mod_loading(&self.colors, self.viewport_height)
    }
}

pub(super) fn render_loading_placeholder(
    colors: &ThemeColors,
    viewport_height: Pixels,
) -> impl IntoElement {
    DownloadLoadingPlaceholder {
        colors: colors.clone(),
        viewport_height,
    }
}

/// Static placeholders use the final catalog row geometry and do not drive
/// animation frames while network IO is pending.
pub(super) fn catalog_skeleton_row(colors: &ThemeColors) -> Div {
    let block = |width, height| static_block(px(width), px(height), px(5.), colors.text_secondary, 0.10);
    div().w_full().h(px(74.)).flex_none().px(px(12.)).py(px(8.))
        .rounded(px(8.)).bg(Hsla { a: 0.35, ..colors.surface })
        .flex().items_center().gap(px(12.))
        .child(block(34., 34.))
        .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(6.))
            .child(block(132., 13.)).child(block(230., 9.)).child(block(176., 9.)))
        .child(block(64., 30.))
}

/// Non-disruptive failure notice outside the retained scrolling list.
pub(super) fn refresh_error(colors: &ThemeColors, message: SharedString) -> Div {
    div().w_full().flex_none().px(px(14.)).py(px(7.))
        .bg(Hsla { a: 0.08, ..colors.danger })
        .text_color(colors.danger).text_size(px(12.))
        .overflow_hidden().text_ellipsis().child(message)
}
