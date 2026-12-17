//! Shared skeleton primitives. Consumers reuse their real row shell and only
//! supply placeholder geometry. Animation is presentation-only and optional.
use crate::old_ui::theme::ThemeColors;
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

/// Build a bounded placeholder sequence from a consumer's own layout shell.
/// No data model, measurement cache or virtual-list implementation is added.
pub fn rows<E: IntoElement>(
    viewport_height: Pixels,
    pitch: f32,
    page_size: usize,
    build: impl FnMut(usize) -> E,
) -> impl Iterator<Item = E> {
    (0..skeleton_count(viewport_height, pitch, page_size)).map(build)
}

/// Compose text placeholders from width/height pairs using native layout.
pub fn text_lines(
    colors: &ThemeColors,
    lines: &[(f32, f32)],
    gap: Pixels,
) -> Div {
    div().w_full().min_w(px(0.)).overflow_hidden().flex().flex_col().gap(gap)
        .children(lines.iter().map(|&(width, height)| {
            static_block(px(width), px(height), px(4.), colors.text_secondary, 0.10)
                .max_w(relative(1.))
        }))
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

/// Static placeholders use the final catalog row geometry and do not drive
/// animation frames while network IO is pending.
pub fn catalog_skeleton_row(colors: &ThemeColors) -> Div {
    let block = |width, height| static_block(px(width), px(height), px(5.), colors.text_secondary, 0.10);
    div().w_full().h(px(74.)).flex_none().px(px(12.)).py(px(8.))
        .rounded(px(8.)).bg(Hsla { a: 0.35, ..colors.surface })
        .flex().items_center().gap(px(12.))
        .child(block(34., 34.))
        .child(div().flex_1().min_w(px(0.)).child(
            text_lines(colors, &[(132., 13.), (230., 9.), (176., 9.)], px(6.))))
        .child(block(64., 30.))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn visible_rows_are_bounded_by_page_and_viewport() {
        assert_eq!(skeleton_count(px(600.), 84., 12), 8);
        assert_eq!(skeleton_count(px(1080.), 84., 12), 12);
        assert_eq!(skeleton_count(px(600.), 96., 2), 2);
        assert_eq!(skeleton_count(px(0.), 84., 12), 1);
        assert_eq!(skeleton_count(px(600.), 84., 0), 0);
    }
}
