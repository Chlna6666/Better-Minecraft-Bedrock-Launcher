use crate::core::native_mods::{NativeModEntry, NativeModInstallRequest};
use crate::ui::components::button::{ghost_button, primary_button};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::tabs::{TabItem, Tabs};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::state::local_versions::LocalVersionsState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::DownloadPageState;
use gpui::*;

pub(super) mod versions;

pub(super) struct Project {
    pub(super) entry: NativeModEntry,
    pub(super) files_open: bool,
}

pub(super) fn project_open(state: &DownloadPageState) -> bool {
    state.tab == super::state::DownloadTab::Mod
        && state.levilauncher_selected_loader == "native"
        && state.native_mod_project.is_some()
}

pub(super) fn close_project(cx: &mut App) -> bool {
    if !project_open(cx.global::<DownloadPageState>()) {
        return false;
    }
    cx.update_global(|state: &mut DownloadPageState, _| state.release_native_mod_state());
    true
}

fn open_project(entry: NativeModEntry, cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.native_mod_project = Some(Project { entry, files_open: false });
    });
}

pub(super) fn render_project(
    c: &ThemeColors, state: &DownloadPageState, window: &mut Window,
) -> Option<AnyElement> {
    if !project_open(state) { return None; }
    let project = state.native_mod_project.as_ref()?;
    let entry = &project.entry;
    let id = entry.id.clone();
    let back = ghost_button(c, "native-project-back", "")
        .debug_selector(|| "native-project-back".to_string())
        .child(themed_icon(lucide_gpui::icon!(arrow_left), 17., c.text_primary))
        .child(t!("CurseForge.back_to_list"))
        .on_click(|_, _, cx| { close_project(cx); });
    let compact = window.viewport_size().width <= px(760.);
    let lead = super::mods::project_lead(
        c, compact,
        div().size(px(if compact { 48. } else { 58. })).flex_none()
            .child(super::catalog::logo(c, lucide_gpui::icon!(puzzle))),
        &entry.name, &entry.author,
    )
        .when(!entry.files.is_empty(), |row| {
            let entry = entry.clone();
            row.child(primary_button(&c.system_actions(), "native-project-install", t!("common.install"))
                .rounded_full().on_click(move |_, _, cx| open_modal(entry.clone(), None, cx)))
        });
    let tabs = [
        ("overview", t!("CurseForge.project_overview"), false),
        ("files", t!("CurseForge.files"), true),
    ].into_iter().map(|(key, label, files)| {
        let id = id.clone();
        TabItem::new(key, label, project.files_open == files, move |_, cx| {
            cx.update_global(|state: &mut DownloadPageState, _| {
                if let Some(project) = state.native_mod_project.as_mut()
                    && project.entry.id == id && project.files_open != files
                {
                    project.files_open = files;
                }
            });
        })
    }).collect::<Vec<_>>();
    let content = if project.files_open {
        let mut files = v_stack().min_w(px(0.)).w_full().gap(px(6.));
        if entry.files.is_empty() {
            files = files.child(div().text_color(c.text_secondary).child(t!("NativeMods.no_file")));
        }
        for (index, (name, file)) in entry.files.iter().enumerate() {
            let entry = entry.clone();
            let selection = name.clone();
            files = files.child(h_stack().w_full().min_w(px(0.)).items_center().gap(px(12.))
                .min_h(px(56.)).py(px(6.)).border_b_1().border_color(c.border)
                .child(themed_icon(lucide_gpui::icon!(package), 20., c.text_secondary))
                .child(v_stack().flex_1().min_w(px(0.)).gap(px(3.))
                    .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                    .when(!file.file_type.is_empty(), |row| row.child(div().text_size(px(12.))
                        .text_color(c.text_secondary).truncate().child(file.file_type.clone()))))
                .child(super::catalog::install(c, ("native-project-file-install", index))
                    .on_click(move |_, _, cx| open_modal(entry.clone(), Some(selection.clone()), cx))));
        }
        files
    } else {
        v_stack().w_full().min_w(px(0.)).pt(px(6.)).gap(px(14.))
            .child(div().text_size(px(15.)).line_height(px(22.)).text_color(c.text_primary)
                .child(if entry.description.trim().is_empty() {
                    t!("NativeMods.no_description").to_string()
                } else { entry.description.clone() }))
            .children(crate::ui::components::plugin_tags::render(c, &entry.tags))
            .when(!entry.repository.is_empty(), |content| content.child(div()
                .text_size(px(13.)).text_color(c.text_secondary).child(entry.repository.clone())))
    };
    let entrance = crate::ui::animation::section_entrance(
        window, "native-project-section", usize::from(project.files_open),
        crate::ui::animation::SectionMotion {
            travel: 6., from_opacity: 0.84, duration: std::time::Duration::from_millis(175),
        },
    );
    Some(v_stack().size_full().min_h(px(0.)).min_w(px(0.)).gap(px(10.)).pt(px(6.))
        .debug_selector(|| "native-project".to_string())
        .child(h_stack().flex_none().items_center().child(back)).child(lead)
        .child(Tabs::new("native-project-tabs", &c.system_actions(), tabs).section_tabs().height(px(39.)))
        .child(entrance(div().id(("native-project-content", usize::from(project.files_open)))
            .relative().flex_1().min_h(px(0.)).min_w(px(0.))
            .overflow_y_scrollbar().child(content).into_any_element()))
        .into_any_element())
}


