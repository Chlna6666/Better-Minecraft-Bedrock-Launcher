use std::rc::Rc;

use crate::config::settings::{self, LogManagementConfig};
use crate::ui::components::{
    button::{command, ghost_button},
    dialog,
    icon::themed_icon,
    input::{InputEvent, InputState},
    modal,
    numeric_field::{NumericField, parse_bounded_u32},
    scroll::{ScrollableElement as _, Scrollbar},
    toast::{self, ToastKind},
};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use crate::utils::format_bytes::format;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use tracing::warn;

use super::super::overview::surface;

#[derive(Clone, Copy)]
enum Field {
    Retention,
    Count,
    Active,
    Total,
    Compression,
}

impl Field {
    const ALL: [Self; 5] = [
        Self::Retention,
        Self::Count,
        Self::Active,
        Self::Total,
        Self::Compression,
    ];

    fn label(self) -> SharedString {
        match self {
            Self::Retention => t!("LauncherSettings.logs.retention"),
            Self::Count => t!("LauncherSettings.logs.sheet_archive_limit"),
            Self::Active => t!("LauncherSettings.logs.sheet_active_limit"),
            Self::Total => t!("LauncherSettings.logs.sheet_total_limit"),
            Self::Compression => t!("LauncherSettings.logs.sheet_compression"),
        }
    }

    fn bounds(self) -> (u32, u32) {
        match self {
            Self::Retention => (
                settings::MIN_LOG_RETENTION_DAYS,
                settings::MAX_LOG_RETENTION_DAYS,
            ),
            Self::Count => (
                settings::MIN_LOG_ARCHIVE_FILES,
                settings::MAX_LOG_ARCHIVE_FILES,
            ),
            Self::Active => (
                settings::MIN_LOG_ACTIVE_SIZE_MB,
                settings::MAX_LOG_ACTIVE_SIZE_MB,
            ),
            Self::Total => (
                settings::MIN_LOG_TOTAL_SIZE_MB,
                settings::MAX_LOG_TOTAL_SIZE_MB,
            ),
            Self::Compression => (
                settings::MIN_LOG_COMPRESSION_LEVEL as u32,
                settings::MAX_LOG_COMPRESSION_LEVEL as u32,
            ),
        }
    }

    fn read(self, config: &LogManagementConfig) -> u32 {
        match self {
            Self::Retention => config.retention_days,
            Self::Count => config.max_archive_files,
            Self::Active => config.active_file_size_mb,
            Self::Total => config.max_total_size_mb,
            Self::Compression => config.compression_level as u32,
        }
    }

    fn write(self, state: &mut SettingsPageState, value: u32) {
        match self {
            Self::Retention => state.log_retention_days = value,
            Self::Count => state.log_max_archive_files = value,
            Self::Active => state.log_active_file_size_mb = value,
            Self::Total => state.log_max_total_size_mb = value,
            Self::Compression => state.log_compression_level = value as i32,
        }
    }
}

fn current_config(state: &SettingsPageState) -> LogManagementConfig {
    LogManagementConfig {
        retention_days: state.log_retention_days,
        active_file_size_mb: state.log_active_file_size_mb,
        max_archive_files: state.log_max_archive_files,
        max_total_size_mb: state.log_max_total_size_mb,
        compression_level: state.log_compression_level,
    }
    .normalized()
}

fn persist_log_config(cx: &mut App) {
    let Some(config) = cx.update_global(|state: &mut SettingsPageState, _| {
        if state.log_policy_saving {
            return None;
        }
        state.log_policy_saving = true;
        Some(current_config(state))
    }) else {
        return;
    };
    cx.spawn(async move |cx| {
        let saved = config.clone();
        let result = crate::tasks::runtime::blocking::run_io(move || {
            settings::update(|root| root.launcher.log_management = saved)
        })
        .await;
        let _ = cx.update(|cx| {
            let changed = cx.update_global(|state: &mut SettingsPageState, _| {
                state.log_policy_saving = false;
                current_config(state) != config
            });
            match result {
                Ok(Ok(())) => crate::utils::log_manager::apply_runtime_config(&config),
                Ok(Err(error)) => {
                    toast::error(
                        cx,
                        t!(
                            "LauncherSettings.logs.save_failed",
                            error = error.to_string()
                        ),
                    );
                }
                Err(error) => {
                    toast::error(
                        cx,
                        t!(
                            "LauncherSettings.logs.save_task_failed",
                            error = error.to_string()
                        ),
                    );
                }
            }
            if changed {
                persist_log_config(cx);
            }
        });
    })
    .detach();
}

