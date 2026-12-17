#![cfg(target_os = "windows")]

use gpui::prelude::FluentBuilder as _;
use gpui::{BorrowAppContext as _, *};
use std::path::{Path, PathBuf};

use crate::core::minecraft::uwp_backup::{
    migration_backup_root, start_user_data_backup_task, user_data_path,
};
use crate::core::minecraft::uwp_migration::MinecraftDataSummary;
use crate::i18n::LocalizedText;
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;

#[derive(Default)]
pub struct UwpBackupToolsState {
    family_name: Option<SharedString>,
    request_id: u64,
    scanning: bool,
    summary: Option<MinecraftDataSummary>,
    user_data_path: Option<PathBuf>,
    error: Option<LocalizedText>,
    export_task_id: Option<SharedString>,
    export_status: Option<LocalizedText>,
}

impl Global for UwpBackupToolsState {}

impl UwpBackupToolsState {
    fn reset(&mut self) {
        self.family_name = None;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.scanning = false;
        self.summary = None;
        self.user_data_path = None;
        self.error = None;
        if self.export_task_id.is_none() {
            self.export_status = None;
        }
    }

    fn begin_scan(&mut self, family_name: SharedString) -> Option<(u64, String)> {
        if self.family_name.as_ref() == Some(&family_name)
            && (self.scanning || self.summary.is_some() || self.error.is_some())
        {
            return None;
        }
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.family_name = Some(family_name.clone());
        self.scanning = true;
        self.summary = None;
        self.user_data_path = None;
        self.error = None;
        if self.export_task_id.is_none() {
            self.export_status = None;
        }
        Some((self.request_id, family_name.to_string()))
    }

    fn apply_scan(
        &mut self,
        request_id: u64,
        summary: MinecraftDataSummary,
        user_data_path: Option<PathBuf>,
    ) {
        if self.request_id != request_id {
            return;
        }
        self.scanning = false;
        self.summary = Some(summary);
        self.user_data_path = user_data_path;
        self.error = None;
    }

    fn fail_scan(&mut self, request_id: u64, error: LocalizedText) {
        if self.request_id != request_id {
            return;
        }
        self.scanning = false;
        self.summary = None;
        self.user_data_path = None;
        self.error = Some(error.into());
    }
}

pub fn sync_from_safety(cx: &mut App) {
    cx.default_global::<UwpBackupToolsState>();
    let family = cx
        .try_global::<super::uwp_safety::UwpSafetyGuideState>()
        .and_then(|state| {
            if state.visible && !state.checking {
                state
                    .system_registration
                    .as_ref()
                    .map(|registration| registration.family_name.clone())
            } else {
                None
            }
        });

    let Some(family) = family else {
        if cx.global::<UwpBackupToolsState>().family_name.is_some() {
            cx.update_global(|state: &mut UwpBackupToolsState, _cx| state.reset());
        }
        return;
    };

    let request = cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
        state.begin_scan(SharedString::from(family))
    });
    let Some((request_id, family_name)) = request else {
        return;
    };

    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            let summary = crate::core::minecraft::uwp_migration::summarize_family(&family_name);
            let path = user_data_path(&summary);
            let available_path = path.is_dir().then_some(path);
            (summary, available_path)
        })
        .await;
        cx.update(|cx| match result {
            Ok((summary, user_data_path)) => {
                cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
                    state.apply_scan(request_id, summary, user_data_path);
                });
            }
            Err(error) => {
                cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
                    state.fail_scan(
                        request_id,
                        crate::localized_text!("UwpBackup.scan_failed", detail = error),
                    );
                });
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn format(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * KIB;
    const GIB: f64 = 1024.0 * MIB;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn open_directory(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("Directory is unavailable: {}", path.display()));
    }
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map_err(|error| format!("Failed to open directory: {error}"))?;
    Ok(())
}

