use crate::ui::state::i18n::I18n;
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{SettingsPageState, SettingsTab};
use gpui::StatefulInteractiveElement as _;
use gpui::*;

#[cfg(target_os = "linux")]
use super::proton_gdk;
use super::{about, customization, game, launcher, plugins};

pub(super) fn render_settings_content(
    colors: &ThemeColors,
    window_width: Pixels,
    render_engine: SharedString,
    i18n: &I18n,
    state: &SettingsPageState,
    account: Option<&crate::core::bedrock_auth::AuthSnapshot>,
    plugin_model: &plugins::PluginSettingsModel,
    update: &UpdateState,
    system_font_names: &[String],
    mode: &str,
) -> impl IntoElement {
    let panel: AnyElement = match state.tab {
        SettingsTab::Preview | SettingsTab::CloudStorage => unreachable!("tab owns isolated component state"),
        SettingsTab::Overview => super::overview::render(colors, state, account).into_any_element(),
        SettingsTab::Game => game::render_game_tab(colors, i18n, state).into_any_element(),
        SettingsTab::Launcher => {
            launcher::render_launcher_tab(colors, i18n, state).into_any_element()
        }
        #[cfg(target_os = "linux")]
        SettingsTab::ProtonGdk => proton_gdk::render(colors, i18n, state).into_any_element(),
        SettingsTab::Customization => {
            customization::render_customization_tab(colors, i18n, state, system_font_names, mode)
                .into_any_element()
        }
        SettingsTab::Storage => super::storage::render(colors, state).into_any_element(),
        SettingsTab::Plugins => {
            plugins::render_plugins_tab(colors, i18n, state, plugin_model, window_width <= px(760.)).into_any_element()
        }
        SettingsTab::About => {
            about::render_about_tab(colors, window_width, render_engine, state, update)
                .into_any_element()
        }
    };
    v_stack()
        .id((
            "settings-content",
            2 * state.tab as usize + usize::from(state.tab == SettingsTab::About && state.credits),
        ))
        .flex_1()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_y_scroll()
        .scrollbar_width(px(0.))
        .child(
            h_stack()
                .w_full()
                .flex_none()
                .justify_center()
                .child(div().w_full().min_w(px(0.)).max_w(about::content_width(state.tab == SettingsTab::About && state.credits)).child(panel)),
        )
}
