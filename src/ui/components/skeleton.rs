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
