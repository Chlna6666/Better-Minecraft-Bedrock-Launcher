use super::compatibility::VersionDisclosure;
use super::*;
use crate::core::curseforge::install::{CurseForgeInstallRequest, CurseForgeInstallTarget};
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::ui::components::{button::secondary_button, resource_install as ui, toast};
use crate::ui::hooks::local_versions::{
    build_type, dropdown_label, edition, enable_isolation, target_root_path,
};
use crate::ui::views::download::state::{CurseForgeFileEntry, CurseForgeInstallStage};

pub(super) fn render(
    c: &ThemeColors,
    i18n: &I18n,
    state: &DownloadPageState,
    selected_folder: Option<&SharedString>,
    versions: &LocalVersionsSnapshot,
    image_cache: Option<&Entity<BoundedImageCache>>,
    viewport: Size<Pixels>,
) -> AnyElement {
    let colors = c.system_actions();
    let c = &colors;
    let layout = ui::Layout::new(viewport);
    let loading = state.curseforge_install_stage == CurseForgeInstallStage::LoadingFiles;
    let selected = effective_file(state).filter(|_| !loading);
    let targets = selected.map_or_else(Vec::new, |file| matching_targets(file, versions));
    let wanted = state
        .curseforge_install_target_folder
        .as_ref()
        .or(selected_folder);
    let selected_target_idx = choose_target(&targets, wanted);
    let target = selected_target_idx.and_then(|index| targets.get(index).copied());
    let project = state.curseforge_install_mod.as_ref();
    let logo = match project
        .and_then(|entry| entry.logo_url.clone())
        .zip(image_cache)
    {
        Some((url, cache)) => {
            let colors = *c;
            crate::ui::components::curseforge_thumbnail::Thumbnail {
                cache: cache.clone(),
                url,
                edge: px(44.),
                placeholder: move || ui::placeholder(&colors).into_any_element(),
            }.into_any_element()
        },
        None => ui::placeholder(c).into_any_element(),
    };
    let summary = ui::summary(
        c,
        logo,
        project
            .map(|entry| entry.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| t!("CurseForge.resource")),
        if loading {
            Some(t!("CurseForgeInstall.loading_files"))
        } else {
            selected.map(metadata)
        },
    );

    let available = selected.is_some_and(downloadable);
    let content = if loading {
        layout.loading(c)
    } else if let Some(file) = selected {
        let width = layout.field_width;
        let file_choice = if state.curseforge_install_files.len() > 1 {
            file_dropdown(c, state, file, width).into_any_element()
        } else {
            ui::value("cf-install-file-label", file_release_label(file))
        };
        let destination = target.map(|target| {
            let field = if targets.len() > 1 {
                target_dropdown(c, i18n, &targets, selected_target_idx, width, file.id)
                    .into_any_element()
            } else {
                ui::value("cf-install-instance-label", instance_label(target, i18n))
            };
            (
                field,
                target_root_path(target).unwrap_or_else(|| t!("common.unknown")),
            )
        });
        let options = layout.options(
            c,
            file_choice,
            destination,
            VersionDisclosure::new(("cf-install-compatibility", file.id as usize), c, file, 2),
        );
        let issue = if !available {
            Some(t!("CurseForgeInstall.no_download_url"))
        } else {
            state
                .curseforge_install_error
                .as_ref()
                .map(|error| t!("CurseForgeInstall.error", error = error))
        };
        v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(8.))
            .children(issue.map(|message| message_line(c, message, true)))
            .child(options)
    } else {
        let error = state.curseforge_install_error.as_ref();
        let message = error.map_or_else(
            || t!("CurseForgeInstall.no_installable_files"),
            |error| t!("CurseForgeInstall.file_list_failed", error = error),
        );
        v_stack()
            .w_full()
            .min_w(px(0.))
            .pt(px(10.))
            .gap(px(12.))
            .items_start()
            .child(message_line(c, message, error.is_some()))
            .when_some(project, |body, project| {
                let project_id = project.id;
                body.child(
                    secondary_button(c, "cf-install-retry", t!("common.retry"))
                        .on_click(move |_, _, cx| retry_files(project_id, cx)),
                )
            })
    };

    let selected_id = selected.map(|file| file.id);
    let neutral = ui::action(
        c,
        "cf-package-download-only",
        t!("TopNav.download_only"),
        false,
        available,
    )
    .when(available, |button| {
        button.on_click(move |_, _, cx| enqueue_download_only(selected_id, cx))
    });
    let install_target = target.map(install_target).filter(|_| available);
    let action = ui::action(
        c,
        "cf-package-download-install",
        t!("CurseForgeInstall.download_and_install"),
        true,
        install_target.is_some(),
    )
    .when_some(install_target, |button, target| {
        button.on_click(move |_, _, cx| enqueue_install(selected_id, target.clone(), cx))
    });
    let dismiss = modal::DismissHandle::new();
    let close = dismiss.clone();
    let sheet = layout.shell(c, summary, content, neutral, action, move |cx| {
        close.dismiss(cx)
    });
    modal::dismissible_layer(
        sheet,
        c.backdrop,
        Rc::new(modals::close_install_modal),
        modal::DismissOptions::default().with_handle(dismiss),
    )
}

