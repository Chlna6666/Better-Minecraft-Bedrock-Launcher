use super::{VersionSettingsModalState, VersionSettingsToggle, levilamina, render_toggle_card};
use crate::old_ui::state::i18n::I18n;
use crate::old_ui::theme::ThemeColors;
use crate::old_ui::views::manage::ManagePageView;
use gpui::*;

pub(super) fn render_cards(
    state: &VersionSettingsModalState,
    colors: &ThemeColors,
    i18n: &I18n,
    view_handle: WeakEntity<ManagePageView>,
) -> Vec<AnyElement> {
    if !state.version.is_gdk() {
        return vec![render_uwp_notice(colors).into_any_element()];
    }

    let mut cards = vec![
        levilamina::render_card(state, colors, i18n, view_handle.clone()),
        render_toggle_card(
            "settings-debug-console",
            colors,
            t!("VersionSettingsModal.debug_console_label"),
            t!("VersionSettingsModal.debug_console_desc"),
            state.config.enable_debug_console,
            VersionSettingsToggle::DebugConsole,
            view_handle.clone(),
        )
        .into_any_element(),
    ];
    #[cfg(any(windows, target_os = "linux"))]
    if state.config.loader_mode == Some(crate::core::version::settings::LoaderMode::BLoader) && !state.saving {
        let instance = std::path::PathBuf::from(state.version.path.as_ref());
        cards.push(super::panel_shell(colors)
            .w_full()
            .p(px(12.))
            .child(super::secondary_button(colors, "instance-bloader-check-update", t!("BLoaderRuntime.checkUpdate"))
                .on_click(move |_, _, _| {
                    crate::core::minecraft::launcher::bloader_checks::schedule_instance(instance.clone(), true);
                }))
            .into_any_element());
    }
    if cfg!(any(windows, target_os = "linux")) {
        cards.push(render_data_location(state, colors, view_handle).into_any_element());
    }
    cards
}

fn render_data_location(
    state: &VersionSettingsModalState,
    colors: &ThemeColors,
    view_handle: WeakEntity<ManagePageView>,
) -> Div {
    use crate::core::minecraft::paths::{GameDataLocation, GamePathOptions, game_root_at};
    use std::path::Path;

    let config = &state.config;
    let location = GameDataLocation::from_redirection(
        config.enable_redirection,
        config.game_data_directory.clone(),
    );
    let options = GamePathOptions {
        build_type: state.version.build_type(),
        edition: state.version.edition(),
        version_name: state.version.folder.to_string(),
        enable_isolation: config.enable_redirection,
        user_id: None,
        allow_shared_fallback: false,
    };
    let directory = game_root_at(
        &options,
        Path::new(state.version.path.as_ref()),
        config.game_data_directory.as_deref(),
    );
    let open_handle = view_handle.clone();
    super::panel_shell(colors)
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .child(crate::old_ui::components::game_data_location::render(
            colors,
            &location,
            directory.as_deref(),
            move |location, cx| {
                let _ =
                    view_handle.update(cx, |this, cx| this.set_game_data_location(location, cx));
            },
        ))
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(t!("VersionSettingsModal.data_location_desc")),
        )
        .children(directory.map(|path| {
            let path = SharedString::from(path.to_string_lossy().into_owned());
            crate::old_ui::components::button::secondary_button(
                colors,
                "open-game-data-directory",
                t!("VersionSettingsModal.open_data_location"),
            )
            .on_click(move |_, _, cx| {
                let _ =
                    open_handle.update(cx, |this, cx| this.open_path_background(path.clone(), cx));
            })
        }))
}

fn render_uwp_notice(colors: &ThemeColors) -> Div {
    div()
        .w_full()
        .p(px(14.))
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.28,
            ..colors.accent
        })
        .bg(Hsla {
            a: 0.08,
            ..colors.accent
        })
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(t!("VersionSettingsModal.uwp_compatibility_label")),
        )
        .child(
            div()
                .text_size(px(12.))
                .line_height(relative(1.45))
                .text_color(colors.text_secondary)
                .child(t!("VersionSettingsModal.uwp_compatibility_desc")),
        )
}
