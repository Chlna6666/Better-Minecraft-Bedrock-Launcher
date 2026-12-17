use super::{VersionSettingsModalState, link_action, row};
use crate::config::game_directories::same_path;
use crate::core::minecraft::paths::GameDataLocation;
use crate::ui::components::{
    button::command,
    dropdown::{Dropdown, DropdownOption},
};
use crate::ui::components::game_directory_picker::directory_option;
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::ManagePageView;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) fn data_rows(
    state: &VersionSettingsModalState,
    c: &ThemeColors,
    view: WeakEntity<ManagePageView>,
    editable: bool,
) -> Vec<AnyElement> {
    let current = GameDataLocation::from_redirection(
        state.config.enable_redirection,
        state.config.game_data_directory.clone(),
    );
    let custom = match &current {
        GameDataLocation::Custom(path) => Some(path.clone()),
        _ => None,
    };
    let mut choices = vec![
        (
            GameDataLocation::Instance,
            DropdownOption::from(t!("VersionSettingsModal.data_instance")),
        ),
        (
            GameDataLocation::System,
            DropdownOption::from(t!("VersionSettingsModal.data_system")),
        ),
    ];
    if let Ok(config) = crate::config::settings::read() {
        choices.extend(config.game.data_directories.into_iter().map(|entry| {
            let option = directory_option(entry.name.into(), &entry.path);
            (GameDataLocation::Custom(entry.path), option)
        }));
    }
    if let Some(path) = custom.as_deref()
        && !choices.iter().any(|(location, _)| {
            matches!(location, GameDataLocation::Custom(saved) if same_path(saved, path))
        })
    {
        choices.push((
            GameDataLocation::Custom(path.to_path_buf()),
            directory_option(t!("GameDirectories.temporary"), path),
        ));
    }
    let index = match &current {
        GameDataLocation::Instance => 0,
        GameDataLocation::System => 1,
        GameDataLocation::Custom(path) => choices.iter().position(|(item, _)| {
            matches!(item, GameDataLocation::Custom(saved) if same_path(saved, path))
        }).unwrap_or(usize::MAX),
    };
    let label = choices
        .get(index)
        .map(|(_, option)| option.label.clone())
        .unwrap_or_else(|| t!("VersionSettingsModal.data_custom"));
    let mut options: Vec<_> = choices.iter().map(|(_, option)| option.clone()).collect();
    options.push(DropdownOption::from(t!("GameDirectories.browse")));
    let select = view.clone();
    let location_selector = Dropdown::new(
        "game-data-location-selection",
        c,
        px(230.),
        label,
        options,
        index,
        editable,
        move |index, window, cx| {
            let location = choices
                .get(index)
                .map(|(location, _)| location.clone())
                .or_else(|| {
                    if index != choices.len() {
                        return None;
                    }
                    crate::utils::file_picker::pick_directory_path(window)
                        .map(|path| GameDataLocation::Custom(path.into()))
                });
            if let Some(location) = location {
                let _ = select.update(cx, |this, cx| this.set_game_data_location(location, cx));
            }
        },
    )
    .fit_trigger_label()
    .with_height(px(39.))
    .with_menu_width_limit(px(560.));

    let mut rows = vec![
        row(
            c,
            t!("VersionSettingsModal.data_location"),
            None,
            location_selector,
        )
        .min_h(px(66.))
        .into_any_element(),
    ];
    let browse = view.clone();
    let path_label: SharedString = custom
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned().into())
        .unwrap_or_else(|| t!("GameDirectories.browse"));
    let field = command(c, "manage-settings-custom-directory", false)
        .w(px(210.))
        .max_w(relative(0.56))
        .h(px(39.))
        .rounded(px(10.))
        .px(px(11.))
        .justify_start()
        .bg(c.canvas_field)
        .border_color(c.border)
        .text_color(if custom.is_some() { c.text_primary } else { c.text_secondary })
        .text_size(px(13.))
        .child(div().min_w(px(0.)).truncate().child(path_label))
        .tab_stop(editable)
        .when(editable, |button| {
            button.on_click(move |_, window, cx| {
                if let Some(path) = crate::utils::file_picker::pick_directory_path(window) {
                    let _ = browse.update(cx, |this, cx| {
                        this.set_game_data_location(GameDataLocation::Custom(path.into()), cx)
                    });
                }
            })
        });
    rows.push(
        row(c, t!("InstanceSettings.custom_directory"), None, field)
            .min_h(px(66.))
            .into_any_element(),
    );
    if let Some(path) = custom {
        let path: SharedString = path.to_string_lossy().into_owned().into();
        rows.push(
            row(
                c,
                t!("VersionSettingsModal.open_data_location"),
                None,
                link_action(c, "open-game-data-directory", t!("Html.open")).on_click(
                    move |_, _, cx| {
                        let _ =
                            view.update(cx, |this, cx| this.open_path_background(path.clone(), cx));
                    },
                ),
            )
            .into_any_element(),
        );
    }
    rows
}
