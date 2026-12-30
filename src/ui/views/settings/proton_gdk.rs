mod presentation;
mod updates;

use crate::ui::components::toast;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{
    ProtonGdkRunnerEntry, ProtonGdkUpdateStatus, SettingsPageState,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::sync::Arc;

struct ProtonGdkRuntimeSnapshot {
    runners: Arc<[ProtonGdkRunnerEntry]>,
    selected_runner: SharedString,
    source: SharedString,
    is_ready: bool,
    components: Arc<[crate::core::linux_runtime::RuntimeComponent]>,
}

fn load_runtime_snapshot() -> ProtonGdkRuntimeSnapshot {
    let config = crate::config::settings::read().unwrap_or_default();
    let mut runners = crate::core::linux_runtime::installed_proton_gdk_runners();
    let configured_path = std::path::PathBuf::from(&config.launcher.proton_gdk_runner);
    if configured_path.is_file()
        && !runners
            .iter()
            .any(|runner| runner.executable() == configured_path)
    {
        runners.push(crate::core::linux_runtime::installed_proton_gdk_runner(
            configured_path,
        ));
    }

    let check = crate::core::linux_runtime::check_linux_runtime();
    // Keep displaying the selected runner even if a dependency is missing.
    let resolved_runner = crate::core::linux_runtime::resolve_proton_runner().ok();
    let selected_runner = if config.launcher.proton_gdk_runner.trim().is_empty() {
        resolved_runner
            .as_ref()
            .map(|runner| runner.executable.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        config.launcher.proton_gdk_runner.clone()
    };
    let entries = runners
        .into_iter()
        .map(|runner| ProtonGdkRunnerEntry {
            executable: runner.executable().to_path_buf(),
            display_name: SharedString::from(runner.display_name().to_string()),
            source_summary: SharedString::from(format!(
                "{} · {} · {}",
                runner.source_label(),
                runner.identity_label(),
                runner.login_capability()
            )),
            release_tag: runner
                .release_tag()
                .map(|tag| SharedString::from(tag.to_string())),
            asset_count: runner.bundle_asset_count(),
        })
        .collect::<Vec<_>>();

    ProtonGdkRuntimeSnapshot {
        runners: Arc::from(entries),
        selected_runner: SharedString::from(selected_runner),
        source: SharedString::from(config.launcher.proton_gdk_source),
        is_ready: check.is_ready(),
        components: Arc::from(check.components),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SnapshotRequest {
    Ensure,
    Refresh,
}

fn start_runner_snapshot(request: SnapshotRequest, cx: &mut App) {
    let request_id = cx.update_global(|state: &mut SettingsPageState, _cx| {
        if request == SnapshotRequest::Ensure
            && (state.proton_gdk_runners_loading || state.proton_gdk_runners_loaded)
        {
            return None;
        }
        state.proton_gdk_runners_request_id = state.proton_gdk_runners_request_id.wrapping_add(1);
        state.proton_gdk_runners_loading = true;
        if request == SnapshotRequest::Refresh {
            state.proton_gdk_runners_loaded = false;
        }
        Some(state.proton_gdk_runners_request_id)
    });
    let Some(request_id) = request_id else {
        return;
    };

    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(load_runtime_snapshot).await;
        cx.update_global(|state: &mut SettingsPageState, _cx| {
            if state.proton_gdk_runners_request_id != request_id {
                return;
            }
            state.proton_gdk_runners_loading = false;
            state.proton_gdk_runners_loaded = true;
            match result {
                Ok(snapshot) => {
                    if state.proton_gdk_selected_runner != snapshot.selected_runner
                        || state.proton_gdk_source != snapshot.source
                    {
                        state.proton_gdk_update_loading = false;
                        state.proton_gdk_update = None;
                        state.proton_gdk_update_request_id =
                            state.proton_gdk_update_request_id.wrapping_add(1);
                    }
                    state.proton_gdk_runners = snapshot.runners;
                    state.proton_gdk_selected_runner = snapshot.selected_runner;
                    state.proton_gdk_source = snapshot.source;
                    state.proton_gdk_is_ready = snapshot.is_ready;
                    state.proton_gdk_components = snapshot.components;
                }
                Err(error) => {
                    tracing::warn!(%error, "Proton-GDK runner snapshot failed");
                    state.proton_gdk_runners = Arc::from(Vec::<ProtonGdkRunnerEntry>::new());
                    state.proton_gdk_selected_runner = SharedString::from("");
                    state.proton_gdk_is_ready = false;
                    state.proton_gdk_components = Arc::from([]);
                }
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}

pub(super) fn ensure_runner_snapshot(cx: &mut App) {
    start_runner_snapshot(SnapshotRequest::Ensure, cx);
}

fn refresh_runner_snapshot(cx: &mut App) {
    start_runner_snapshot(SnapshotRequest::Refresh, cx);
}

fn check_source_update(cx: &mut App) {
    let request = cx.update_global(|state: &mut SettingsPageState, _cx| {
        if state.proton_gdk_update_loading {
            return None;
        }
        state.proton_gdk_update_loading = true;
        state.proton_gdk_update = None;
        state.proton_gdk_update_request_id = state.proton_gdk_update_request_id.wrapping_add(1);
        let source = crate::core::linux_runtime::ProtonGdkSource::from_config(
            state.proton_gdk_source.as_ref(),
        );
        Some((
            state.proton_gdk_update_request_id,
            source,
            state.proton_gdk_selected_runner.to_string(),
        ))
    });
    let Some((request_id, source, runner_path)) = request else {
        return;
    };
    let selected_runner = runner_path.clone();
    let check = gpui_tokio::Tokio::spawn_result(cx, async move {
        anyhow::Ok(updates::check(source, runner_path).await)
    });
    cx.spawn(async move |cx| {
        let update = check.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "Proton-GDK update check failed");
            super::state::ProtonGdkUpdateResult {
                source: source.config_value().to_owned(),
                runner_path: selected_runner,
                installed: None,
                latest: None,
                status: ProtonGdkUpdateStatus::Unknown,
            }
        });
        cx.update_global(|state: &mut SettingsPageState, _cx| {
            if state.proton_gdk_update_request_id != request_id {
                return;
            }
            state.proton_gdk_update_loading = false;
            if state.proton_gdk_selected_runner.as_ref() == update.runner_path
                && state.proton_gdk_source.as_ref() == update.source
            {
                state.proton_gdk_update = Some(update);
            }
        })?;
        anyhow::Ok(())
    })
    .detach_logged(cx);
}

pub(super) fn render(c: &ThemeColors, _i18n: &I18n, state: &SettingsPageState) -> Div {
    use super::common::card_text;
    use super::overview::{group, group_stack, surface};
    use super::rows::form_row_with_divider;
    use crate::ui::components::{button::command, tooltip::Tooltip};

    let source =
        crate::core::linux_runtime::ProtonGdkSource::from_config(state.proton_gdk_source.as_ref());
    let busy = state.proton_gdk_runners_loading && !state.proton_gdk_runners_loaded;

    // Match the launcher settings page: sections own the same form and list
    // surface, rather than embedding independent banners or command headers.
    let state_title = if busy {
        t!("Settings.proton_gdk.loading")
    } else if state.proton_gdk_is_ready {
        t!("Settings.proton_gdk.ready")
    } else {
        t!("Settings.proton_gdk.not_ready")
    };
    let state_hint = if busy {
        state_title.clone()
    } else if state.proton_gdk_is_ready {
        t!("Settings.proton_gdk.ready_description")
    } else {
        t!("Settings.proton_gdk.not_ready_description")
    };

    let versions = &state.proton_gdk_runners;
    let selected = &state.proton_gdk_selected_runner;
    let update = state.proton_gdk_update.as_ref().filter(|update| {
        update.source == source.config_value() && update.runner_path == selected.as_ref()
    });
    let update_status = if state.proton_gdk_update_loading {
        t!("LinuxRuntime.update_checking")
    } else {
        match update.map(|u| u.status) {
            Some(ProtonGdkUpdateStatus::Current) => t!("LinuxRuntime.update_current"),
            Some(ProtonGdkUpdateStatus::Available) => t!("LinuxRuntime.update_available"),
            Some(ProtonGdkUpdateStatus::InstalledLater) => {
                t!("LinuxRuntime.update_installed_later")
            }
            Some(ProtonGdkUpdateStatus::NotInstalled) => t!("LinuxRuntime.update_not_installed"),
            Some(ProtonGdkUpdateStatus::Unknown) => t!("LinuxRuntime.update_unknown"),
            None => t!("LinuxRuntime.update_check_hint"),
        }
    };
    let roundmc = source == crate::core::linux_runtime::ProtonGdkSource::RoundMcDev;
    let can_update = !roundmc
        && update.is_some_and(|u| {
            matches!(
                u.status,
                ProtonGdkUpdateStatus::Available | ProtonGdkUpdateStatus::NotInstalled
            )
        });
    let release_url = format!("https://github.com/{}/releases/latest", source.repository());
    let versions_surface = surface(c)
        .child(
            form_row_with_divider(c, false)
                .child(card_text(
                    c,
                    t!("Settings.proton_gdk.version_management"),
                    t!("Settings.proton_gdk.use_selected_description"),
                ))
                .child(
                    h_stack()
                        .min_w(px(0.))
                        .flex_wrap()
                        .justify_end()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            command(c, "runtime-register", false)
                                .child(t!("Settings.proton_gdk.register_local"))
                                .on_click(|ev, win, cx| {
                                    if ev.standard_click() {
                                        register_local_runner(win, cx);
                                    }
                                }),
                        )
                        .child(
                            command(c, "runtime-install", false)
                                .child(t!("Settings.proton_gdk.install_latest"))
                                .on_click(|ev, _, cx| {
                                    if ev.standard_click() {
                                        start_latest_install(cx);
                                    }
                                }),
                        ),
                ),
        )
        .when(busy || versions.is_empty(), |s| {
            s.child(
                form_row_with_divider(c, true)
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(if busy {
                        t!("Settings.proton_gdk.loading")
                    } else {
                        t!("Settings.proton_gdk.empty_title")
                    }),
            )
        })
        .when(!busy, |s| {
            s.children(versions.iter().cloned().map(|runner| {
                let active = selected.as_ref() == runner.executable.to_string_lossy().as_ref();
                installed_runner(c, runner, active, true)
            }))
        });

    let path = SharedString::from(
        crate::utils::file_ops::runners_dir()
            .to_string_lossy()
            .into_owned(),
    );
    group_stack()
        .child(group(
            t!("SettingsOverview.general"),
            surface(c)
                .child(
                    form_row_with_divider(c, false)
                        .child(card_text(c, t!("Settings.proton_gdk.status"), state_hint))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .text_color(c.text_secondary)
                                .child(state_title),
                        ),
                )
                .child(source_selector(c, source))
                .child(
                    form_row_with_divider(c, true)
                        .child(
                            v_stack()
                                .flex_1()
                                .min_w(px(0.))
                                .gap(px(3.))
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .child(t!("LinuxRuntime.update_title")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(c.text_secondary)
                                        .child(update_status),
                                )
                                .when_some(update.and_then(|u| u.latest.as_ref()), |col, latest| {
                                    col.child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(c.text_secondary)
                                            .child(t!(
                                                "LinuxRuntime.update_release",
                                                installed = update
                                                    .and_then(|u| u.installed.as_ref())
                                                    .map(String::as_str)
                                                    .unwrap_or("—"),
                                                latest = latest.as_str()
                                            )),
                                    )
                                })
                                .when(roundmc, |col| {
                                    col.child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(c.text_secondary)
                                            .child(t!("LinuxRuntime.update_pinned")),
                                    )
                                }),
                        )
                        .child(
                            h_stack()
                                .gap(px(8.))
                                .items_center()
                                .flex_wrap()
                                .justify_end()
                                .child(
                                    command(
                                        c,
                                        "runtime-update-check",
                                        state.proton_gdk_update_loading,
                                    )
                                    .child(t!("LinuxRuntime.update_check"))
                                    .on_click(|ev, _, cx| {
                                        if ev.standard_click() {
                                            check_source_update(cx);
                                        }
                                    }),
                                )
                                .when(can_update, |row| {
                                    row.child(
                                        command(c, "runtime-update-install", false)
                                            .child(t!("Settings.proton_gdk.install_latest"))
                                            .on_click(|ev, _, cx| {
                                                if ev.standard_click() {
                                                    start_latest_install(cx);
                                                }
                                            }),
                                    )
                                })
                                .when(update.is_some_and(|u| u.latest.is_some()), |row| {
                                    row.child(
                                        command(c, "runtime-update-release", false)
                                            .child(t!("LinuxRuntime.update_release_page"))
                                            .on_click(move |ev, _, cx| {
                                                if ev.standard_click() {
                                                    cx.open_url(&release_url);
                                                }
                                            }),
                                    )
                                }),
                        ),
                ),
        ))
        .child(group(
            t!("LinuxRuntime.components_title"),
            surface(c)
                .child(
                    form_row_with_divider(c, false)
                        .child(card_text(
                            c,
                            t!("LinuxRuntime.components_title"),
                            t!("LinuxRuntime.components_hint"),
                        ))
                        .child(
                            command(c, "runtime-recheck", false)
                                .child(t!("LinuxRuntime.setup_open"))
                                .on_click(|ev, _, cx| {
                                    if ev.standard_click() {
                                        crate::ui::hooks::use_linux_runtime::recheck(cx);
                                    }
                                }),
                        ),
                )
                .children(state.proton_gdk_components.iter().map(|component| {
                    form_row_with_divider(c, true)
                        .child(
                            v_stack()
                                .flex_1()
                                .min_w(px(0.))
                                .gap(px(2.))
                                .child(div().text_size(px(14.)).child(component.name))
                                .when(!component.detail.is_empty(), |column| {
                                    column.child(
                                        Tooltip::new(SharedString::from(component.detail.clone()))
                                            .attach(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "runtime-component-{}",
                                                        component.name
                                                    )))
                                                    .min_w(px(0.))
                                                    .truncate()
                                                    .text_size(px(12.))
                                                    .text_color(c.text_secondary)
                                                    .child(SharedString::from(
                                                        component.detail.clone(),
                                                    )),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(c.text_secondary)
                                .child(crate::ui::overlays::linux_runtime::component_status_text(
                                    component.status,
                                )),
                        )
                })),
        ))
        .child(group(
            t!("Settings.proton_gdk.installed_title"),
            versions_surface,
        ))
        .child(group(
            t!("Storage.locations"),
            surface(c).child(
                form_row_with_divider(c, false)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(t!("Settings.proton_gdk.directory")),
                    )
                    .child(
                        Tooltip::new(path.clone()).attach(
                            div()
                                .id("settings-runtime-directory")
                                .min_w(px(0.))
                                .max_w(relative(0.58))
                                .truncate()
                                .text_color(c.text_secondary)
                                .text_size(px(13.))
                                .child(path),
                        ),
                    ),
            ),
        ))
}

