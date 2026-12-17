pub(super) use crate::ui::components::button::{
    ghost_button, icon_action, primary_button, secondary_button,
};
use crate::ui::theme::ThemeColors;
use gpui::*;

pub fn page_shell(content: impl IntoElement, colors: &ThemeColors) -> Div {
    let _ = colors;
    crate::ui::components::page_shell::page_frame(content)
}

pub fn panel_shell(colors: &ThemeColors) -> Div {
    crate::ui::components::page_shell::page_panel(colors)
}

pub fn subtle_badge(colors: &ThemeColors, label: impl Into<SharedString>) -> Div {
    div()
        .px(px(10.))
        .py(px(3.))
        .rounded(px(crate::ui::theme::tokens::radius::FULL))
        .bg(colors.surface_hover)
        .text_size(px(11.))
        .text_color(colors.text_secondary)
        .child(label.into())
}

pub fn empty_state(
    colors: &ThemeColors,
    _icon_path: &'static str,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
) -> Div {
    gpui::center().size_full().child(
        v_stack()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(colors.text_primary)
                    .child(title.into()),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(description.into()),
            ),
    )
}

pub fn card_title(colors: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(text.into())
}
