use super::*;
use crate::tasks::TaskStage;
use crate::tasks::task_manager;
use crate::old_ui::animation::{spring_motion, spring_smooth, spring_snappy};
use crate::old_ui::components::icon::themed_icon;
use crate::old_ui::state::i18n::I18n;
use crate::old_ui::theme::tokens::motion;
use crate::old_ui::views::tasks::TaskCardMotionKind;
use crate::old_ui::views::tasks::{TaskCardViewModel, TaskConfirmAction, TasksPageView};
use gpui::AnimationExt;
use gpui::render_fingerprint;

// 与 tasks.rs 的 TASK_CARD_EXIT_ANIMATION_MS 对齐：过渡卡片会在该时刻被移除，
// 弹簧窗口不能超过清理时限，否则卡片会在动画中途消失。

fn stable_task_id(task_id: &str) -> u64 {
    render_fingerprint(task_id)
}

fn meta_item(
    colors: &ThemeColors,
    label: SharedString,
    value: impl Into<SharedString>,
    accent: Hsla,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(task_text_secondary(colors))
                .child(label),
        )
        .child(
            div()
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent)
                .child(value.into()),
        )
}

fn meta_separator(colors: &ThemeColors) -> Div {
    div()
        .w(px(2.))
        .h(px(2.))
        .rounded(px(crate::old_ui::theme::tokens::radius::FULL))
        .bg(Hsla {
            a: 0.16,
            ..task_text_secondary(colors)
        })
}

fn task_amount_text(_i18n: &I18n, model: &TaskCardViewModel) -> SharedString {
    if model.stage.code().starts_with("map_")
        || [
            TaskStage::MAP_GENERATE_RECORDS,
            TaskStage::MAP_READ_BUNDLE,
            TaskStage::MAP_CHECK_TARGET,
            TaskStage::MAP_CREATE_UNDO_SNAPSHOT,
            TaskStage::MAP_COMMIT,
            TaskStage::MAP_SAVE_UNDO_HISTORY,
            TaskStage::MAP_MATCH_BLOCKS,
            TaskStage::MAP_VOXELIZE,
            TaskStage::MAP_SAVE_PREVIEW,
            TaskStage::MAP_GENERATE_MAPS,
            TaskStage::MAP_MERGE_PREVIEW,
            TaskStage::MAP_CROP_SCALE_MATCH,
        ]
        .contains(&model.stage)
    {
        return model.total.map_or_else(
            || SharedString::from(model.done.to_string()),
            |total| SharedString::from(format!("{} / {total}", model.done)),
        );
    }
    if model.task_type == task_manager::TaskType::Workflow {
        return SharedString::from(format!("{:.1}%", model.percent.unwrap_or(0.0)));
    }
    let done = crate::utils::format_bytes::compact(model.done);
    match model.total {
        Some(total) => SharedString::from(format!(
            "{} / {}",
            done,
            crate::utils::format_bytes::compact(total)
        )),
        None => t!("Tasks.completed_amount", done = done),
    }
}

fn thread_label_text(
    _i18n: &I18n,
    worker_active: Option<u32>,
    worker_total: Option<u32>,
) -> Option<SharedString> {
    worker_total.map(|total| match worker_active {
        Some(active) => {
            t!("Tasks.threads_active", active = active, total = total)
        }
        None => t!("Tasks.threads_total", total = total),
    })
}

fn status_label(_i18n: &I18n, model: &TaskCardViewModel) -> SharedString {
    match model.status.as_ref() {
        "queued" => t!("Tasks.status.queued"),
        "pausing" => t!("Tasks.status.pausing"),
        "paused" => t!("Tasks.status.paused"),
        "cancelling" => t!("Tasks.status.cancelling"),
        "completed" => t!("Tasks.status.completed"),
        "cancelled" => t!("Tasks.status.cancelled"),
        "error" => t!("Tasks.status.error"),
        _ => model
            .speed_text
            .as_ref()
            .map(|value| SharedString::from(value.clone()))
            .unwrap_or_else(|| {
                if matches!(
                    model.stage.code(),
                    "extracting"
                        | "preparing_files"
                        | "patching"
                        | "installing_linux_packages"
                        | "extracting_proton_gdk"
                        | "decrypting"
                ) {
                    t!("Tasks.status.writing")
                } else {
                    t!("Tasks.status.running")
                }
            }),
    }
}