pub(super) fn row(mode: super::state::ResourceViewMode, compact: bool, c: &ThemeColors, entry: &NativeModEntry, index: usize) -> Stateful<Div> {
    let open = |id: String, install| {
        move |cx: &mut App| {
            if let Some(entry) = cx
                .global::<DownloadPageState>()
                .native_mods
                .get(index)
                .filter(|e| e.id == id)
                .cloned()
            {
                if install { open_modal(entry, None, cx); }
                else { open_project(entry, cx); }
            }
        }
    };
    let details = open(entry.id.clone(), false);
    let install = open(entry.id.clone(), true);
    let icon = super::catalog::logo(c, lucide_gpui::icon!(puzzle));
    let action = super::catalog::install(c, ("native-install", index)).on_click(move |_, _, cx| {
        cx.stop_propagation();
        install(cx);
    });
    let summary = if entry.description.trim().is_empty() {
        t!("NativeMods.no_description")
    } else {
        super::common::sanitize_single_line(&entry.description).into()
    };
    // No game-version or popularity data in the native index. Show what is
    // actually available without expanding the file list or fetching releases.
    let kind: SharedString = if entry.files.is_empty() {
        t!("NativeMods.no_file")
    } else if entry.files.values().all(|file| file.file_type == "delay.dll") {
        t!("AssetManager.mod_type_hot_inject")
    } else if entry.files.values().all(|file| file.file_type == "native.dll") {
        "BLoader".into()
    } else {
        t!("Catalog.native")
    };
    let hint = if entry.author.trim().is_empty() {
        kind
    } else {
        format!("{kind} · {}", entry.author.trim()).into()
    };
    let files = super::mods::mod_metric(c, lucide_gpui::icon!(files), entry.files.len() as u64);
    if mode == super::state::ResourceViewMode::List {
        super::mods::discovery_row(c, ("native-mod", index), compact, icon, entry.name.clone().into(),
            hint, summary, files, action)
    } else {
        let meta = super::mods::mod_grid_meta(hint, files);
        super::catalog::item_for(mode, c, ("native-mod", index), icon, entry.name.clone().into(),
            summary, meta, action)
    }
    .on_click(move |_, _, cx| details(cx))
}

fn open_modal(entry: NativeModEntry, file: Option<String>, cx: &mut App) {
    let first_file = file.filter(|file| entry.files.contains_key(file))
        .or_else(|| entry.files.keys().next().cloned()).unwrap_or_default();
    let target = install_targets(cx).first().cloned();
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.native_mod_versions.clear();
        state.native_mod_modal_open = true;
        state.native_mod_selected = Some(entry);
        state.native_mod_selected_file = SharedString::from(first_file);
        state.native_mod_target_path = target.as_ref().map(|(path, _, _)| path.clone());
        state.native_mod_target_version =
            target.map_or_else(|| SharedString::from(""), |(_, version, _)| version);
        state.native_mod_install_busy = false;
        state.native_mod_install_error = None;
    });
    versions::load(cx);
}