fn start_export(window: &mut Window, cx: &mut App) {
    if cx.global::<UwpBackupToolsState>().export_task_id.is_some() {
        return;
    }
    let (family_name, has_data) = {
        let state = cx.global::<UwpBackupToolsState>();
        (
            state.family_name.as_ref().map(|value| value.to_string()),
            state
                .summary
                .as_ref()
                .is_some_and(|summary| summary.data_present && summary.file_count > 0),
        )
    };
    let Some(family_name) = family_name else {
        return;
    };
    if !has_data {
        cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
            state.export_status = Some(LocalizedText::key(crate::i18n_key!(
                "UwpBackup.no_export_data"
            )));
        });
        return;
    }

    let Some(destination) = crate::utils::file_picker::pick_directory_path(window) else {
        return;
    };
    let destination = PathBuf::from(destination);
    let task_id = match start_user_data_backup_task(family_name, destination) {
        Ok(task_id) => task_id,
        Err(error) => {
            cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
                state.export_status = Some(crate::localized_text!(
                    "UwpBackup.export_task_failed",
                    detail = error
                ));
            });
            return;
        }
    };

    cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
        state.export_task_id = Some(SharedString::from(task_id.clone()));
        state.export_status = Some(LocalizedText::key(crate::i18n_key!(
            "UwpBackup.exporting_detail"
        )));
    });

    // UI only observes TaskManager terminal feedback. The backup keeps running if this observer
    // or the onboarding surface is dropped.
    let wait_task_id = task_id.clone();
    let terminal = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::task_manager::wait_for_task(&wait_task_id)
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let terminal = terminal.await;
        cx.update(|cx| {
            cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
                if state
                    .export_task_id
                    .as_ref()
                    .is_some_and(|current| current.as_ref() == task_id.as_str())
                {
                    state.export_task_id = None;
                    state.export_status = Some(match terminal {
                        Ok(snapshot) => LocalizedText::raw(
                            snapshot
                                .message
                                .as_deref()
                                .unwrap_or(snapshot.status.as_ref())
                                .to_string(),
                        ),
                        Err(error) => crate::localized_text!(
                            "UwpBackup.export_task_failed",
                            detail = error.to_string()
                        ),
                    });
                }
            });
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn open_directory_in_background(path: PathBuf, create_if_missing: bool, cx: &mut App) {
    let display_path = path.display().to_string();
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            if create_if_missing {
                std::fs::create_dir_all(&path).map_err(|error| {
                    format!("Failed to create directory {}: {error}", path.display())
                })?;
            }
            open_directory(&path)
        })
        .await;

        cx.update(|cx| {
            cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
                state.export_status = Some(match result {
                    Ok(Ok(())) => {
                        crate::localized_text!("UwpBackup.opened", path = display_path)
                    }
                    Ok(Err(error)) => {
                        crate::localized_text!("UwpBackup.open_failed", detail = error)
                    }
                    Err(error) => {
                        crate::localized_text!("UwpBackup.open_failed", detail = error.to_string())
                    }
                });
            });
        })?;

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn open_user_data(cx: &mut App) {
    let path = cx.global::<UwpBackupToolsState>().user_data_path.clone();
    let Some(path) = path else {
        cx.update_global(|state: &mut UwpBackupToolsState, _cx| {
            state.export_status = Some(LocalizedText::key(crate::i18n_key!(
                "UwpBackup.scan_not_finished"
            )));
        });
        return;
    };

    open_directory_in_background(path, false, cx);
}

fn open_migration_backups(cx: &mut App) {
    open_directory_in_background(migration_backup_root(), true, cx);
}

fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    icon: &'static str,
    colors: ThemeColors,
    enabled: bool,
    handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    let button = div()
        .id(id)
        .h(px(34.0))
        .px(px(10.0))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if enabled {
            colors.text_primary
        } else {
            colors.text_muted
        })
        .child(svg().path(icon).size(px(14.0)).text_color(colors.accent))
        .child(label);
    if enabled {
        button
            .cursor_pointer()
            .hover(move |this| this.bg(colors.surface_hover))
            .active(|this| this.scale(crate::ui::theme::tokens::motion::PRESS_SCALE))
            .on_mouse_down(MouseButton::Left, handler)
            .into_any_element()
    } else {
        button.into_any_element()
    }
}

fn compact_action_button(
    id: &'static str,
    icon: &'static str,
    colors: ThemeColors,
    enabled: bool,
    handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let button = div()
        .id(id)
        .size(px(34.0))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(colors.surface)
        .border_1()
        .border_color(colors.border)
        .flex()
        .items_center()
        .justify_center()
        .child(svg().path(icon).size(px(15.0)).text_color(if enabled {
            colors.accent
        } else {
            colors.text_muted
        }));
    if enabled {
        button
            .cursor_pointer()
            .hover(move |this| this.bg(colors.surface_hover))
            .active(|this| this.scale(crate::ui::theme::tokens::motion::PRESS_SCALE))
            .on_mouse_down(MouseButton::Left, handler)
            .into_any_element()
    } else {
        button.into_any_element()
    }
}

