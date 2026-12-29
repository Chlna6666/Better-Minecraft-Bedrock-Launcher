use crate::ui::state::game_diagnostics::GameDiagnosticsState;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{LauncherDisplayMode, SettingsPageState};
use gpui::*;

use super::common::{snapshot_from_state, spawn_persist_settings};
use super::overview::{group, group_stack, surface};
use super::rows::{form_row, setting_dropdown_row, setting_toggle_row};
use crate::ui::components::button::command;
use crate::ui::components::dropdown::DropdownOption;

pub(super) fn render_game_tab(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
) -> Div {
    group_stack()
        .child(super::game_directories::render(colors))
        .child(group(
            t!("Settings.install"),
            surface(colors)
                .child(visibility_setting(colors, state).border_t(px(0.)))
                .child(keep_package_setting(colors, state)),
        ))
        .child(group(t!("Settings.compatibility"), compatibility_surface(colors, state)))
        .child(group(
            t!("TopNav.support"),
            surface(colors).child(
                form_row(colors).border_t(px(0.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(t!("GameCrash.ui.history")),
                    )
                    .child(
                        command(colors, "game-crash-history-settings", false)
                            .child(t!("SettingsOverview.view"))
                            .on_click(|event, _, cx| {
                                if event.standard_click() {
                                    open_crash_history(cx);
                                }
                            }),
                    ),
            ),
        ))
}

/// The overview's UWP Compatibility entry owns a dedicated detail page.
/// General Game settings can still show the same controls as a section.
pub(super) fn render_compatibility_tab(
    colors: &ThemeColors,
    state: &SettingsPageState,
) -> Div {
    group_stack().child(group("UWP".into(), compatibility_surface(colors, state)))
}

fn compatibility_surface(colors: &ThemeColors, state: &SettingsPageState) -> Div {
    let section = t!("Settings.compatibility");
    surface(colors)
        .child(setting_toggle_row(
            colors,
            section.clone(),
            t!("GameSettings.uwp_minimize_fix"),
            t!("GameSettings.uwp_minimize_fix_desc"),
            state.fix_uwp_minimize,
            "settings-uwp-minimize",
            |settings| settings.fix_uwp_minimize = !settings.fix_uwp_minimize,
        ).border_t(px(0.)))
        .child(setting_toggle_row(
            colors,
            section,
            t!("GameSettings.modify_appx_manifest"),
            t!("GameSettings.modify_appx_manifest_desc"),
            state.modify_appx_manifest,
            "settings-modify-manifest",
            |settings| settings.modify_appx_manifest = !settings.modify_appx_manifest,
        ))
}

pub(super) fn open_crash_history(cx: &mut App) {
    cx.spawn(async move |cx| {
        let history = crate::tasks::runtime::blocking::run_io(|| {
            crate::core::minecraft::diagnostics::recent_reports(20, false)
        })
        .await
        .unwrap_or_default();
        let no_reports = history.is_empty();
        let _ = cx.update_global(|state: &mut GameDiagnosticsState, _| {
            if let Some(report) = history.first().cloned() {
                state.select_report(report);
            } else {
                state.pending = None;
            }
            state.history = history;
        });
        if no_reports {
            let _ = cx.update(|cx| {
                crate::ui::components::toast::push(cx, t!("Diagnostics.toast.no_recent_errors"));
            });
        }
    })
    .detach();
}

pub(super) fn visibility_setting(
    colors: &ThemeColors,
    state: &SettingsPageState,
) -> Stateful<Div> {
    let section = t!("Settings.tabs.game");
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

    setting_dropdown_row(
        colors,
        section,
        t!("GameSettings.launcher_visibility"),
        t!("GameSettings.launcher_visibility_desc"),
        "settings-launcher-display-mode",
        px(176.),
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
                    return None;
                }
                settings.launcher_display_mode = mode;
                Some(snapshot_from_state(settings))
            });
            if let Some(snapshot) = snapshot {
                spawn_persist_settings(snapshot, None, cx);
            }
        },
    )
}

pub(super) fn keep_package_setting(
    colors: &ThemeColors,
    state: &SettingsPageState,
) -> impl IntoElement {
    let section = t!("Settings.tabs.game");
    setting_toggle_row(
        colors,
        section,
        t!("GameSettings.keep_downloaded_game_package"),
        t!("GameSettings.keep_downloaded_game_package_desc"),
        state.keep_downloaded_packages,
        "settings-keep-package",
        |settings| settings.keep_downloaded_packages = !settings.keep_downloaded_packages,
    )
}