fn install_targets(cx: &App) -> Vec<(SharedString, SharedString, SharedString)> {
    cx.read_global(|state: &LocalVersionsState, _| {
        state
            .versions
            .iter()
            .map(|version| {
                let folder = version.folder.to_string();
                let game_version = version.version.to_string();
                let label = if folder.is_empty() {
                    game_version.clone()
                } else if game_version.is_empty() {
                    folder.clone()
                } else {
                    format!("{folder} ({game_version})")
                };
                (
                    SharedString::from(version.path.to_string()),
                    SharedString::from(game_version),
                    SharedString::from(label),
                )
            })
            .collect()
    })
}

pub(super) fn dismiss_modal(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.release_native_mod_install();
    });
}

pub(super) fn render_detail_modal_content(
    colors: &ThemeColors,
    cx: &App,
    entry: &NativeModEntry,
    viewport: Size<Pixels>,
    handle: crate::ui::components::modal::DismissHandle,
) -> Div {
    use super::mod_install_dialog as ui;
    let layout = ui::Layout::new(viewport);
    let (selected_file, target_path, install_busy, install_error) =
        cx.read_global(|state: &DownloadPageState, _| {
            (
                state.native_mod_selected_file.clone(),
                state.native_mod_target_path.clone(),
                state.native_mod_install_busy,
                state.native_mod_install_error.clone(),
            )
        });
    let targets = install_targets(cx);
    let selected_target_index = target_path
        .as_ref()
        .and_then(|path| {
            targets
                .iter()
                .position(|(candidate, _, _)| candidate == path)
        })
        .unwrap_or(usize::MAX);
    let target_label = targets
        .get(selected_target_index)
        .map(|(_, _, label)| label.clone())
        .unwrap_or_else(|| if targets.is_empty() { t!("ManagePage.no_versions") } else { t!("NativeMods.no_game_version") });
    let target_options = targets
        .iter()
        .map(|(_, _, label)| DropdownOption::from(label.clone()))
        .collect::<Vec<_>>();
    let targets_for_dropdown = targets.clone();
    let target_select = Dropdown::new(
        "native-mod-target-dropdown",
        colors,
        layout.field,
        target_label.clone(),
        target_options,
        selected_target_index,
        !install_busy && !targets.is_empty(),
        move |index, _, cx| {
            if let Some((path, version, _)) = targets_for_dropdown.get(index) {
                cx.update_global(|state: &mut DownloadPageState, _| {
                    state.native_mod_target_path = Some(path.clone());
                    state.native_mod_target_version = version.clone();
                    state.native_mod_install_error = None;
                });
            }
        },
    )
    .with_height(px(35.))
    .rounded(px(crate::ui::theme::tokens::radius::SM));
    let target_is_available = targets.get(selected_target_index).is_some();
    let target_select = layout.choice(
        (targets.is_empty() || (targets.len() == 1 && target_is_available)).then_some(target_label),
        target_select,
    );

    let files = entry.files.keys().cloned().collect::<Vec<_>>();
    let file_index = files
        .iter()
        .position(|file| file == &selected_file)
        .unwrap_or(0);
    let file_label = files
        .get(file_index)
        .cloned()
        .unwrap_or_else(|| t!("NativeMods.no_file").to_string());
    let file_options = files
        .iter()
        .cloned()
        .map(SharedString::from)
        .map(DropdownOption::from)
        .collect::<Vec<_>>();
    let files_for_dropdown = files.clone();
    let file_select = Dropdown::new(
        "native-mod-file-dropdown",
        colors,
        layout.field,
        SharedString::from(file_label.clone()),
        file_options,
        file_index,
        !install_busy && !files.is_empty(),
        move |index, _, cx| {
            if let Some(file) = files_for_dropdown.get(index) {
                cx.update_global(|state: &mut DownloadPageState, _| {
                    state.native_mod_selected_file = SharedString::from(file.clone());
                    if let Some(entry) = &state.native_mod_selected {
                        state.native_mod_versions.select_file(entry, file);
                    }
                    state.native_mod_install_error = None;
                });
            }
        },
    )
    .with_height(px(35.))
    .rounded(px(crate::ui::theme::tokens::radius::SM));
    let file_select = layout.choice((files.len() <= 1).then(|| file_label.into()), file_select);

    let version_is_available = entry.files.get(selected_file.as_ref()).is_some_and(|file| {
        !file.url.contains("{{tag}}")
            || cx
                .global::<DownloadPageState>()
                .native_mod_versions
                .selected_tag(entry, &selected_file)
                .is_some()
    });
    let can_install = !install_busy && target_is_available && version_is_available;
    let entry_for_install = entry.clone();
    let selected_file_for_install = selected_file.to_string();
    let header = layout.header(
        colors,
        center().size(px(42.)).flex_none().rounded(px(12.)).bg(colors.accent_wash)
            .child(themed_icon(lucide_gpui::icon!(puzzle), 20., colors.accent_text)),
        &entry.name, t!("Catalog.native"), &entry.repository,
    );
    let options = ui::form(colors)
        .child(ui::row(colors, t!("CurseForgeInstall.target_instance"), target_select, false))
        .child(ui::row(colors, t!("NativeMods.select_file"), file_select, true))
        .children(versions::render(colors, cx, entry, layout));
    let destination = match targets.get(selected_target_index) {
        Some((path, _, _)) => ui::path(colors, path.clone()),
        None if targets.is_empty() => ui::note(colors, t!("ManagePage.no_versions_hint"), false),
        None => ui::note(colors, t!("NativeMods.no_game_version"), true),
    };
    let body = ui::body().child(options).child(destination)
        .children(install_error.map(|error| ui::note(colors, error, true)));
    let label = if install_busy { t!("NativeMods.installing") } else { t!("DownloadPage.download_install_mod") };
    let action = primary_button(&colors.system_actions(), "native-mod-modal-install", label)
        .h(px(34.)).min_w(px(76.)).tab_stop(can_install)
        .when(!can_install, |button| button.opacity(0.45).cursor_default())
        .when(can_install, |button| button.on_click(move |_, _, cx| {
            start_install(cx, entry_for_install.clone(), selected_file_for_install.clone());
        }));
    layout.shell(colors, handle, header, body, None, action)
}

