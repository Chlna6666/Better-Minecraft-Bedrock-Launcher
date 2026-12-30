use super::presentation::{self, LaunchPhase, LaunchSummary};
use crate::ui::components::{
    button::{command, ghost_button, ghost_control, primary_button},
    icon::themed_icon,
    modal,
};
use crate::ui::hooks::{launcher, launcher::LauncherSnapshot, local_versions};
use crate::ui::state::{launcher::LauncherState, theme::ThemeState};
use crate::ui::theme::ThemeColors;
use crate::ui::views::tasks::task_stage_text;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;
use std::sync::Arc;

impl LaunchPhase {
    fn from_snapshot(snapshot: &LauncherSnapshot) -> Self {
        match snapshot
            .last_snapshot
            .as_ref()
            .map(|task| task.status.as_ref())
        {
            Some("completed") => Self::Completed,
            Some("cancelled") => Self::Cancelled,
            Some("error") => Self::Error,
            _ => Self::Running,
        }
    }
}

#[derive(Default)]
struct LogDisclosure {
    choice: Option<bool>,
    last_visible_version: Option<u64>,
}

impl LogDisclosure {
    fn open(&self, phase: LaunchPhase) -> bool {
        self.choice.unwrap_or(phase == LaunchPhase::Error)
    }
}

// Completed and cancelled already have their own localized phase label; the
// task message only adds information when the launch failed.
fn visible_result_message(phase: LaunchPhase, message: Option<&str>) -> Option<&str> {
    (phase == LaunchPhase::Error)
        .then_some(message)
        .flatten()
        .filter(|message| !message.is_empty())
}

pub(super) fn render_launch_dialog(
    snapshot: &LauncherSnapshot,
    dismiss: modal::DismissHandle,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.global::<ThemeState>().colors(window.animation_time());
    let phase = LaunchPhase::from_snapshot(snapshot);
    let running = phase == LaunchPhase::Running;
    let failed = phase == LaunchPhase::Error;
    let task_id: Option<Arc<str>> = snapshot.task_id.clone();
    let key = task_id.as_ref().map(SharedString::new).unwrap_or_default();
    let disclosure = window.use_keyed_state(
        (ElementId::from("launch-log-disclosure"), key),
        cx,
        |_, _| LogDisclosure::default(),
    );
    let has_details = !snapshot.logs.is_empty() || !snapshot.loader_version.is_empty();
    let show_details = has_details && disclosure.read(cx).open(phase);
    let phase_label = match phase {
        LaunchPhase::Completed => t!("Tasks.status.completed"),
        LaunchPhase::Cancelled => t!("Tasks.status.cancelled"),
        LaunchPhase::Error => t!("Tasks.status.error"),
        LaunchPhase::Running => snapshot
            .last_snapshot
            .as_ref()
            .map(|task| task_stage_text(&task.stage))
            .unwrap_or_else(|| t!("LaunchPage.preparing")),
    };
    let percent = snapshot
        .last_snapshot
        .as_ref()
        .and_then(|task| task.percent)
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0., 100.));
    let result = visible_result_message(
        phase,
        snapshot
            .last_snapshot
            .as_ref()
            .and_then(|task| task.message.as_deref()),
    );

    let close = dismiss.clone();
    let header = presentation::header(&colors, move |cx| close.dismiss(cx));
    let toggle = disclosure.clone();
    let log_control = has_details.then(|| {
        let chevron = if show_details {
            lucide_gpui::icon!(chevron_up)
        } else {
            lucide_gpui::icon!(chevron_down)
        };
        ghost_control(&colors, "launcher-log-disclosure")
            .debug_selector(|| "launch-task-log-disclosure".into())
            .h(px(28.))
            .rounded(px(6.))
            .gap(px(4.))
            .text_size(px(12.))
            .text_color(colors.text_secondary)
            .child(t!("PluginSettings.logs"))
            .child(themed_icon(chevron, 12., colors.text_secondary))
            .on_click(move |_, _, cx| {
                toggle.update(cx, |state, cx| {
                    state.choice = Some(!show_details);
                    state.last_visible_version = None;
                    cx.notify();
                });
            })
    });
    let summary = presentation::summary(
        &colors,
        LaunchSummary {
            artwork: local_versions::icon(None, snapshot.version_name.as_ref()).into(),
            folder: snapshot.version_folder.clone(),
            version: snapshot.version.clone(),
            kind: snapshot.kind.clone(),
            phase,
            phase_label,
            percent,
            result: result.map(SharedString::new),
        },
        log_control,
    );
    let hide = dismiss.clone();
    let stop = dismiss.clone();
    let footer = presentation::footer(&colors)
        .when(!snapshot.logs.is_empty() || failed, |row| {
            row.child(
                ghost_button(&colors, "launcher-copy-log", "")
                    .mr_auto()
                    .h(px(34.))
                    .gap(px(6.))
                    .child(themed_icon(
                        lucide_gpui::icon!(copy),
                        14.,
                        colors.text_secondary,
                    ))
                    .child(t!("LaunchPage.copy_logs"))
                    .on_click(|_, _, cx| {
                        let _ = launcher::copy_error(cx);
                    }),
            )
        })
        .when(running || failed, |row| {
            row.child(
                command(&colors, "launcher-secondary", false)
                    .min_w(px(76.))
                    .h(px(34.))
                    .child(if running {
                        t!("UwpSafety.cancel_launch")
                    } else {
                        t!("common.close")
                    })
                    .on_click(move |_, _, cx| {
                        if running {
                            launcher::cancel(cx);
                        }
                        stop.dismiss(cx);
                    }),
            )
        })
        .child(
            primary_button(
                &colors,
                "launcher-primary",
                match phase {
                    LaunchPhase::Running => t!("LaunchPage.minimize"),
                    LaunchPhase::Error => t!("common.retry"),
                    _ => t!("common.close"),
                },
            )
            .min_w(px(76.))
            .h(px(34.))
            .on_click(move |_, _, cx| {
                if failed {
                    let _ = launcher::retry(cx);
                } else {
                    hide.dismiss(cx);
                }
            }),
        );
    let body_scroll = presentation::body_scroll(
        v_stack()
            .gap(px(8.))
            .child(summary)
            .when(show_details, |body| {
                body.child(render_logs(snapshot, &disclosure, &colors, cx))
            }),
    );
    let card = presentation::card(&colors, header, body_scroll, footer);

    modal::dismissible_layer(
        card,
        hsla(0., 0., 0., 0.30),
        Rc::new(move |cx| {
            cx.update_global(|state: &mut LauncherState, _| {
                if state.task_id != task_id {
                    return;
                }
                if state.launch_in_progress() && state.modal_visible {
                    // Escape, header close and background click never cancel the game task.
                    state.dismiss_modal();
                } else {
                    state.finish_close();
                }
            });
        }),
        modal::DismissOptions::default().with_handle(dismiss),
    )
}

