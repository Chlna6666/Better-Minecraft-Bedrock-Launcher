use crate::old_ui::state::i18n::I18n;
use crate::old_ui::theme::ThemeColors;
use crate::old_ui::views::settings::state::SettingsPageState;
use gpui::*;

use super::rows::{setting_toggle_row, tab_title};

mod background;
mod font;
mod theme_color;

pub(super) use theme_color::render_theme_color_popup;

pub(super) fn render_customization_tab(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    system_font_names: &[String],
) -> Div {
    let section = t!("Settings.tabs.customization");

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(tab_title(colors, section.clone()))
        .child(
            super::common::inline_card(colors, "settings-interface")
                .items_center()
                .child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(t!("Interface.label")),
                )
                .child(
                    h_stack()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .id("try-ui")
                                .tab_index(0)
                                .cursor_pointer()
                                .py(px(8.))
                                .px(px(25.))
                                .rounded(px(8.))
                                .bg(colors.settings_field_bg)
                                .text_color(colors.text_primary)
                                .hover(|style| style.bg(colors.surface_hover))
                                .on_click(|_, _, cx| {
                                    crate::ui::interface::choose(
                                        crate::config::settings::Interface::Ui,
                                        cx,
                                    )
                                })
                                .child("UI"),
                        )
                        .child(
                            div()
                                .py(px(8.))
                                .px(px(15.))
                                .rounded(px(8.))
                                .bg(colors.accent)
                                .text_color(colors.btn_primary_text)
                                .child("Old UI"),
                        ),
                ),
        )
        .child(setting_toggle_row(
            colors,
            section,
            t!("CustomizationSettings.launch_animation"),
            t!("CustomizationSettings.launch_animation_desc"),
            state.show_launch_animation,
            "settings-launch-anim",
            |settings| settings.show_launch_animation = !settings.show_launch_animation,
        ))
        .child(theme_color::render_theme_color_card(colors, i18n, state))
        .child(font::render_font_card(
            colors,
            i18n,
            state,
            system_font_names,
        ))
        .child(background::render_background_card(colors, i18n, state))
}