fn header_right_text(i18n: &I18n, model: &TaskCardViewModel) -> SharedString {
    if matches!(model.status.as_ref(), "completed" | "cancelled" | "error") {
        return status_label(i18n, model);
    }

    if model.task_type == task_manager::TaskType::Workflow {
        return status_label(i18n, model);
    }
    model
        .speed_text
        .as_ref()
        .map(|value| SharedString::from(value.clone()))
        .unwrap_or_else(|| status_label(i18n, model))
}

pub(super) fn render(
    colors: &ThemeColors,
    model: &TaskCardViewModel,
    motion: Option<TaskCardMotionKind>,
    cx: &mut Context<TasksPageView>,
) -> impl IntoElement {
    let i18n = cx.global::<I18n>();
    let task_id = model.id.clone();
    let kind = task_visual_kind(model.stage.code(), model.status.as_ref());
    let accent = task_status_accent(model.status.as_ref(), kind, colors);
    let icon_path = task_visual_icon(kind);
    let progress_percent = model.percent;
    let paused = model.status.as_ref() == "paused";

    let mut actions = div().flex().items_center().justify_center().gap(px(8.));
    if model.can_pause {
        let button_task_id = task_id.clone();
        let pause_icon = if paused {
            lucide_gpui::icon!(play)
        } else {
            lucide_gpui::icon!(pause)
        };
        actions = actions.child(
            task_icon_button(
                ("task-toggle-pause", stable_task_id(button_task_id.as_ref())),
                pause_icon,
                false,
                true,
                colors,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_pause_task(button_task_id.clone(), cx);
            })),
        );
    }
    if model.can_cancel {
        let button_task_id = task_id.clone();
        actions = actions.child(
            task_icon_button(
                ("task-cancel", stable_task_id(button_task_id.as_ref())),
                lucide_gpui::icon!(x),
                true,
                true,
                colors,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.prompt_cancel_task(button_task_id.clone(), cx);
            })),
        );
    }
    if model.can_remove {
        let button_task_id = task_id.clone();
        actions = actions.child(
            task_icon_button(
                ("task-remove", stable_task_id(button_task_id.as_ref())),
                lucide_gpui::icon!(x),
                true,
                true,
                colors,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.perform_confirm_action(
                    button_task_id.clone(),
                    TaskConfirmAction::RemoveTask,
                    cx,
                );
            })),
        );
    }

    // The percent label next to the bar already reports workflow progress, so
    // the metrics row only carries the extra transfer details.
    let mut metrics = div().flex().items_start().flex_wrap().gap(px(10.));
    let mut has_metrics = false;
    if model.task_type != task_manager::TaskType::Workflow {
        metrics = metrics.child(meta_item(
            colors,
            t!("Tasks.progress"),
            task_amount_text(i18n, model),
            task_text_tertiary(colors),
        ));
        has_metrics = true;
    }
    if let Some(thread_text) = thread_label_text(i18n, model.worker_active, model.worker_total) {
        if has_metrics {
            metrics = metrics.child(meta_separator(colors));
        }
        metrics = metrics.child(meta_item(
            colors,
            t!("Tasks.threads"),
            thread_text,
            task_text_tertiary(colors),
        ));
        has_metrics = true;
    }
    if let Some(eta_text) = model.eta_text.as_ref() {
        if has_metrics {
            metrics = metrics.child(meta_separator(colors));
        }
        metrics = metrics.child(meta_item(
            colors,
            t!("Tasks.eta"),
            SharedString::from(eta_text.clone()),
            task_text_tertiary(colors),
        ));
        has_metrics = true;
    }

    let header_right_value = header_right_text(i18n, model);
    let header_right_color = if paused {
        task_warning_color(colors)
    } else {
        accent
    };
    let paused_warning_color = task_warning_color(colors);
    let completed_accent = task_status_accent("completed", kind, colors);
    let card_hover_surface = Hsla {
        a: 0.96,
        ..task_card_hover_bg(colors)
    };

    let message_line = model.message.as_ref().map(|message| {
        let is_error = model.status.as_ref() == "error";
        let color = if is_error {
            colors.danger
        } else {
            task_text_secondary(colors)
        };
        let error_title = SharedString::from(model.title.clone());
        let error_message = SharedString::from(message.clone());
        let error_task_id = task_id.clone();
        div()
            .id(("task-message", stable_task_id(task_id.as_ref())))
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color)
            .child(SharedString::from(message.clone()))
            .when(is_error, |this| {
                this.cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.open_error_dialog(
                            error_task_id.clone(),
                            error_title.clone(),
                            error_message.clone(),
                            cx,
                        );
                    }))
            })
            .into_any_element()
    });

    let base_card = crate::old_ui::components::page_shell::glass_card(colors)
        .id(("task-card", stable_task_id(task_id.as_ref())))
        .w_full()
        .min_h(px(0.))
        .px(px(16.))
        .py(px(13.))
        .flex()
        .items_start()
        .gap(px(14.))
        .hover(|this| this.bg(card_hover_surface))
        .when(paused, |this| {
            this.opacity(0.72).border_color(Hsla {
                a: 0.18,
                ..task_warning_color(colors)
            })
        })
        .child(
            div()
                .flex_none()
                .mt(px(1.))
                .w(px(40.))
                .h(px(40.))
                .rounded(px(crate::old_ui::theme::tokens::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .bg(Hsla { a: 0.08, ..accent })
                .child(themed_icon(icon_path, 21.0, accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div().flex_1().min_w(px(0.)).child(
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(task_text_main(colors))
                                    .child(SharedString::from(model.title.clone())),
                            ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(header_right_color)
                                .child(header_right_value),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().flex_1().min_w(px(0.)).child(super::progress::panel(
                            task_id.as_ref(),
                            kind,
                            colors,
                            model.status.as_ref(),
                            progress_percent,
                            model.downloaded_segments.as_deref(),
                            &model.thread_segments,
                            6.0,
                        )))
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(40.))
                                .text_align(gpui::TextAlign::Right)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(
                                    if matches!(
                                        model.status.as_ref(),
                                        "completed" | "cancelled" | "error"
                                    ) {
                                        accent
                                    } else {
                                        task_text_secondary(colors)
                                    },
                                )
                                .child(SharedString::from(format!(
                                    "{:.1}%",
                                    progress_percent.unwrap_or(0.0).clamp(0.0, 100.0)
                                ))),
                        ),
                )
                .children(message_line)
                .when(!model.children.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .mt(px(2.))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .children(model.children.iter().map(|child| {
                                let kind =
                                    task_visual_kind(child.stage.code(), child.status.as_ref());
                                let color = task_status_accent(child.status.as_ref(), kind, colors);
                                let label = match child.status.as_ref() {
                                    "queued" => t!("Tasks.status.queued"),
                                    "pausing" => t!("Tasks.status.pausing"),
                                    "paused" => t!("Tasks.status.paused"),
                                    "completed" => t!("Tasks.status.completed"),
                                    "error" => t!("Tasks.status.error"),
                                    "cancelled" => t!("Tasks.status.cancelled"),
                                    "cancelling" => t!("Tasks.status.cancelling"),
                                    _ => {
                                        let progress =
                                            child.percent.map(|percent| format!("{percent:.1}%"));
                                        let rate =
                                            child.speed_text.as_ref().map(|rate| rate.to_string());
                                        SharedString::from(match (progress, rate) {
                                            (Some(progress), Some(rate)) => {
                                                format!("{progress} · {rate}")
                                            }
                                            (Some(progress), None) => progress,
                                            (None, Some(rate)) => rate,
                                            (None, None) => t!("Tasks.status.running").to_string(),
                                        })
                                    }
                                };
                                let is_error = child.status.as_ref() == "error";
                                let error_id = child.id.clone();
                                let error_title = SharedString::from(child.title.clone());
                                let error_message = child
                                    .message
                                    .as_ref()
                                    .map(|message| SharedString::from(message.clone()))
                                    .unwrap_or_else(|| t!("Tasks.status.error"));
                                div()
                                    .w_full()
                                    .pl(px(child.depth as f32 * 12.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .when(child.depth == 0, |row| {
                                        row.pl(px(9.))
                                            .border_l_1()
                                            .border_color(Hsla { a: 0.16, ..accent })
                                    })
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .text_size(px(11.))
                                                    .text_color(task_text_secondary(colors))
                                                    .child(SharedString::from(child.title.clone())),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(11.))
                                                    .text_color(color)
                                                    .child(label),
                                            ),
                                    )
                                    .child(super::progress::panel(
                                        child.id.as_ref(),
                                        kind,
                                        colors,
                                        child.status.as_ref(),
                                        child.percent,
                                        child.downloaded_segments.as_deref(),
                                        &child.thread_segments,
                                        4.0,
                                    ))
                                    .when(is_error, |row| {
                                        row.child(
                                            div()
                                                .id((
                                                    "task-child-error",
                                                    stable_task_id(error_id.as_ref()),
                                                ))
                                                .w_full()
                                                .text_size(px(11.))
                                                .text_color(colors.danger)
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .cursor_pointer()
                                                .child(error_message.clone())
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.open_error_dialog(
                                                        error_id.clone(),
                                                        error_title.clone(),
                                                        error_message.clone(),
                                                        cx,
                                                    );
                                                })),
                                        )
                                    })
                            })),
                    )
                })
                .when(has_metrics, |this| this.child(metrics)),
        )
        .when(
            model.can_pause || model.can_cancel || model.can_remove,
            |this| {
                this.child(
                    div()
                        .flex_none()
                        .mt(px(1.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(actions),
                )
            },
        );

    if let Some(motion_kind) = motion {
        return match motion_kind {
            TaskCardMotionKind::Enter => base_card
                .composite_layer()
                .with_visual_animation(
                    ("task-card-motion-enter", stable_task_id(model.id.as_ref())),
                    spring_motion(spring_smooth()).with_property(
                        AnimationProperty::translation_opacity(
                            point(px(0.0), px(motion::ENTRANCE_OFFSET)),
                            Point::default(),
                            0.15,
                            1.0,
                        ),
                    ),
                )
                .expect("animation declares presentation properties")
                .into_any_element(),
            TaskCardMotionKind::Complete => base_card
                .with_animation(
                    (
                        "task-card-motion-complete",
                        stable_task_id(model.id.as_ref()),
                    ),
                    spring_motion(spring_smooth()),
                    move |card, progress| {
                        let pulse = if progress < 0.5 {
                            progress * 2.0
                        } else {
                            ((1.0 - progress) * 2.0).clamp(0.0, 1.0)
                        };
                        card.opacity(0.88 + pulse * 0.12)
                            .border_color(Hsla {
                                a: 0.10 + pulse * 0.26,
                                ..completed_accent
                            })
                            .bg(Hsla {
                                a: 0.08 + pulse * 0.10,
                                ..completed_accent
                            })
                    },
                )
                .into_any_element(),
            TaskCardMotionKind::Warn => base_card
                .with_animation(
                    ("task-card-motion-warn", stable_task_id(model.id.as_ref())),
                    spring_motion(spring_smooth()),
                    move |card, progress| {
                        let pulse = if progress < 0.5 {
                            progress * 2.0
                        } else {
                            ((1.0 - progress) * 2.0).clamp(0.0, 1.0)
                        };
                        card.opacity(0.92 + pulse * 0.08)
                            .border_color(Hsla {
                                a: 0.12 + pulse * 0.24,
                                ..paused_warning_color
                            })
                            .bg(Hsla {
                                a: 0.04 + pulse * 0.08,
                                ..paused_warning_color
                            })
                    },
                )
                .into_any_element(),
            TaskCardMotionKind::Exit => base_card
                .with_animation(
                    ("task-card-motion-exit", stable_task_id(model.id.as_ref())),
                    spring_motion(spring_snappy()),
                    move |card, progress| {
                        let progress = progress.clamp(0.0, 1.0);
                        let fade = 1.0 - progress;
                        let collapsed = fade;
                        card.opacity(fade)
                            .relative()
                            .top(px(-motion::ENTRANCE_OFFSET * progress))
                            .max_h(px(144.0 * collapsed))
                            .px(px(16.0 * collapsed))
                            .py(px(14.0 * collapsed))
                            .border_color(Hsla {
                                a: 0.06 * fade,
                                ..paused_warning_color
                            })
                    },
                )
                .into_any_element(),
        };
    }

    base_card.into_any_element()
}
