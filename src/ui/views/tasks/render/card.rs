use super::*;
use crate::ui::components::icon::themed_icon;
use crate::tasks::task_manager;
use crate::ui::animation::{spring_motion, spring_smooth, spring_snappy};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::tokens::motion;
use crate::ui::views::tasks::TaskCardMotionKind;
use crate::ui::views::tasks::{TaskCardViewModel, TaskFilter, TasksPageView};
use gpui::AnimationExt;
use gpui::render_fingerprint;

// 与 tasks.rs 的 TASK_CARD_EXIT_ANIMATION_MS 对齐：过渡卡片会在该时刻被移除，
// 弹簧窗口不能超过清理时限，否则卡片会在动画中途消失。

fn stable_task_id(task_id: &str) -> u64 {
    render_fingerprint(task_id)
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
        _ => SharedString::from(
            t!("Tasks.status.running")
                .trim_end_matches(['.', '…'])
                .to_owned(),
        ),
    }
}

fn status_summary(model: &TaskCardViewModel, status: &str) -> SharedString {
    // Only transfers report a byte size. Workflow steps and launch results
    // must never be displayed as file sizes (e.g. "5 B / 5 B").
    if model.task_type == task_manager::TaskType::Transfer {
        if let Some(total) = model.total.filter(|total| *total > 0) {
            return format!("{status} · {}", crate::utils::format_bytes::format(total)).into();
        }
    }
    status.to_owned().into()
}

fn has_progress(status: &str) -> bool {
    !matches!(status, "completed" | "cancelled" | "error")
}

