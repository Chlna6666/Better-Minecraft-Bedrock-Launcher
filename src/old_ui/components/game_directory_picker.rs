use std::path::{Path, PathBuf};

use gpui::*;

use crate::config::game_directories::{NamedGameDirectory, same_path};
use crate::old_ui::components::dropdown::{Dropdown, DropdownOption};
use crate::old_ui::theme::ThemeColors;

/// The last menu row opens the folder picker without adding an entry to settings.
pub(crate) fn dropdown(
    colors: &ThemeColors,
    id: &'static str,
    width: Pixels,
    entries: &[NamedGameDirectory],
    selected: Option<&Path>,
    on_select: impl Fn(PathBuf, &mut App) + 'static,
) -> Dropdown {
    let mut paths = Vec::<PathBuf>::new();
    let mut options = Vec::new();
    for entry in entries {
        if !paths.iter().any(|path| same_path(path, &entry.path)) {
            paths.push(entry.path.clone());
            options.push(directory_option(entry.name.clone().into(), &entry.path));
        }
    }
    let selected_index = if let Some(selected) = selected {
        paths
            .iter()
            .position(|path| same_path(path, selected))
            .unwrap_or_else(|| {
                let index = paths.len();
                paths.push(selected.to_path_buf());
                options.push(directory_option(t!("GameDirectories.temporary"), selected));
                index
            })
    } else {
        usize::MAX
    };
    let label = options
        .get(selected_index)
        .map(|option| option.label.clone())
        .unwrap_or_else(|| t!("DownloadPage.choose_install_location"));
    options.push(DropdownOption::from(t!("GameDirectories.browse")));
    Dropdown::new(
        id,
        colors,
        width,
        label,
        options,
        selected_index,
        true,
        move |index, window, cx| {
            if let Some(path) = paths.get(index) {
                on_select(path.clone(), cx);
            } else if index == paths.len()
                && let Some(path) = crate::utils::file_picker::pick_directory_path(window)
            {
                on_select(path.into(), cx);
            }
        },
    )
    .with_menu_width_limit(px(560.))
}

pub(super) fn directory_option(label: SharedString, path: &Path) -> DropdownOption {
    DropdownOption {
        label,
        detail: Some(path.display().to_string().into()),
    }
}