struct EditFields {
    inputs: Vec<(Entity<InputState>, Subscription)>,
}

#[derive(IntoElement)]
struct LogBody {
    colors: ThemeColors,
    config: LogManagementConfig,
    active_bytes: u64,
    archive_count: usize,
    archive_bytes: u64,
    loading: bool,
    preview: bool,
}

impl RenderOnce for LogBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.colors;
        let preview = self.preview;
        let values = window.use_keyed_state(
            ("log-sheet-fields", usize::from(preview)),
            cx,
            |window, cx| {
                let inputs = Field::ALL
                    .into_iter()
                    .map(|field| {
                        let initial = field.read(&self.config);
                        let input = cx.new(|cx| {
                            let mut input = InputState::new(window, cx);
                            input.set_text(initial.to_string(), cx);
                            input
                        });
                        let committed = std::cell::Cell::new(initial);
                        let sub = window.subscribe(&input, cx, move |input, event, _, cx| {
                            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                                return;
                            }
                            let (min, max) = field.bounds();
                            let raw = input.read(cx).value();
                            let Some(value) = parse_bounded_u32(raw.as_ref(), min, max) else {
                                let previous = committed.get();
                                if raw.as_ref() != previous.to_string() {
                                    input.update(cx, |input, cx| {
                                        input.set_text(previous.to_string(), cx)
                                    });
                                    toast::error(
                                        cx,
                                        t!(
                                            "LauncherSettings.logs.sheet_invalid_number",
                                            min = min,
                                            max = max
                                        ),
                                    );
                                }
                                return;
                            };
                            if raw.as_ref() != value.to_string() {
                                input.update(cx, |input, cx| input.set_text(value.to_string(), cx));
                            }
                            if committed.replace(value) == value || preview {
                                return;
                            }
                            cx.update_global(|state: &mut SettingsPageState, _| {
                                field.write(state, value)
                            });
                            persist_log_config(cx);
                        });
                        (input, sub)
                    })
                    .collect();
                EditFields { inputs }
            },
        );
        let entries = values
            .read(cx)
            .inputs
            .iter()
            .map(|(input, _)| input.clone())
            .collect::<Vec<_>>();
        let value = |text: SharedString| {
            div()
                .text_size(px(13.))
                .text_color(c.text_primary)
                .child(text)
        };
        let summary = if self.loading {
            t!("common.loading")
        } else {
            t!(
                "LauncherSettings.logs.sheet_archive_summary",
                count = self.archive_count,
                bytes = format(self.archive_bytes)
            )
        };
        let ink = c.system_actions().accent_text;
        let open = ghost_button(
            &c,
            "log-sheet-open-folder",
            t!("LauncherSettings.logs.sheet_open_action"),
        )
        .h(px(34.))
        .px(px(8.))
        .gap(px(5.))
        .text_color(ink)
        .child(themed_icon(lucide_gpui::icon!(chevron_right), 13., ink))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                if preview {
                    simulated(cx);
                } else {
                    open_log_directory(cx);
                }
            }
        });
        let contents = v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(18.))
            .child(group(
                t!("Diagnostics.center.log_files"),
                surface(&c)
                    .child(
                        row(&c, "latest.log".into(), false, 52.).child(value(if self.loading {
                            t!("common.loading")
                        } else {
                            format(self.active_bytes).into()
                        })),
                    )
                    .child(
                        row(&c, t!("LauncherSettings.logs.sheet_archive"), true, 52.)
                            .child(value(summary)),
                    )
                    .child(
                        row(&c, t!("LauncherSettings.logs.sheet_directory"), true, 56.).child(open),
                    ),
            ))
            .child(group(
                t!("Diagnostics.center.retention_policy"),
                surface(&c).children(Field::ALL.into_iter().zip(entries).enumerate().map(
                    |(i, (field, input))| {
                        row(&c, field.label(), i > 0, 58.).child(
                            h_stack()
                                .w(px(210.))
                                .max_w_full()
                                .h(px(38.))
                                .items_center()
                                .px(px(11.))
                                .rounded(px(10.))
                                .border_1()
                                .border_color(c.border)
                                .bg(c.surface)
                                .child(NumericField::settings_control(&input)),
                        )
                    },
                )),
            ));
        let scroll = window.use_keyed_state(
            ("log-sheet-scroll-handle", usize::from(preview)),
            cx,
            |_, _| ScrollHandle::new(),
        );
        let scroll = scroll.read(cx).clone();
        h_stack()
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .child(
                div()
                    .id("log-sheet-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .pl(px(24.))
                    .pr(px(12.))
                    .pt(px(10.))
                    .pb(px(18.))
                    .overflow_y_scrollbar()
                    .track_scroll(&scroll)
                    .child(contents),
            )
            .child(Scrollbar::new("log-sheet-scrollbar", &scroll, &c).compact())
    }
}