fn message_line(c: &ThemeColors, text: SharedString, error: bool) -> Div {
    div()
        .min_w(px(0.))
        .w_full()
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(if error { c.danger } else { c.text_secondary })
        .child(text)
}

fn retry_files(project_id: i32, cx: &mut App) {
    let state = cx.global::<DownloadPageState>();
    if !state.curseforge_install_open
        || !state.curseforge_install_files.is_empty()
        || state.curseforge_install_stage == CurseForgeInstallStage::LoadingFiles
    {
        return;
    }
    if let Some(project) = state
        .curseforge_install_mod
        .as_ref()
        .filter(|entry| entry.id == project_id)
    {
        modals::show_install_modal(
            project.clone(),
            state.curseforge_install_target_folder.clone(),
            cx,
        );
    }
}

fn downloadable(file: &CurseForgeFileEntry) -> bool {
    file.download_url
        .as_ref()
        .is_some_and(|url| !url.trim().is_empty())
}

fn metadata(file: &CurseForgeFileEntry) -> SharedString {
    let mut details = Vec::with_capacity(3);
    if let Some(ext) = std::path::Path::new(file.file_name.as_ref())
        .extension()
        .and_then(|s| s.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 12)
    {
        details.push(ext.to_ascii_uppercase());
    }
    details.push(format(file.file_length));
    if !file.file_date.trim().is_empty() {
        details.push(format_date_ymd(file.file_date.as_ref()).to_string());
    }
    details.join(" · ").into()
}

fn instance_label(target: &LaunchVersionEntry, i18n: &I18n) -> SharedString {
    let label = dropdown_label(target, i18n);
    if target.folder.is_empty() || target.folder.as_ref() == target.version.as_ref() {
        label
    } else {
        format!("{} · {label}", target.folder).into()
    }
}

fn effective_file(state: &DownloadPageState) -> Option<&CurseForgeFileEntry> {
    state
        .curseforge_install_selected_file_id
        .and_then(|id| {
            state
                .curseforge_install_files
                .iter()
                .find(|file| file.id == id)
        })
        .or_else(|| {
            state
                .curseforge_install_files
                .iter()
                .find(|file| downloadable(file))
        })
        .or_else(|| state.curseforge_install_files.first())
}

fn matching_targets<'a>(
    file: &CurseForgeFileEntry,
    versions: &'a LocalVersionsSnapshot,
) -> Vec<&'a LaunchVersionEntry> {
    let declares_version = file.game_versions.iter().any(|version| {
        version
            .trim_start()
            .starts_with(|ch: char| ch.is_ascii_digit())
    });
    versions
        .versions
        .iter()
        .filter(|version| !declares_version || modals::launch_version_supports_file(version, file))
        .collect()
}

fn choose_target(targets: &[&LaunchVersionEntry], wanted: Option<&SharedString>) -> Option<usize> {
    wanted
        .and_then(|folder| {
            targets
                .iter()
                .position(|version| version.folder.as_ref() == folder.as_ref())
        })
        .or_else(|| (!targets.is_empty()).then_some(0))
}

fn file_release_label(file: &CurseForgeFileEntry) -> SharedString {
    super::detail::file_release_hint(file)
        .map_or_else(|| file.display_name.clone(), SharedString::from)
}

fn file_dropdown(
    c: &ThemeColors,
    state: &DownloadPageState,
    selected: &CurseForgeFileEntry,
    width: Pixels,
) -> Dropdown {
    let files = &state.curseforge_install_files;
    let ids: Vec<_> = files.iter().map(|file| file.id).collect();
    let options = files
        .iter()
        .map(|file| DropdownOption {
            label: file_release_label(file),
            detail: Some(if downloadable(file) {
                metadata(file)
            } else {
                t!("CurseForgeInstall.no_download_url")
            }),
        })
        .collect();
    let current = ids
        .iter()
        .position(|id| *id == selected.id)
        .unwrap_or_default();
    Dropdown::new(
        "cf-install-file-version",
        c,
        width,
        file_release_label(selected),
        options,
        current,
        files.len() > 1,
        move |index, _, cx| {
            let Some(&id) = ids.get(index) else { return };
            cx.update_global(|state: &mut DownloadPageState, _| {
                if state.curseforge_install_open
                    && state
                        .curseforge_install_files
                        .iter()
                        .any(|file| file.id == id)
                {
                    state.curseforge_install_selected_file_id = Some(id);
                    state.curseforge_install_error = None;
                }
            });
        },
    )
    .with_height(px(36.))
    .align_menu_end()
    .with_menu_width_limit(px(360.))
}

