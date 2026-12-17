//! Lightweight, reusable selection chip for compact tool inspectors.
//! This is a presentation primitive only; the owner supplies the action and state.

use crate::ui::theme::ThemeColors;
use gpui::{div, px, Div, FontWeight, InteractiveElement, ParentElement, SharedString, Styled};

/// A compact mutually-selectable option. Unlike a primary action button, this
/// communicates state and deliberately does not launch any command by itself.
pub(crate) fn chip(
    colors: &ThemeColors,
    label: impl Into<SharedString>,
    selected: bool,
) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.))
        .rounded(px(9.))
        .bg(if selected { colors.accent_wash } else { colors.surface })
        .hover(|style| if selected { style } else { style.bg(colors.surface_hover) })
        .text_size(px(12.0))
        .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .text_color(if selected { colors.accent_text } else { colors.text_primary })
        .cursor_pointer()
        .child(label.into())
}
