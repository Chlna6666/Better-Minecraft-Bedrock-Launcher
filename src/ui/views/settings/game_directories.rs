use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::*;

use super::state::SettingsPageState;
use crate::config::game_directories::{
    DirectoryKind, NamedGameDirectory, same_path, suggested_name,
};
use crate::config::settings::{self, GameConfig};
use crate::ui::components::button::{ghost_button, secondary_button};
use crate::ui::components::input::{Input, InputState};
use crate::ui::components::{dialog, modal, toast};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;

pub(crate) struct DirectoryEditor {
    kind: DirectoryKind,
    existing_path: Option<PathBuf>,
    name: Entity<InputState>,
    directory: Entity<InputState>,
}

pub(super) fn render(colors: &ThemeColors) -> Div {
    let config = settings::read()
        .map(|config| config.game)
        .unwrap_or_default();
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(section(colors, &config, DirectoryKind::Install))
        .when(cfg!(windows), |view| {
            view.child(section(colors, &config, DirectoryKind::Data))
        })
}

fn section(colors: &ThemeColors, config: &GameConfig, kind: DirectoryKind) -> Div {
    let (title, add_id) = match kind {
        DirectoryKind::Install => (t!("GameDirectories.install"), "add-install-directory"),
        DirectoryKind::Data => (t!("GameDirectories.data"), "add-game-data-directory"),
    };
    let mut section = div()
        .p(px(14.))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(colors.settings_card_bg)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(
                    secondary_button(colors, add_id, t!("GameDirectories.add")).on_click(
                        move |_, window, cx| {
                            edit_directory(kind, None, window, cx);
                        },
                    ),
                ),
        );
    if kind == DirectoryKind::Install {
        section = section.child(built_in_row(colors, config.install_directory.is_none()));
    }
    let entries = kind.entries(config);
    for (index, entry) in entries.iter().enumerate() {
        let is_default = kind == DirectoryKind::Install
            && config
                .install_directory
                .as_deref()
                .is_some_and(|path| same_path(path, &entry.path));
        section = section.child(directory_row(colors, kind, index, entry, is_default));
    }
    if kind == DirectoryKind::Data && entries.is_empty() {
        section = section.child(
            div()
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .child(t!("GameDirectories.data_empty")),
        );
    }
    section
}

fn built_in_row(colors: &ThemeColors, is_default: bool) -> Div {
    row(colors)
        .child(directory_text(
            colors,
            t!("GameDirectories.built_in"),
            &crate::core::version::locations::default_root(),
        ))
        .when(is_default, |view| view.child(default_label(colors)))
        .when(!is_default, |view| {
            view.child(
                ghost_button(
                    colors,
                    "restore-default-install-root",
                    t!("GameDirectories.set_default"),
                )
                .on_click(|_, _, cx| set_default(None, cx)),
            )
        })
}

fn directory_row(
    colors: &ThemeColors,
    kind: DirectoryKind,
    index: usize,
    entry: &NamedGameDirectory,
    is_default: bool,
) -> Div {
    let edit_path = entry.path.clone();
    let default_path = entry.path.clone();
    let remove_path = entry.path.clone();
    let id = |action| SharedString::from(format!("{kind:?}-directory-{index}-{action}"));
    row(colors)
        .child(directory_text(
            colors,
            entry.name.clone().into(),
            &entry.path,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap(px(4.))
                .when(is_default, |view| view.child(default_label(colors)))
                .when(kind == DirectoryKind::Install && !is_default, |view| {
                    view.child(
                        ghost_button(colors, id("default"), t!("GameDirectories.set_default"))
                            .on_click(move |_, _, cx| set_default(Some(default_path.clone()), cx)),
                    )
                })
                .child(
                    ghost_button(colors, id("rename"), t!("GameDirectories.rename")).on_click(
                        move |_, window, cx| {
                            edit_directory(kind, Some(edit_path.clone()), window, cx)
                        },
                    ),
                )
                .child(
                    ghost_button(colors, id("remove"), t!("GameDirectories.remove"))
                        .on_click(move |_, _, cx| remove(kind, &remove_path, cx)),
                ),
        )
}

fn row(colors: &ThemeColors) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .py(px(8.))
        .border_t_1()
        .border_color(Hsla {
            a: 0.30,
            ..colors.border
        })
}

fn directory_text(colors: &ThemeColors, name: SharedString, path: &Path) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(path.display().to_string()),
        )
}

fn default_label(colors: &ThemeColors) -> Div {
    div()
        .text_size(px(12.))
        .text_color(colors.accent)
        .child(t!("GameDirectories.default"))
}

