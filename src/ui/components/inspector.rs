//! Shared editor-inspector primitives used by OBJ, image-to-block, and map-item import.
//! Presentation only: the owning view keeps task state, file validation and callbacks.

use std::path::Path;

use gpui::{div, px, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Styled};
use crate::ui::theme::ThemeColors;

/// A restrained, high-contrast section separator for long parameter inspectors.
/// Unlike a button this carries no hover or interaction state.
pub(crate) fn section_title(
    colors: &ThemeColors,
    title: impl Into<SharedString>,
) -> Div {
    div()
        .pt(px(10.))
        .pb(px(3.))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(title.into())
}

/// The name, full path and replacement action describe one input. Keep paths
/// available on hover without letting a long directory push controls offscreen.
pub(crate) fn source_card(
    colors: &ThemeColors,
    kind: impl Into<SharedString>,
    source: Option<&Path>,
    hint: impl Into<SharedString>,
    browse: impl IntoElement,
) -> Div {
    use crate::ui::components::tooltip::Tooltip;
    let name = source.and_then(Path::file_name)
        .map(|file| file.to_string_lossy().into_owned())
        .unwrap_or_else(|| t!("Inspector.no_file_selected").to_string());
    let path = source.map(|file| file.display().to_string())
        .unwrap_or_else(|| t!("Inspector.select_or_drop").to_string());
    let kind = kind.into();
    let hint = hint.into();
    let file = div().id("map-source-path").flex_1().min_w(px(0.)).overflow_hidden()
        .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM)
            .text_color(colors.text_primary).child(name))
        .child(div().truncate().text_size(px(12.)).text_color(colors.text_secondary)
            .child(kind));
    div().min_w(px(0.)).flex().items_center().gap(px(10.))
        .child(Tooltip::new(SharedString::from(format!("{path}\n{hint}"))).attach(file))
        .child(browse)
}

/// A result is read-only, not an additional card or control.
pub(crate) fn result_summary(
    colors: &ThemeColors,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> Div {
    div().min_w(px(0.)).flex().flex_wrap().items_center().gap(px(6.))
        .child(div().text_size(px(12.)).text_color(colors.text_secondary).child(label.into()))
        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM)
            .text_color(colors.text_primary).child(value.into()))
}

/// The inspector provides the background. Use an inset hairline, not a stack
/// of nested cards, to separate field groups while preserving their hit targets.
pub(crate) fn field_group(colors: &ThemeColors) -> Div {
    div().min_w(px(0.)).border_t_1().border_color(colors.border)
        .pt(px(12.)).flex().flex_col().gap(px(12.))
}