fn row(c: &ThemeColors, key: SharedString, divided: bool, height: f32) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(height))
        .items_center()
        .flex_wrap()
        .px(px(12.))
        .py(px(5.))
        .gap(px(10.))
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .child(div().flex_1().min_w(px(120.)).text_size(px(13.)).child(key))
}

fn group(title: SharedString, body: impl IntoElement) -> Div {
    v_stack()
        .w_full()
        .gap(px(9.))
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(21.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(body)
}

fn simulated(cx: &mut App) {
    toast::success(cx, t!("TopNav.preview_isolated"));
}

pub(in crate::ui::views::settings) fn sheet(
    colors: &ThemeColors,
    backdrop: Hsla,
    state: &SettingsPageState,
    preview: bool,
    on_dismiss: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let handle = modal::DismissHandle::default();
    let close = handle.clone();
    let c = colors.system_actions();
    let body = LogBody {
        colors: *colors,
        config: if preview {
            LogManagementConfig {
                retention_days: 14,
                max_archive_files: 20,
                active_file_size_mb: 16,
                max_total_size_mb: 256,
                compression_level: 6,
            }
        } else {
            current_config(state)
        },
        preview,
        active_bytes: if preview {
            3_565_158
        } else {
            state.log_active_bytes
        },
        archive_count: if preview { 8 } else { state.log_archive_count },
        archive_bytes: if preview {
            48 * 1024 * 1024
        } else {
            state.log_archive_bytes
        },
        loading: !preview && state.log_storage_loading,
    };
    let cleaning = !preview && (state.log_cleanup_running || state.log_storage_loading);
    let clean = command(&c, "launcher-log-clean", false)
        .h(px(34.))
        .tab_stop(!cleaning)
        .opacity(if cleaning { 0.5 } else { 1. })
        .child(t!("LauncherSettings.logs.sheet_clean"))
        .when(!cleaning, |button| {
            button.on_click(move |event, _, cx| {
                if event.standard_click() {
                    if preview {
                        simulated(cx);
                    } else {
                        clean_archived_logs(cx);
                    }
                }
            })
        });
    let console = command(&c, "launcher-log-console", true)
        .h(px(34.))
        .min_w(px(76.))
        .child(t!("LauncherSettings.logs.sheet_console"))
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                if preview {
                    simulated(cx);
                } else {
                    crate::app::open_debug_window(cx);
                }
            }
        });
    let content = v_stack()
        .size_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .rounded_l(px(22.))
        .bg(colors.paper)
        .text_color(colors.text_primary)
        .overflow_hidden()
        .child(
            dialog::title_bar(colors, t!("LauncherSettings.logs.title"), move |cx| {
                close.dismiss(cx)
            })
            .h(px(72.)),
        )
        .child(body)
        .child(dialog::actions(colors, clean, console).gap(px(12.)));
    modal::dismissible_layer(
        content,
        backdrop,
        Rc::new(on_dismiss),
        modal::DismissOptions::default()
            .right_sheet(px(530.))
            .with_handle(handle),
    )
    .into_any_element()
}
pub(crate) fn refresh_log_stats(cx: &mut App) {
    let should_refresh = cx.update_global(|state: &mut SettingsPageState, _cx| {
        if state.log_storage_loading {
            false
        } else {
            state.log_storage_loading = true;
            true
        }
    });
    if !should_refresh {
        return;
    }

    cx.spawn(async move |cx| {
        let result =
            crate::tasks::runtime::blocking::run_io(crate::utils::log_manager::inspect_log_storage)
                .await;
        if let Err(error) = cx.update_global(|state: &mut SettingsPageState, _cx| {
            state.log_storage_loading = false;
            match result {
                Ok(Ok(stats)) => apply_stats(state, &stats),
                Ok(Err(error)) => warn!("inspect log storage failed: {error}"),
                Err(error) => warn!("inspect log storage task failed: {error}"),
            }
        }) {
            warn!("update log storage stats failed: {error:?}");
        }
    })
    .detach();
}

