//! Shared skeleton primitives. Consumers reuse their real row shell and only
//! supply placeholder geometry. Animation is presentation-only and optional.
use crate::ui::theme::ThemeColors;
use gpui::{AnimationExt as _, *};
use std::f32::consts::TAU;
use std::time::Duration;

pub fn static_block(width: Pixels, height: Pixels, radius: Pixels, color: Hsla, alpha: f32) -> Div {
    div()
        .w(width)
        .h(height)
        .rounded(radius)
        .bg(Hsla { a: alpha, ..color })
}

/// Bound placeholder work by the current window and the requested page size.
/// The window is a conservative upper bound before the list has a measured scroll extent.
pub fn skeleton_count(window_height: Pixels, pitch: f32, page_size: usize) -> usize {
    let height = (window_height / px(1.)).max(0.);
    ((height / pitch.max(1.)).ceil() as usize).max(1).min(page_size)
}

/// Only text placeholders pulse; thumbnails and action slots remain static.
pub fn skeleton_text(id: SharedString, content: Div) -> AnyElement {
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

pub fn pulse_block(
    id: SharedString,
    width: Pixels,
    height: Pixels,
    radius: Pixels,
    color: Hsla,
    min_alpha: f32,
    max_alpha: f32,
    phase: f32,
) -> AnyElement {
    if crate::core::ui_prefs::reduced_motion() {
        return static_block(width, height, radius, color, max_alpha).into_any_element();
    }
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
            Animation::new(Duration::from_millis(1050))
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

/// Static placeholders use the final catalog row geometry and do not drive
/// animation frames while network IO is pending.
pub fn catalog_skeleton_row(colors: &ThemeColors) -> Div {
    let block = |width, height| static_block(px(width), px(height), px(5.), colors.text_secondary, 0.10);
    div().w_full().h(px(74.)).flex_none().px(px(12.)).py(px(8.))
        .rounded(px(8.)).bg(Hsla { a: 0.35, ..colors.surface })
        .flex().items_center().gap(px(12.))
        .child(block(34., 34.))
        .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(6.))
            .child(block(132., 13.)).child(block(230., 9.)).child(block(176., 9.)))
        .child(block(64., 30.))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_rows_are_bounded_by_page_and_viewport() {
        assert_eq!(skeleton_count(px(600.), 84., 12), 8);
        assert_eq!(skeleton_count(px(1080.), 84., 12), 12);
        assert_eq!(skeleton_count(px(600.), 96., 2), 2);
        assert_eq!(skeleton_count(px(0.), 84., 12), 1);
        assert_eq!(skeleton_count(px(600.), 84., 0), 0);
    }
}