pub(super) fn render(
    colors: &ThemeColors,
    model: &TaskCardViewModel,
    motion: Option<TaskCardMotionKind>,
    compact: bool,
    children_expanded: bool,
    cx: &mut Context<TasksPageView>,
) -> impl IntoElement {
    let i18n = cx.global::<I18n>();
    let task_id = model.id.clone();
    let status = model.status.as_ref();
    let kind = task_visual_kind(model.stage.code());
    let active = has_progress(status);
    let paused = status == "paused";
    let pausing = status == "pausing";
    let card_padding = if compact { 15. } else { 22. };
    let paused_warning_color = colors.danger;
    let stable_id = stable_task_id(task_id.as_ref());
    let mut actions = h_stack().flex_none().items_center().gap(px(6.));
    if model.can_pause {
        let id = task_id.clone();
        let icon = if paused {
            lucide_gpui::icon!(play)
        } else {
            lucide_gpui::icon!(pause)
        };
        let label = if paused {
            t!("Tasks.resume_action")
        } else {
            t!("Tasks.pause_action")
        };
        actions = actions.child(
            crate::ui::components::tooltip::Tooltip::new(label).attach(
                task_icon_button(
                    ("task-toggle-pause", stable_id),
                    icon,
                    colors.text_primary,
                    !pausing,
                    colors,
                )
                .when(!pausing, |button| {
                    button.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.standard_click() {
                            this.toggle_pause_task(id.clone(), cx);
                        }
                    }))
                }),
            ),
        );
    }
    if model.can_cancel && status != "cancelling" {
        let id = task_id.clone();
        actions = actions.child(
            crate::ui::components::tooltip::Tooltip::new(t!("Tasks.cancel_task")).attach(
                task_icon_button(
                    ("task-cancel", stable_id),
                    lucide_gpui::icon!(x),
                    colors.text_primary,
                    true,
                    colors,
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.standard_click() {
                        this.prompt_cancel_task(id.clone(), cx);
                    }
                })),
            ),
        );
    }
    if matches!(status, "cancelled" | "error")
        && crate::core::curseforge::export::can_retry_managed(task_id.as_ref())
    {
        let id = task_id.clone();
        actions = actions.child(
            crate::ui::components::tooltip::Tooltip::new(t!("common.retry")).attach(
                task_icon_button(
                    ("task-retry-transfer", stable_id),
                    lucide_gpui::icon!(rotate_ccw),
                    colors.text_primary,
                    true,
                    colors,
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.standard_click() {
                        match crate::core::curseforge::export::retry_managed(id.as_ref()) {
                            Ok(()) => {
                                this.select_filter(TaskFilter::All, cx);
                                crate::ui::components::toast::success(
                                    cx,
                                    t!("CurseForge.export_queued"),
                                );
                            }
                            Err(error) => {
                                crate::ui::components::toast::error(cx, error.into());
                            }
                        }
                    }
                })),
            ),
        );
    }
    if status == "completed" {
        let id = task_id.clone();
        actions = actions.child(
            crate::ui::components::tooltip::Tooltip::new(t!("Tasks.view_result")).attach(
                task_icon_button(
                    ("task-result", stable_id),
                    lucide_gpui::icon!(circle_check),
                    colors.accent_text,
                    true,
                    colors,
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.standard_click() {
                        this.open_task_details(id.clone(), cx);
                    }
                })),
            ),
        );
    }
    let id = task_id.clone();
    actions = actions.child(
        crate::ui::components::tooltip::Tooltip::new(t!("Tasks.detail_title")).attach(
            task_icon_button(
                ("task-details", stable_id),
                lucide_gpui::icon!(ellipsis),
                colors.text_primary,
                true,
                colors,
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.standard_click() {
                    this.open_task_details(id.clone(), cx);
                }
            })),
        ),
    );
    let status_text = status_label(i18n, model);
    let percent_text = model
        .percent
        .filter(|value| value.is_finite())
        .map(|value| SharedString::from(format!("{:.0}%", value.clamp(0., 100.))));
    let transfer_info = if paused {
        t!("Tasks.waiting_resume")
    } else {
        let parts = [
            model.speed_text.as_deref().map(str::to_owned),
            thread_label_text(i18n, model.worker_active, model.worker_total)
                .map(|label| label.to_string()),
            model.eta_text.as_deref().map(str::to_owned),
        ];
        let summary = parts.into_iter().flatten().collect::<Vec<_>>().join(" · ");
        if summary.is_empty() {
            crate::ui::views::tasks::task_stage_text(&model.stage)
        } else {
            summary.into()
        }
    };

    let base_card = crate::ui::components::page_shell::page_panel(colors)
        .id(("task-card", stable_id))
        .debug_selector(|| format!("task-card-{}", task_id))
        .w_full()
        .flex_none()
        .rounded(px(17.))
        .p(px(card_padding))
        .flex()
        .flex_col()
        .gap(px(18.))
        .child(
            h_stack()
                .min_w(px(0.))
                .items_center()
                .gap(px(12.))
                .child(task_tile(kind, colors))
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(1.))
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(14.))
                                .line_height(px(21.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(model.title.clone())),
                        )
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(19.))
                                .text_color(colors.text_secondary)
                                .child(status_summary(model, status_text.as_ref())),
                        ),
                )
                .child(actions),
        )
        .when(active, |card| {
            card.child(super::progress::panel(
                task_id.as_ref(),
                kind,
                colors,
                status,
                model.percent,
                model.downloaded_segments.as_deref(),
                &model.thread_segments,
                7.,
            ))
            .child(
                h_stack()
                    .w_full()
                    .min_w(px(0.))
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .text_size(px(13.))
                    .line_height(px(19.5))
                    .text_color(colors.text_secondary)
                    .child(div().flex_1().min_w(px(0.)).truncate().child(transfer_info))
                    .children(percent_text.map(|value| div().flex_none().child(value))),
            )
        })
        .when(!model.children.is_empty(), |card| {
            let id = model.id.clone();
            let done = model.children.iter().filter(|child| child.status.as_ref() == "completed").count();
            let label = t!("Tasks.workflow_items", done = done, total = model.children.len());
            let chevron = if children_expanded { lucide_gpui::icon!(chevron_down) } else { lucide_gpui::icon!(chevron_right) };
            card.child(h_stack().child(
                crate::ui::components::button::command(colors, ("task-disclose", stable_id), false)
                    .debug_selector(|| format!("task-disclose-{}", model.id))
                    .child(themed_icon(chevron, 14., colors.text_secondary))
                    .child(div().text_size(px(13.)).text_color(colors.text_secondary).child(label))
                    .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                        if event.standard_click() {
                            if !view.expanded_workflows.remove(&id) {
                                view.expanded_workflows.insert(id.clone());
                            }
                            cx.notify();
                        }
                    }))
            ))
        })
        .when(children_expanded && !model.children.is_empty(), |this| {
            this.child(
                div()
                    .w_full()
                    .mt(px(2.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(model.children.iter().map(|child| {
                        let kind = task_visual_kind(child.stage.code());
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
                                let rate = child.speed_text.as_ref().map(|rate| rate.to_string());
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
                            .debug_selector(|| format!("task-child-{}", child.id))
                            .w_full()
                            .pl(px(child.depth as f32 * 12.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .when(child.depth == 0, |row| {
                                row.pl(px(9.)).border_l_1().border_color(Hsla {
                                    a: 0.16,
                                    ..colors.accent
                                })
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
                                        .id(("task-child-error", stable_task_id(error_id.as_ref())))
                                        .debug_selector(|| format!("task-child-error-{}", error_id))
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
        });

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
            TaskCardMotionKind::Exit => base_card
                .with_animation(
                    ("task-card-motion-exit", stable_task_id(model.id.as_ref())),
                    spring_motion(spring_snappy()),
                    move |card, progress| {
                        let progress = progress.clamp(0.0, 1.0);
                        let fade = 1.0 - progress;
                        let collapsed = fade;
                        card.opacity(fade)
                            .max_h(px(144.0 * collapsed))
                            .p(px(card_padding * collapsed))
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