pub fn render_uwp_backup_tools(
    state: &UwpBackupToolsState,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let now = window.animation_time();
    let i18n = cx.global::<I18n>().clone();
    let theme = cx.global::<ThemeState>();
    let colors = theme.colors(now);
    let bounds = window.bounds().size;
    let width = bounds.width / px(1.0);
    let height = bounds.height / px(1.0);
    let safety_w = (width - 32.0).max(280.0).min(560.0);
    let safety_h = (height - 32.0).max(220.0).min(500.0);
    let safety_left = ((width - safety_w) / 2.0).max(16.0);
    let safety_top = ((height - safety_h) / 2.0).max(16.0);
    let right_space = width - (safety_left + safety_w) - 16.0;
    let attached = right_space >= 210.0;

    let data_text = if state.scanning {
        t!("UwpBackup.scanning").to_string()
    } else if let Some(summary) = state.summary.as_ref() {
        if summary.data_present && summary.file_count > 0 {
            t!(
                "UwpBackup.files_summary",
                files = summary.file_count,
                size = format(summary.total_size),
                worlds = summary.worlds,
                resource_packs = summary.resource_packs,
                behavior_packs = summary.behavior_packs,
                skin_packs = summary.skin_packs,
                screenshots = summary.screenshots
            )
            .to_string()
        } else {
            t!("UwpBackup.no_files").to_string()
        }
    } else if let Some(error) = state.error.as_ref() {
        let error = i18n.resolve(error);
        t!("UwpBackup.error_detail", detail = error).to_string()
    } else {
        t!("UwpBackup.waiting").to_string()
    };
    let exporting = state
        .export_task_id
        .as_ref()
        .and_then(|task_id| crate::tasks::task_manager::snapshot_arc(task_id.as_ref()))
        .is_some_and(|snapshot| !snapshot.is_terminal());
    let can_export = !state.scanning
        && !exporting
        && state
            .summary
            .as_ref()
            .is_some_and(|summary| summary.data_present && summary.file_count > 0);
    let can_open_data = state.user_data_path.is_some();

    if !attached {
        let compact_label = state
            .summary
            .as_ref()
            .filter(|summary| summary.data_present && summary.file_count > 0)
            .map(|summary| {
                t!("UwpBackup.compact_data", size = format(summary.total_size)).to_string()
            })
            .unwrap_or_else(|| {
                if state.scanning {
                    t!("UwpBackup.checking").to_string()
                } else {
                    t!("UwpBackup.tool_title").to_string()
                }
            });

        return div()
            .absolute()
            .right(px(16.0))
            .top(px(16.0))
            .max_w(px((width - 32.0).max(220.0)))
            .h(px(46.0))
            .px(px(7.0))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .border_1()
            .border_color(Hsla {
                a: 0.32,
                ..colors.border
            })
            .bg(Hsla {
                a: 0.985,
                ..colors.bg
            })
            .shadow(vec![BoxShadow {
                color: Hsla { a: 0.16, ..black() },
                blur_radius: px(20.0),
                spread_radius: px(-5.0),
                offset: point(px(0.0), px(8.0)),
            }])
            .occlude()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_secondary)
                    .truncate()
                    .child(compact_label),
            )
            .child(compact_action_button(
                "uwp-manual-backup-export-compact",
                lucide_gpui::icon!(download),
                colors,
                can_export,
                |_event, window, cx| start_export(window, cx),
            ))
            .child(compact_action_button(
                "uwp-manual-backup-open-data-compact",
                lucide_gpui::icon!(folder_open),
                colors,
                can_open_data,
                |_event, _window, cx| open_user_data(cx),
            ))
            .child(compact_action_button(
                "uwp-manual-backup-open-migrations-compact",
                lucide_gpui::icon!(folder_open),
                colors,
                true,
                |_event, _window, cx| open_migration_backups(cx),
            ))
            .into_any_element();
    }

    let panel_w = right_space.clamp(210.0, 272.0);
    let actions = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .child(action_button(
            "uwp-manual-backup-export",
            if exporting {
                t!("UwpBackup.exporting")
            } else {
                t!("UwpBackup.export_backup")
            },
            lucide_gpui::icon!(download),
            colors,
            can_export,
            |_event, window, cx| start_export(window, cx),
        ))
        .child(action_button(
            "uwp-manual-backup-open-data",
            t!("UwpBackup.data_directory"),
            lucide_gpui::icon!(folder_open),
            colors,
            can_open_data,
            |_event, _window, cx| open_user_data(cx),
        ))
        .child(action_button(
            "uwp-manual-backup-open-migrations",
            t!("UwpBackup.migration_backup"),
            lucide_gpui::icon!(folder_open),
            colors,
            true,
            |_event, _window, cx| open_migration_backups(cx),
        ));

    div()
        .absolute()
        .left(px(safety_left + safety_w - 1.0))
        .top(px(safety_top))
        .w(px(panel_w))
        .max_h(px(safety_h))
        .overflow_y_scrollbar()
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .border_1()
        .border_color(Hsla {
            a: 0.32,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.985,
            ..colors.bg
        })
        .shadow(vec![BoxShadow {
            color: Hsla { a: 0.14, ..black() },
            blur_radius: px(20.0),
            spread_radius: px(-6.0),
            offset: point(px(6.0), px(8.0)),
        }])
        .occlude()
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .size(px(30.0))
                        .rounded(px(crate::ui::theme::tokens::radius::SM))
                        .bg(Hsla {
                            a: 0.12,
                            ..colors.accent
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(lucide_gpui::icon!(shield_check))
                                .size(px(15.0))
                                .text_color(colors.accent),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(colors.text_primary)
                                .child(t!("UwpBackup.tool_title")),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(14.0))
                                .text_color(colors.text_muted)
                                .child(t!("UwpBackup.tool_subtitle")),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(9.0))
                .rounded(px(crate::ui::theme::tokens::radius::SM))
                .bg(Hsla {
                    a: 0.07,
                    ..colors.accent
                })
                .text_size(px(10.0))
                .line_height(px(15.0))
                .whitespace_normal()
                .text_color(colors.text_secondary)
                .child(data_text),
        )
        .child(actions)
        .when_some(state.export_status.clone(), |this, status| {
            this.child(
                div()
                    .w_full()
                    .text_size(px(10.0))
                    .line_height(px(15.0))
                    .whitespace_normal()
                    .text_color(colors.text_secondary)
                    .child(i18n.resolve(&status)),
            )
        })
        .into_any_element()
}