fn edit_directory(kind: DirectoryKind, path: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let name = path
        .as_deref()
        .map(|path| {
            settings::read()
                .ok()
                .and_then(|config| {
                    kind.entries(&config.game)
                        .iter()
                        .find(|entry| same_path(&entry.path, path))
                        .map(|entry| entry.name.clone())
                })
                .unwrap_or_else(|| suggested_name(path))
        })
        .unwrap_or_default();
    let name = cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(SharedString::from(name), window, cx);
        input.set_placeholder(t!("GameDirectories.name"), cx);
        input
    });
    let directory = cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_placeholder(t!("GameDirectories.folder_path"), cx);
        input
    });
    cx.update_global(|state: &mut SettingsPageState, _| {
        state.directory_editor = Some(DirectoryEditor {
            kind,
            existing_path: path,
            name,
            directory,
        });
    });
}

pub(super) fn render_editor(
    colors: &ThemeColors,
    i18n: &I18n,
    editor: &DirectoryEditor,
) -> AnyElement {
    let kind = editor.kind;
    let existing = editor.existing_path.clone();
    let name = editor.name.clone();
    let directory = editor.directory.clone();
    let title = match (kind, existing.is_some()) {
        (_, true) => t!("GameDirectories.rename"),
        (DirectoryKind::Install, false) => t!("GameDirectories.add_install"),
        (DirectoryKind::Data, false) => t!("GameDirectories.add_data"),
    };
    let description = existing
        .as_ref()
        .map(|path| path.display().to_string().into())
        .unwrap_or_else(|| t!("GameDirectories.folder_description"));
    let fields = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .when(existing.is_none(), |view| {
            let picker_input = directory.clone();
            view.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).child(Input::new(&directory)))
                    .child(
                        secondary_button(
                            colors,
                            "game-directory-browse",
                            t!("DownloadPage.choose_install_location"),
                        )
                        .on_click(move |_, window, cx| {
                            if let Some(path) =
                                crate::utils::file_picker::pick_directory_path(window)
                            {
                                picker_input.update(cx, |input, cx| {
                                    input.set_value(path, window, cx)
                                });
                            }
                        }),
                    ),
            )
        })
        .child(Input::new(&editor.name));
    dialog::prompt_dialog(
        i18n,
        colors,
        title,
        description,
        fields,
        t!("common.save"),
        false,
        modal::DismissHandle::new(),
        Rc::new(|cx| {
            cx.update_global(|state: &mut SettingsPageState, _| state.directory_editor = None)
        }),
        move |_, _, cx| {
            let path = existing
                .clone()
                .unwrap_or_else(|| PathBuf::from(directory.read(cx).value().trim()));
            if !path.is_absolute() {
                toast::error(cx, t!("GameDirectories.absolute_path_required"));
                return;
            }
            let entered = name.read(cx).value();
            let name = if entered.trim().is_empty() && existing.is_none() {
                suggested_name(&path)
            } else {
                entered.trim().to_owned()
            };
            save_name(kind, &path, name, cx);
        },
    )
}

fn save_name(kind: DirectoryKind, path: &Path, name: String, cx: &mut App) {
    if name.is_empty() {
        toast::error(cx, t!("GameDirectories.name_required"));
        return;
    }
    let result = settings::update(|config| {
        let entries = kind.entries_mut(&mut config.game);
        if entries
            .iter()
            .any(|entry| !same_path(&entry.path, path) && entry.name.eq_ignore_ascii_case(&name))
        {
            return false;
        }
        if let Some(entry) = entries
            .iter_mut()
            .find(|entry| same_path(&entry.path, path))
        {
            entry.name = name;
        } else {
            entries.push(NamedGameDirectory {
                name,
                path: path.to_path_buf(),
            });
        }
        true
    });
    match result {
        Ok(true) => cx.update_global(|state: &mut SettingsPageState, _| {
            state.directory_editor = None;
            state.directory_revision = state.directory_revision.wrapping_add(1);
        }),
        Ok(false) => {
            toast::error(cx, t!("GameDirectories.name_duplicate"));
        }
        Err(error) => {
            toast::error(cx, error.to_string().into());
        }
    }
}

fn set_default(path: Option<PathBuf>, cx: &mut App) {
    change(move |config| config.install_directory = path, cx);
}

fn remove(kind: DirectoryKind, path: &Path, cx: &mut App) {
    change(
        |config| {
            kind.entries_mut(config)
                .retain(|entry| !same_path(&entry.path, path));
            if kind == DirectoryKind::Install
                && config
                    .install_directory
                    .as_deref()
                    .is_some_and(|default| same_path(default, path))
            {
                config.install_directory = None;
            }
        },
        cx,
    );
}

fn change(update: impl FnOnce(&mut GameConfig), cx: &mut App) {
    match settings::update(|config| update(&mut config.game)) {
        Ok(()) => cx.update_global(|state: &mut SettingsPageState, _| {
            state.directory_revision = state.directory_revision.wrapping_add(1);
        }),
        Err(error) => {
            toast::error(cx, error.to_string().into());
        }
    }
}