fn start_install(cx: &mut App, entry: NativeModEntry, file_name: String) {
    let state = cx.global::<DownloadPageState>();
    if state.native_mod_install_busy {
        return;
    }
    let release_tag = state.native_mod_versions.selected_tag(&entry, &file_name);
    if entry
        .files
        .get(&file_name)
        .is_none_or(|file| file.url.contains("{{tag}}") && release_tag.is_none())
    {
        return;
    }
    let target =
        cx.read_global(|state: &DownloadPageState, _| state.native_mod_target_path.clone());
    let Some(game_directory) = target else {
        cx.update_global(|state: &mut DownloadPageState, _| {
            state.native_mod_install_error = Some(t!("NativeMods.no_game_version"));
        });
        return;
    };
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.native_mod_install_busy = true;
        state.native_mod_install_error = None;
    });
    let request = NativeModInstallRequest {
        game_directory: std::path::PathBuf::from(game_directory.as_ref()),
        mod_entry: entry,
        file_name,
        release_tag,
    };
    match crate::core::native_mods::start_install(request) {
        Ok(_) => dismiss_modal(cx),
        Err(error) => {
            cx.update_global(|state: &mut DownloadPageState, _| {
                state.native_mod_install_busy = false;
                state.native_mod_install_error = Some(SharedString::from(error));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn closing_install_preserves_project_and_list_context() {
        let mut state = DownloadPageState::default();
        state.tab = super::super::state::DownloadTab::Mod;
        state.levilauncher_selected_loader = "native".into();
        state.search_query = "render".into();
        state.levilauncher_page_index = 2;
        state.native_mod_project = Some(Project {
            entry: NativeModEntry {
                id: "example".into(), name: "Example".into(), description: String::new(),
                repository: String::new(), author: String::new(), tags: Vec::new(),
                files: Default::default(),
            },
            files_open: true,
        });
        state.native_mod_modal_open = true;
        state.release_native_mod_install();
        assert!(!state.native_mod_modal_open);
        assert!(project_open(&state));
        assert!(state.native_mod_project.as_ref().unwrap().files_open);
        state.release_native_mod_state();
        assert!(!project_open(&state));
        assert_eq!(state.search_query.as_ref(), "render");
        assert_eq!(state.levilauncher_page_index, 2);
    }
}