/// Centered manual surface; this has no install, import or launch action.
pub(super) fn render_manual_release_backup(
    registration_checking: bool,
    registration_failed: bool,
    registration: Option<&crate::core::minecraft::uwp_registration::SystemUwpRegistration>,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    use crate::ui::components::{button::command, dialog, modal};
    let colors = cx.global::<ThemeState>().colors(window.animation_time());
    let i18n = cx.global::<I18n>();
    let state = cx.global::<UwpBackupToolsState>();
    let registration_title = t!("UwpSafety.registration_release");
    let mut note = if registration_checking {
        t!("UwpSafety.checking_title")
    } else if registration_failed {
        t!("UwpBackup.registration_check_failed")
    } else if registration.is_none() {
        t!("UwpBackup.no_store_release")
    } else {
        t!("UwpBackup.scanning")
    };
    if let Some(summary) = state.summary.as_ref().filter(|_| registration.is_some()) {
        note = if summary.data_present && summary.file_count > 0 {
            t!(
                "UwpBackup.files_summary",
                files = summary.file_count,
                size = format(summary.total_size),
                worlds = summary.worlds,
                resource_packs = summary.resource_packs,
                behavior_packs = summary.behavior_packs,
                skin_packs = summary.skin_packs,
                screenshots = summary.screenshots
            )
        } else {
            t!("UwpBackup.no_files")
        };
    }
    if let Some(error) = state.error.as_ref().filter(|_| registration.is_some()) {
        let error = i18n.resolve(error);
        note = t!("UwpBackup.error_detail", detail = error);
    }
    let exporting = state.export_task_id.is_some();
    let can_export = registration.is_some()
        && state
            .summary
            .as_ref()
            .is_some_and(|summary| summary.data_present && summary.file_count > 0)
        && !exporting;
    let can_open_data = registration.is_some() && state.user_data_path.is_some();
    let dismiss = super::uwp_safety::close_manual_release_backup;
    let actions = colors.system_actions();
    let mut body = v_stack()
        .gap(px(8.))
        .px(px(24.))
        .pt(px(10.))
        .pb(px(20.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(registration_title),
        )
        .when_some(
            registration.and_then(|value| value.version.as_ref()),
            |body, value| {
                body.child(
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_muted)
                        .child(value.clone()),
                )
            },
        )
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(colors.text_secondary)
                .whitespace_normal()
                .child(note),
        )
        .when(can_open_data, |body| {
            body.child(
                command(&actions, "manual-uwp-data-directory", false)
                    .child(t!("UwpBackup.data_directory"))
                    .on_click(|_, _, cx| open_user_data(cx)),
            )
        });
    if let Some(status) = state.export_status.as_ref() {
        body = body.child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .whitespace_normal()
                .child(i18n.resolve(status)),
        );
    }
    let panel = dialog::container(&colors, px(472.))
        .child(dialog::title_bar(
            &colors,
            t!("UwpBackup.tool_title"),
            dismiss,
        ))
        .child(body)
        .child(dialog::actions(
            &colors,
            command(&actions, "manual-uwp-close", false)
                .child(t!("common.close"))
                .on_click(move |_, _, cx| dismiss(cx)),
            div().when(registration.is_some(), |slot| {
                slot.child(
                    command(&actions, "manual-uwp-export", true)
                        .child(if exporting {
                            t!("UwpBackup.exporting")
                        } else {
                            t!("UwpBackup.export_backup")
                        })
                        .tab_stop(can_export)
                        .opacity(if can_export { 1. } else { 0.55 })
                        .when(can_export, |button| {
                            button.on_click(|_, window, cx| start_export(window, cx))
                        }),
                )
            }),
        ));
    modal::dismissible_layer(
        panel,
        colors.backdrop,
        std::rc::Rc::new(dismiss),
        modal::DismissOptions::default(),
    )
}