fn source_selector(
    c: &ThemeColors,
    selected: crate::core::linux_runtime::ProtonGdkSource,
) -> Stateful<Div> {
    use crate::core::linux_runtime::ProtonGdkSource::{LukasPah, RoundMcDev, WeatherOs};
    use crate::ui::components::dropdown::DropdownOption;
    let items = [
        (
            RoundMcDev,
            SharedString::from("RoundMCDev"),
            t!("Settings.proton_gdk.source_roundmcdev"),
        ),
        (
            LukasPah,
            SharedString::from("LukasPAH"),
            t!("Settings.proton_gdk.source_lukaspah"),
        ),
        (
            WeatherOs,
            SharedString::from("Weather-OS"),
            t!("Settings.proton_gdk.source_weather_os"),
        ),
    ];
    let index = items
        .iter()
        .position(|(source, _, _)| *source == selected)
        .unwrap_or(0);
    let label = items[index].1.clone();
    let description = SharedString::from(format!(
        "{}\n{}",
        t!("Settings.proton_gdk.source_description"),
        items[index].2
    ));
    // Keep the form control compact, just like the launcher download settings.
    // Its existing detailed dropdown option retains the complete localized description.
    let options = items
        .iter()
        .map(|(_, label, detail)| DropdownOption {
            label: label.clone(),
            detail: Some(detail.clone()),
        })
        .collect();
    super::rows::setting_dropdown_row(
        c,
        t!("SettingsOverview.general"),
        t!("Settings.proton_gdk.source"),
        description,
        "runtime-source",
        px(180.),
        label,
        options,
        index,
        true,
        move |i, _, cx| {
            let Some((source, _, label_for_toast)) = items.get(i) else {
                return;
            };
            if *source == selected {
                return;
            }
            match crate::config::settings::update(|config| {
                config.launcher.proton_gdk_source = source.config_value().to_string();
            }) {
                Ok(()) => {
                    refresh_runner_snapshot(cx);
                    toast::success(
                        cx,
                        t!(
                            "Settings.proton_gdk.source_changed",
                            source = label_for_toast
                        ),
                    );
                }
                Err(error) => {
                    toast::error(
                        cx,
                        t!("Settings.proton_gdk.source_save_failed", error = error),
                    );
                }
            }
        },
    )
}

