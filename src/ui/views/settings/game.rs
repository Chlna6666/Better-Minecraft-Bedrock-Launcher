use crate::ui::state::game_diagnostics::GameDiagnosticsState;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{LauncherDisplayMode, SettingsPageState};
use gpui::*;

use super::common::{snapshot_from_state, spawn_persist_settings};
use super::rows::{setting_dropdown_row, setting_toggle_row, tab_title};
use crate::ui::components::dropdown::DropdownOption;

pub(super) fn render_game_tab(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
) -> Div {
    let section = t!("Settings.tabs.game");

    if cfg!(target_os = "android") {
        return div().flex().flex_col().gap(px(10.))
            .child(tab_title(colors, section))
            .child(div().px(px(10.)).text_color(colors.text_secondary)
                .child(t!("Android.launcher_account_scope")))
            .child(div().px(px(10.)).text_color(colors.text_secondary)
                .child(t!("Android.instance_runtime_unavailable")))
            .child(
                div().id("android-settings-game-accounts").p(px(10.))
                    .rounded(px(8.)).bg(colors.accent.opacity(0.12))
                    .text_color(colors.text_primary).cursor_pointer()
                    .child(t!("Auth.add_microsoft_account"))
                    .on_click(|_, _, cx| {
                        cx.update_global(|auth: &mut crate::ui::state::bedrock_auth::BedrockAuthState, _| {
                            if !auth.dialog_open { auth.toggle_dialog(); }
                        });
                    }),
            );
    }

    let display_mode_options = vec![
        DropdownOption::from(t!("GameSettings.visibility.minimize")),
        DropdownOption::from(t!("GameSettings.visibility.close")),
        DropdownOption::from(t!("GameSettings.visibility.keep")),
    ];

    let (display_mode_label, display_mode_selected) = match state.launcher_display_mode {
        LauncherDisplayMode::MinimizeOnLaunch => (t!("GameSettings.visibility.minimize"), 0usize),
        LauncherDisplayMode::CloseOnLaunch => (t!("GameSettings.visibility.close"), 1usize),
        LauncherDisplayMode::KeepVisible => (t!("GameSettings.visibility.keep"), 2usize),
    };

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(tab_title(colors, section.clone()))
        .child(setting_dropdown_row(
            colors,
            section.clone(),
            t!("GameSettings.launcher_visibility"),
            t!("GameSettings.launcher_visibility_desc"),
            "settings-launcher-display-mode",
            px(220.),
            display_mode_label,
            display_mode_options,
            display_mode_selected,
            true,
            move |index, _window, cx| {
                let mode = match index {
                    0 => LauncherDisplayMode::MinimizeOnLaunch,
                    1 => LauncherDisplayMode::CloseOnLaunch,
                    _ => LauncherDisplayMode::KeepVisible,
                };
                let snapshot = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                    if settings.launcher_display_mode == mode {
                        return snapshot_from_state(settings);
                    }
                    settings.launcher_display_mode = mode;
                    snapshot_from_state(settings)
                });
                spawn_persist_settings(snapshot, None, cx);
            },
        ))
        .child(setting_toggle_row(
            colors,
            section.clone(),
            t!("GameSettings.uwp_minimize_fix"),
            t!("GameSettings.uwp_minimize_fix_desc"),
            state.fix_uwp_minimize,
            "settings-uwp-minimize",
            |settings| settings.fix_uwp_minimize = !settings.fix_uwp_minimize,
        ))
        .child(setting_toggle_row(
            colors,
            section.clone(),
            t!("GameSettings.keep_downloaded_game_package"),
            t!("GameSettings.keep_downloaded_game_package_desc"),
            state.keep_downloaded_packages,
            "settings-keep-package",
            |settings| settings.keep_downloaded_packages = !settings.keep_downloaded_packages,
        ))
        .child(setting_toggle_row(
            colors,
            section,
            t!("GameSettings.modify_appx_manifest"),
            t!("GameSettings.modify_appx_manifest_desc"),
            state.modify_appx_manifest,
            "settings-modify-manifest",
            |settings| settings.modify_appx_manifest = !settings.modify_appx_manifest,
        ))
        .child(
            div()
                .id("game-crash-history-settings")
                .cursor_pointer()
                .rounded(px(10.))
                .border_1()
                .border_color(colors.border)
                .p(px(14.))
                .text_color(colors.text_primary)
                .child(t!("GameCrash.settings.history"))
                .on_click(|_, _, cx| {
                    cx.spawn(async move |cx| {
                        let history = crate::tasks::runtime::blocking::run_io(|| {
                            crate::core::minecraft::diagnostics::recent_reports(20, false)
                        })
                        .await
                        .unwrap_or_default();
                        let _ = cx.update_global(|state: &mut GameDiagnosticsState, _| {
                            if let Some(report) = history.first().cloned() {
                                state.select_report(report);
                            } else {
                                state.pending = None;
                            }
                            state.history = history;
                        });
                    })
                    .detach();
                }),
        )
}
