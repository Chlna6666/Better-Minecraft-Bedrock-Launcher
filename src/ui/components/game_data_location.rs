use std::path::Path;

use gpui::*;

use crate::config::game_directories::same_path;
use crate::core::minecraft::paths::GameDataLocation;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::game_directory_picker::directory_option;
use crate::ui::theme::ThemeColors;

pub(crate) fn render(
    colors: &ThemeColors,
    location: &GameDataLocation,
    directory: Option<&Path>,
    on_change: impl Fn(GameDataLocation, &mut App) + 'static,
) -> Div {
    render_with_size(colors, location, directory, px(300.), px(40.), on_change)
}

pub(crate) fn render_with_size(
    colors: &ThemeColors,
    location: &GameDataLocation,
    directory: Option<&Path>,
    width: Pixels,
    height: Pixels,
    on_change: impl Fn(GameDataLocation, &mut App) + 'static,
) -> Div {
    let custom = match location {
        GameDataLocation::Custom(path) => Some(path.as_path()),
        _ => None,
    };
    let options = location_options(custom);
    let selected = match location {
        GameDataLocation::Instance => 0,
        GameDataLocation::System => 1,
        GameDataLocation::Custom(path) => options.iter().position(|(choice, _)| {
            matches!(choice, GameDataLocation::Custom(saved) if same_path(saved, path))
        }).unwrap_or(usize::MAX),
    };
    let label = options
        .get(selected)
        .map(|(_, option)| option.label.clone())
        .unwrap_or_else(|| t!("GameDirectories.choose_data"));
    let mut items = options
        .iter()
        .map(|(_, option)| option.clone())
        .collect::<Vec<_>>();
    items.push(DropdownOption::from(t!("GameDirectories.browse")));
    let picker = Dropdown::new(
        "game-data-location-selection",
        colors,
        width,
        label,
        items,
        selected,
        true,
        move |index, window, cx| {
            if let Some((selected, _)) = options.get(index) {
                on_change(selected.clone(), cx);
            } else if index == options.len()
                && let Some(path) = crate::utils::file_picker::pick_directory_path(window)
            {
                on_change(GameDataLocation::Custom(path.into()), cx);
            }
        },
    )
    .with_height(height)
    .with_menu_width_limit(px(560.));

    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("VersionSettingsModal.data_location")),
        )
        .child(picker)
        .children(directory.or(custom).map(|path| {
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(path.display().to_string())
        }))
}

fn location_options(custom: Option<&Path>) -> Vec<(GameDataLocation, DropdownOption)> {
    let mut options = vec![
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
        options.extend(config.game.data_directories.into_iter().map(|entry| {
            let option = directory_option(entry.name.into(), &entry.path);
            (GameDataLocation::Custom(entry.path), option)
        }));
    }
    if let Some(path) = custom
        && !options.iter().any(|(choice, _)| matches!(choice, GameDataLocation::Custom(saved) if same_path(saved, path)))
    {
        options.push((
            GameDataLocation::Custom(path.to_path_buf()),
            directory_option(t!("GameDirectories.temporary"), path),
        ));
    }
    options
}
