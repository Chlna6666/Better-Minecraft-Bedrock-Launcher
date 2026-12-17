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
use crate::ui::components::tooltip::Tooltip;
use crate::ui::components::{dialog, modal, scroll::ScrollableElement as _, toast};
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
    let entries = super::overview::surface(colors)
        .child(section(colors, &config, DirectoryKind::Install))
        .when(cfg!(windows), |view| {
            view.child(section(colors, &config, DirectoryKind::Data))
        });
    super::overview::group(t!("Settings.directories"), entries)
}

pub(super) fn storage_library_row(colors: &ThemeColors) -> Div {
    let count = settings::read()
        .map(|config| DirectoryKind::Install.entries(&config.game).len())
        .unwrap_or(0);
    super::rows::form_row(colors)
        .border_t(px(0.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(t!("Storage.version_libraries")),
        )
        .child(
            ghost_button(
                &colors.system_actions(),
                "storage-version-libraries",
                t!("Storage.version_library_count", count = count),
            )
            .on_click(|event, _, cx| {
                if event.standard_click() {
                    cx.update_global(|s: &mut SettingsPageState, _| {
                        s.storage_directories_open = true
                    });
                }
            }),
        )
}

pub(super) fn render_storage_library(colors: &ThemeColors) -> AnyElement {
    let handle = modal::DismissHandle::new();
    let close = handle.clone();
    let done = handle.clone();
    let config = settings::read()
        .map(|config| config.game)
        .unwrap_or_default();
    let list = DirectoryKind::Install.entries(&config);
    let close_state = Rc::new(|cx: &mut App| {
        cx.update_global(|s: &mut SettingsPageState, _| s.storage_directories_open = false);
    });
    let body = v_stack()
        .id("storage-library-dirs-body")
        .min_h(px(0.))
        .flex_shrink()
        .overflow_y_scrollbar()
        .px(px(24.))
        .pb(px(18.))
        .when(list.is_empty(), |body| {
            body.child(
                div()
                    .py(px(24.))
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(t!("GameDirectories.install_empty")),
            )
        })
        .children(list.iter().enumerate().map(|(index, entry)| {
            let preferred = config
                .install_directory
                .as_deref()
                .is_some_and(|path| same_path(path, &entry.path));
            directory_row(colors, DirectoryKind::Install, index, entry, preferred)
        }));
    let system = colors.system_actions();
    let card = dialog::container(colors, px(472.))
        .child(dialog::title_bar(
            colors,
            t!("Storage.version_libraries"),
            move |cx| close.dismiss(cx),
        ))
        .child(body)
        .child(dialog::actions(
            colors,
            secondary_button(&system, "storage-library-close", t!("common.close"))
                .h(px(34.))
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        done.dismiss(cx);
                    }
                }),
            crate::ui::components::button::primary_button(
                &system,
                "storage-library-add",
                t!("GameDirectories.add"),
            )
            .h(px(34.))
            .child(crate::ui::components::icon::themed_icon(
                lucide_gpui::icon!(plus),
                14.,
                rgb(0xffffff).into(),
            ))
            .on_click(|event, window, cx| {
                if event.standard_click() {
                    edit_directory(DirectoryKind::Install, None, window, cx);
                }
            }),
        ));
    modal::dismissible_layer(
        card,
        colors.backdrop,
        close_state,
        modal::DismissOptions::default().with_handle(handle),
    )
}

fn section(colors: &ThemeColors, config: &GameConfig, kind: DirectoryKind) -> Div {
    let mut section = v_stack().w_full().child(
        directory_action(colors, kind).when(kind == DirectoryKind::Install, |first| {
            first.border_t(px(0.))
        }),
    );
    let entries = kind.entries(config);
    if entries.is_empty() {
        let hint = if kind == DirectoryKind::Install {
            t!("GameDirectories.install_empty")
        } else {
            t!("GameDirectories.data_empty")
        };
        section = section.child(
            div()
                .px(px(19.))
                .pb(px(12.))
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(colors.text_secondary)
                .child(hint),
        );
    }
    for (index, entry) in entries.iter().enumerate() {
        let is_default = kind == DirectoryKind::Install
            && config
                .install_directory
                .as_deref()
                .is_some_and(|path| same_path(path, &entry.path));
        section = section.child(directory_row(colors, kind, index, entry, is_default));
    }
    section
}

fn directory_action(colors: &ThemeColors, kind: DirectoryKind) -> Div {
    let (title, add_id) = match kind {
        DirectoryKind::Install => (t!("GameDirectories.install"), "add-install-directory"),
        DirectoryKind::Data => (t!("GameDirectories.data"), "add-game-data-directory"),
    };
    super::rows::form_row(colors)
        .child(div().flex_1().min_w(px(0.)).child(title))
        .child(
            secondary_button(colors, add_id, t!("GameDirectories.add"))
                .flex_none()
                .h(px(32.))
                .when(kind == DirectoryKind::Install, |button| {
                    button.relative().child(crate::ui::onboarding::targets::observe(
                        crate::ui::onboarding::targets::Target::InstallDirectoryAdd,
                    ))
                })
                .on_click(move |_, window, cx| edit_directory(kind, None, window, cx)),
        )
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
    super::rows::form_row(colors)
        .min_h(px(56.))
        .py(px(8.))
        .child(directory_text(
            colors,
            id("path"),
            entry.name.clone().into(),
            &entry.path,
            is_default,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap(px(4.))
                .when(kind == DirectoryKind::Install && !is_default, |view| {
                    view.child(
                        ghost_button(colors, id("default"), t!("GameDirectories.set_default"))
                            .h(px(32.))
                            .on_click(move |_, _, cx| set_default(default_path.clone(), cx)),
                    )
                })
                .child(
                    ghost_button(colors, id("rename"), t!("GameDirectories.rename"))
                        .h(px(32.))
                        .on_click(move |_, window, cx| {
                            edit_directory(kind, Some(edit_path.clone()), window, cx)
                        }),
                )
                .child(
                    ghost_button(colors, id("remove"), t!("GameDirectories.remove"))
                        .h(px(32.))
                        .on_click(move |_, _, cx| remove(kind, &remove_path, cx)),
                ),
        )
}

fn directory_text(
    colors: &ThemeColors,
    path_id: SharedString,
    name: SharedString,
    path: &Path,
    is_default: bool,
) -> Div {
    let path: SharedString = path.display().to_string().into();
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            h_stack()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name),
                )
                .when(is_default, |view| view.child(default_label(colors))),
        )
        .child(
            Tooltip::new(path.clone()).attach(
                div()
                    .id(path_id)
                    .truncate()
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(path),
            ),
        )
}

fn default_label(colors: &ThemeColors) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(4.))
        .bg(Hsla {
            a: 0.16,
            ..colors.accent
        })
        .text_size(px(11.))
        .text_color(colors.text_primary)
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
                                picker_input
                                    .update(cx, |input, cx| input.set_value(path, window, cx));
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

fn set_default(path: PathBuf, cx: &mut App) {
    change(move |config| config.install_directory = Some(path), cx);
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
