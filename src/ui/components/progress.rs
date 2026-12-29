//! Shared determinate progress primitive used by native and plugin views.
use crate::ui::theme::ThemeColors;
use gpui::{Div, ParentElement, Pixels, Styled, div, relative};

pub(crate) fn track(colors: &ThemeColors, height: Pixels) -> Div {
    div().w_full().h(height).rounded_full().overflow_hidden().bg(colors.progress_track)
}

pub(crate) fn fill(colors: &ThemeColors, ratio: f32) -> Div {
    let ratio = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.0 };
    div().h_full().w(relative(ratio)).rounded_full().bg(colors.progress_fill)
}

pub(crate) fn meter(colors: &ThemeColors, ratio: f32, height: Pixels) -> Div {
    track(colors, height).child(fill(colors, ratio))
}