fn apply_stats(state: &mut SettingsPageState, stats: &crate::utils::log_manager::LogStorageStats) {
    state.log_file_count = stats.file_count;
    state.log_archive_count = stats.archive_count;
    state.log_archive_bytes = stats.archive_bytes;
    state.log_pending_count = stats.pending_count;
    state.log_total_bytes = stats.total_bytes;
    state.log_active_bytes = stats.active_bytes;
    state.log_previous_bytes = stats.previous_bytes;
    state.log_oldest_archive = stats.oldest_archive.map_or_else(
        || SharedString::from(""),
        |time| {
            let time: chrono::DateTime<chrono::Local> = time.into();
            SharedString::from(time.format("%Y-%m-%d %H:%M").to_string())
        },
    );
}

pub(super) fn clean_archived_logs(cx: &mut App) {
    let should_clean = cx.update_global(|state: &mut SettingsPageState, _cx| {
        if state.log_cleanup_running {
            false
        } else {
            state.log_cleanup_running = true;
            true
        }
    });
    if !should_clean {
        return;
    }
    let toast_id = toast::pending(cx, t!("LauncherSettings.logs.cleaning"));
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_archive(|| {
            let report = crate::utils::log_manager::clear_archived_logs()?;
            let stats = crate::utils::log_manager::inspect_log_storage()?;
            Ok::<_, std::io::Error>((report, stats))
        })
        .await;
        if let Err(error) = cx.update_global(|state: &mut SettingsPageState, _cx| {
            state.log_cleanup_running = false;
            if let Ok(Ok((_, stats))) = &result {
                apply_stats(state, stats);
            }
        }) {
            warn!("update log cleanup state failed: {error:?}");
        }

        match result {
            Ok(Ok((report, _))) => toast::async_app::resolve(
                cx,
                toast_id,
                if report.failed_files == 0 {
                    ToastKind::Success
                } else {
                    ToastKind::Error
                },
                t!(
                    "LauncherSettings.logs.cleaned",
                    files = report.removed_files,
                    freed = format(report.freed_bytes),
                    failed = report.failed_files
                ),
            ),
            Ok(Err(error)) => toast::async_app::resolve(
                cx,
                toast_id,
                ToastKind::Error,
                t!(
                    "LauncherSettings.logs.clean_failed",
                    error = error.to_string()
                ),
            ),
            Err(error) => toast::async_app::resolve(
                cx,
                toast_id,
                ToastKind::Error,
                t!(
                    "LauncherSettings.logs.clean_task_failed",
                    error = error.to_string()
                ),
            ),
        }
    })
    .detach();
}

fn open_log_directory(cx: &mut App) {
    let path = crate::utils::file_ops::logs_dir()
        .to_string_lossy()
        .into_owned();
    cx.spawn(async move |_cx| {
        if let Err(error) = crate::utils::open_path::open(path).await {
            warn!("open log directory failed: {error}");
        }
    })
    .detach();
}