fn render_logs(
    snapshot: &LauncherSnapshot,
    state: &Entity<LogDisclosure>,
    colors: &ThemeColors,
    cx: &mut App,
) -> impl IntoElement {
    let handle = cx.global::<LauncherState>().log_scroll_handle.clone();
    if !snapshot.logs.is_empty() {
        let previous = state.read(cx).last_visible_version;
        if previous != Some(snapshot.log_version) {
            // Keep a live tail only while the reader is near its end; don't
            // continually pull a person away from earlier diagnostic lines.
            if previous.is_none() || handle.max_offset().height + handle.offset().y <= px(24.) {
                handle.scroll_to_bottom();
            }
            state.update(cx, |state, _| {
                state.last_visible_version = Some(snapshot.log_version)
            });
        }
    }
    let logs = &snapshot.logs[snapshot.logs.len().saturating_sub(100)..];
    v_stack()
        .debug_selector(|| "launch-task-log-panel".into())
        .w_full()
        .min_w(px(0.))
        .rounded(px(8.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface)
        .overflow_hidden()
        .when(!snapshot.loader_version.is_empty(), |panel| {
            panel.child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(colors.text_secondary)
                    .when(!logs.is_empty(), |label| label.border_b_1().border_color(colors.border))
                    .child(format!("BLoader.dll {}", snapshot.loader_version)),
            )
        })
        .when(!logs.is_empty(), |panel| {
            panel.child(
                div()
                    .id("launcher-log-scroll")
                    .w_full()
                    .max_h(px(116.))
                    .min_w(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .overflow_x_hidden()
                    .px(px(10.))
                    .py(px(7.))
                    .flex()
                    .flex_col()
                    .children(logs.iter().map(|line| {
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(line_color(colors, line))
                            .whitespace_normal()
                            .child(SharedString::new(line.clone()))
                    })),
            )
        })
}

fn is_error_line(line: &str) -> bool {
    line.contains(" ERROR ")
        || line.contains("错误")
        || line.contains("失败")
        || line.contains("HRESULT")
}

fn is_warning_line(line: &str) -> bool {
    line.contains(" WARN ") || line.contains("警告") || line.contains("warning")
}

fn is_success_line(line: &str) -> bool {
    line.contains("成功") || line.contains("完成") || line.contains("已就绪")
}

fn line_color(colors: &ThemeColors, line: &str) -> Hsla {
    if is_error_line(line) {
        colors.danger
    } else if is_warning_line(line) {
        colors.stat_orange_text
    } else if is_success_line(line) {
        colors.stat_green_text
    } else {
        colors.text_secondary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn launch_logs_default_to_compact_but_explain_errors() {
        let mut state = LogDisclosure::default();
        assert!(!state.open(LaunchPhase::Running));
        assert!(!state.open(LaunchPhase::Completed));
        assert!(state.open(LaunchPhase::Error));

        state.choice = Some(false);
        assert!(!state.open(LaunchPhase::Error));

        state.choice = Some(true);
        assert!(state.open(LaunchPhase::Running));
    }

    #[::core::prelude::v1::test]
    fn terminal_status_labels_are_not_repeated_as_result_messages() {
        assert_eq!(
            visible_result_message(LaunchPhase::Completed, Some("启动完成")),
            None
        );
        assert_eq!(
            visible_result_message(LaunchPhase::Cancelled, Some("启动已取消")),
            None
        );
        assert_eq!(
            visible_result_message(LaunchPhase::Running, Some("正在启动")),
            None
        );
        assert_eq!(
            visible_result_message(LaunchPhase::Error, Some("启动失败: 原因")),
            Some("启动失败: 原因")
        );
        assert_eq!(visible_result_message(LaunchPhase::Error, Some("")), None);
        assert_eq!(visible_result_message(LaunchPhase::Error, None), None);
    }
}