fn start_latest_install(cx: &mut App) {
    let source = crate::config::settings::read()
        .map(|config| {
            crate::core::linux_runtime::ProtonGdkSource::from_config(
                &config.launcher.proton_gdk_source,
            )
        })
        .unwrap_or(crate::core::linux_runtime::ProtonGdkSource::RoundMcDev);
    let task_id = crate::core::linux_runtime::start_proton_gdk_install_latest(source);
    toast::success(
        cx,
        t!("Settings.proton_gdk.install_started", task = &task_id),
    );
    let terminal_task_id = task_id.clone();
    let terminal_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::task_manager::wait_for_task(&terminal_task_id)
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let Ok(snapshot) = terminal_task.await else {
            return anyhow::Ok(());
        };
        if snapshot.status.as_ref() == "completed" {
            cx.update(|cx| refresh_runner_snapshot(cx))?;
        }
        anyhow::Ok(())
    })
    .detach();
}

fn register_local_runner(window: &Window, cx: &mut App) {
    let Some(folder) = crate::utils::file_picker::pick_directory_path(window) else {
        return;
    };
    let root = std::path::PathBuf::from(folder);
    cx.spawn(async move |cx| {
        let executable = crate::tasks::runtime::blocking::run_io(move || {
            [root.join("proton"), root.join("bin").join("proton")]
                .into_iter()
                .find(|candidate| candidate.is_file())
        })
        .await;

        cx.update(|cx| {
            let executable = match executable {
                Ok(Some(executable)) => executable,
                Ok(None) => {
                    toast::error(cx, t!("Settings.proton_gdk.runner_not_found"));
                    return;
                }
                Err(error) => {
                    toast::error(
                        cx,
                        SharedString::from(format!("Proton-GDK runner validation failed: {error}")),
                    );
                    return;
                }
            };
            let executable = executable.to_string_lossy().into_owned();
            match crate::config::settings::update(|config| {
                config.launcher.proton_gdk_runner = executable.clone();
            }) {
                Ok(()) => {
                    refresh_runner_snapshot(cx);
                    toast::success(cx, t!("Settings.proton_gdk.runner_registered"));
                }
                Err(error) => {
                    toast::error(
                        cx,
                        t!("Settings.proton_gdk.runner_save_failed", error = error),
                    );
                }
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach_logged(cx);
}

fn installed_runner(
    c: &ThemeColors,
    runner: ProtonGdkRunnerEntry,
    selected: bool,
    divided: bool,
) -> Div {
    use crate::ui::components::{
        button::icon_action_with_hover, icon::themed_icon, tooltip::Tooltip,
    };
    let executable = runner.executable;
    let choose = executable.clone();
    let delete = executable.clone();
    let source = if let Some(tag) = runner.release_tag {
        SharedString::from(format!("{} · {}", runner.source_summary, tag))
    } else {
        runner.source_summary
    };
    let note = (runner.asset_count > 0).then(|| {
        t!(
            "Settings.proton_gdk.assets_integrated",
            count = &runner.asset_count
        )
    });
    let controls = h_stack()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .when(selected, |r| {
            r.child(
                h_stack()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(themed_icon(lucide_gpui::icon!(check), 14., c.text_primary))
                    .child(t!("Settings.proton_gdk.current")),
            )
        })
        .when(!selected, |r| {
            r.child(
                crate::ui::components::button::command(
                    c,
                    SharedString::from(format!("runtime-select-{}", executable.display())),
                    false,
                )
                .child(t!("Settings.proton_gdk.set_default"))
                .on_click(move |ev, _, cx| {
                    if !ev.standard_click() {
                        return;
                    }
                    let path = choose.to_string_lossy().into_owned();
                    match crate::config::settings::update(|config| {
                        config.launcher.proton_gdk_runner = path.clone();
                    }) {
                        Ok(()) => {
                            refresh_runner_snapshot(cx);
                            toast::success(cx, t!("Settings.proton_gdk.default_set"));
                        }
                        Err(error) => {
                            toast::error(
                                cx,
                                t!("Settings.proton_gdk.default_save_failed", error = error),
                            );
                        }
                    }
                }),
            )
        })
        .child(
            Tooltip::new(t!("common.delete")).attach(
                icon_action_with_hover(
                    c,
                    SharedString::from(format!("runtime-remove-{}", executable.display())),
                    lucide_gpui::icon!(trash_2),
                    None,
                )
                .on_click(move |ev, _, cx| {
                    if ev.standard_click() {
                        remove_runner(&delete, selected, cx);
                    }
                }),
            ),
        );
    super::rows::form_row_with_divider(c, divided)
        .min_h(px(77.))
        .child(presentation::runner_label(
            c,
            SharedString::from(format!("runtime-label-{}", executable.display())).into(),
            runner.display_name,
            source,
            SharedString::from(executable.to_string_lossy().into_owned()),
            note,
        ))
        .child(controls)
}

fn remove_runner(executable: &std::path::Path, selected: bool, cx: &mut App) {
    let executable = executable.to_path_buf();
    let configured_runner = crate::config::settings::read()
        .ok()
        .map(|config| std::path::PathBuf::from(config.launcher.proton_gdk_runner));
    let removal_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::runtime::blocking::run_io(move || {
            crate::core::linux_runtime::remove_managed_proton_gdk_runner(&executable)
        })
        .await
        .map_err(anyhow::Error::msg)?
        .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        match removal_task.await {
            Ok(Some(removed_root)) => {
                let should_clear_config = selected
                    || configured_runner
                        .as_deref()
                        .is_some_and(|configured| configured.starts_with(&removed_root));
                if should_clear_config
                    && let Err(error) = crate::config::settings::update(|config| {
                        config.launcher.proton_gdk_runner.clear();
                    })
                {
                    toast::async_app::push(
                        cx,
                        toast::ToastKind::Error,
                        t!("Settings.proton_gdk.clear_default_failed", error = error),
                    );
                    return anyhow::Ok(());
                }
                cx.update(|cx| refresh_runner_snapshot(cx))?;
                toast::async_app::push(
                    cx,
                    toast::ToastKind::Success,
                    t!("Settings.proton_gdk.removed"),
                );
            }
            Ok(None) => {
                if selected
                    && let Err(error) = crate::config::settings::update(|config| {
                        config.launcher.proton_gdk_runner.clear();
                    })
                {
                    toast::async_app::push(
                        cx,
                        toast::ToastKind::Error,
                        t!("Settings.proton_gdk.clear_default_failed", error = error),
                    );
                    return anyhow::Ok(());
                }
                cx.update(|cx| refresh_runner_snapshot(cx))?;
                toast::async_app::push(
                    cx,
                    toast::ToastKind::Success,
                    t!("Settings.proton_gdk.unregistered"),
                );
            }
            Err(error) => {
                toast::async_app::push(
                    cx,
                    toast::ToastKind::Error,
                    t!("Settings.proton_gdk.remove_failed", error = error),
                );
            }
        }
        anyhow::Ok(())
    })
    .detach();
}