fn target_dropdown(
    c: &ThemeColors,
    i18n: &I18n,
    targets: &[&LaunchVersionEntry],
    index: Option<usize>,
    width: Pixels,
    file_id: i32,
) -> Dropdown {
    let folders: Vec<SharedString> = targets
        .iter()
        .map(|version| version.folder.to_string().into())
        .collect();
    let options: Vec<_> = targets
        .iter()
        .map(|version| DropdownOption::from(instance_label(version, i18n)))
        .collect();
    let label = index
        .and_then(|index| options.get(index))
        .map(|option| option.label.clone())
        .unwrap_or_else(|| t!("CurseForgeInstall.no_versions"));
    Dropdown::new(
        "cf-install-target",
        c,
        width,
        label,
        options,
        index.unwrap_or_default(),
        !targets.is_empty(),
        move |index, _, cx| {
            let Some(folder) = folders.get(index).cloned() else {
                return;
            };
            cx.update_global(|state: &mut DownloadPageState, _| {
                if state.curseforge_install_open
                    && effective_file(state).is_some_and(|file| file.id == file_id)
                {
                    state.curseforge_install_target_folder = Some(folder);
                    state.curseforge_install_error = None;
                }
            });
        },
    )
    .with_height(px(36.))
    .align_menu_end()
    .with_menu_width_limit(px(340.))
}

fn install_target(version: &LaunchVersionEntry) -> CurseForgeInstallTarget {
    CurseForgeInstallTarget {
        build_type: build_type(version),
        edition: edition(version),
        version_name: version.folder.to_string(),
        enable_isolation: enable_isolation(version),
        user_id: None,
        allow_shared_fallback: false,
    }
}

fn current_package(expected: Option<i32>, cx: &App) -> Option<(String, String, String)> {
    let state = cx.global::<DownloadPageState>();
    let file = effective_file(state)?;
    if !state.curseforge_install_open
        || !downloadable(file)
        || expected != Some(file.id)
        || state.curseforge_install_stage == CurseForgeInstallStage::LoadingFiles
    {
        return None;
    }
    let project = state.curseforge_install_mod.as_ref()?;
    Some((
        project.name.to_string(),
        file.download_url.as_ref()?.to_string(),
        file.file_name.to_string(),
    ))
}

fn set_error(cx: &mut App, error: String) {
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.curseforge_install_stage = CurseForgeInstallStage::Error;
        state.curseforge_install_error = Some(error.into());
    });
}

fn enqueue_download_only(expected: Option<i32>, cx: &mut App) {
    let Some((_, url, file_name)) = current_package(expected, cx) else {
        return;
    };
    match crate::core::curseforge::export::start_managed(url, &file_name) {
        Ok(()) => {
            modals::close_install_modal(cx);
            toast::success(cx, t!("CurseForge.export_queued"));
        }
        Err(error) => set_error(cx, error),
    }
}

fn enqueue_install(expected: Option<i32>, target: CurseForgeInstallTarget, cx: &mut App) {
    let Some((project_name, download_url, file_name)) = current_package(expected, cx) else {
        return;
    };
    let task_id = match crate::core::curseforge::install::start_install(CurseForgeInstallRequest {
        project_name,
        file_name,
        download_url,
        target,
    }) {
        Ok(id) => id,
        Err(error) => {
            set_error(cx, error);
            return;
        }
    };
    modals::close_install_modal(cx);
    let wait = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::task_manager::wait_for_task(&task_id)
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let result = wait.await?;
        cx.update(|cx| match result.status.as_ref() {
            "completed" => {
                toast::success(cx, t!("CurseForgeInstall.done"));
            }
            "cancelled" => {
                toast::push(cx, t!("CurseForge.install_cancelled"));
            }
            "error" => {
                toast::error(
                    cx,
                    result
                        .message
                        .as_ref()
                        .map(|message| SharedString::from(message.to_string()))
                        .unwrap_or_else(|| t!("CurseForgeInstall.invalid_package")),
                );
            }
            _ => {}
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}
