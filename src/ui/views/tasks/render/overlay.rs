use super::*;
use crate::ui::components::{button, dialog, icon::themed_icon, modal};
use crate::ui::state::i18n::I18n;
use crate::ui::views::tasks::TaskConfirmAction;
use std::rc::Rc;

pub fn render_overlay(
    colors: &ThemeColors,
    view: &Entity<TasksPageView>,
    cx: &App,
) -> Option<AnyElement> {
    let i18n = cx.global::<I18n>();
    let prompt = view.read_with(cx, |this, _| this.confirm_dialog.clone());
    let Some(prompt) = prompt else {
        let snapshot = view.read_with(cx, |this, _| {
            this.details_task
                .as_ref()
                .and_then(|id| this.task_snapshots.get(id.as_ref()))
                .cloned()
        })?;
        return Some(render_task_details(colors, view, &snapshot));
    };
    let dismiss_entity = view.downgrade();
    let confirm_entity = view.downgrade();
    let task_id = prompt.task_id;
    let action = prompt.action;
    let cancelling = matches!(&action, TaskConfirmAction::CancelTask);
    let danger = cancelling || matches!(&action, TaskConfirmAction::RemoveTask);
    let confirm_label = if cancelling {
        t!("Tasks.confirm_cancel")
    } else {
        t!("common.confirm")
    };
    Some(dialog::confirm_dialog(
        i18n,
        colors,
        prompt.title,
        prompt.description,
        confirm_label,
        danger,
        false,
        modal::DismissHandle::default(),
        Rc::new(move |app| {
            let _ = dismiss_entity.update(app, |this, cx| this.close_confirm(cx));
        }),
        move |_event, _window, app| {
            let task_id = task_id.clone();
            let action = action.clone();
            let _ = confirm_entity.update(app, move |this, cx| {
                this.perform_confirm_action(task_id, action, cx);
            });
        },
    ))
}

fn render_task_details(
    colors: &ThemeColors,
    view: &Entity<TasksPageView>,
    task: &crate::tasks::task_manager::TaskSnapshot,
) -> AnyElement {
    use crate::utils::format_bytes::format as format_bytes;
    let kind = task_visual_kind(task.stage.code());
    let unknown = t!("common.unknown");
    let progress = task
        .percent
        .filter(|percent| percent.is_finite())
        .map(|percent| format!("{:.1}%", percent.clamp(0., 100.)).into())
        .unwrap_or_else(|| unknown.clone());
    // For workflows, total may count steps, chunks, or records rather than bytes.
    let size = if task.task_type == crate::tasks::task_manager::TaskType::Transfer {
        task.total
            .map(|total| format_bytes(total).into())
            .unwrap_or_else(|| unknown.clone())
    } else {
        unknown.clone()
    };
    let threads = task
        .visualization
        .as_ref()
        .and_then(|vis| {
            vis.worker_total.map(|total| {
                vis.worker_active
                    .map_or_else(|| total.to_string(), |active| format!("{active} / {total}"))
            })
        })
        .map(SharedString::from)
        .unwrap_or_else(|| unknown.clone());
    let folder = crate::core::curseforge::export::completed_folder(
        task.id.as_ref(),
        task.status.as_ref(),
        task.message.as_deref(),
    );
    let destination = folder
        .as_ref()
        .map(|path| SharedString::from(path.to_string_lossy().into_owned()))
        .unwrap_or(unknown);
    let status = match task.status.as_ref() {
        "queued" => t!("Tasks.status.queued"),
        "pausing" => t!("Tasks.status.pausing"),
        "paused" => t!("Tasks.status.paused"),
        "cancelling" => t!("Tasks.status.cancelling"),
        "completed" => t!("Tasks.status.completed"),
        "cancelled" => t!("Tasks.status.cancelled"),
        "error" => t!("Tasks.status.error"),
        _ => t!("Tasks.status.running"),
    };
    let title = if task.generic_title {
        task.detail.clone().unwrap_or_else(|| task.title.clone())
    } else {
        task.title.clone()
    };
    let fields = [
        (t!("Tasks.detail_progress"), progress),
        (t!("Tasks.detail_total"), size),
        (t!("Tasks.detail_workers"), threads),
        (t!("Tasks.detail_location"), destination),
    ];
    let handle = modal::DismissHandle::new();
    let title_close = handle.clone();
    let footer_close = handle.clone();
    let target = view.downgrade();
    let settings_target = target.clone();
    let remove_target = target.clone();
    let task_id = task.id.clone();
    let message = if folder.is_none() {
        task.message
            .as_ref()
            .map(|message| SharedString::from(message.clone()))
    } else {
        None
    };
    let system = colors.system_actions();
    let content = task_detail_body(colors, kind, title.into(), status, fields)
        .children(message.map(|message| {
            div()
                .text_size(px(13.))
                .text_color(if task.status.as_ref() == "error" {
                    colors.danger
                } else {
                    colors.text_secondary
                })
                .child(message)
        }))
        .when(folder.is_some() || task.is_terminal(), |body| {
            body.child(
                h_stack()
                    .gap(px(8.))
                    .flex_wrap()
                    .children(folder.map(|folder| {
                        button::command(colors, "task-details-open-directory", false)
                            .child(themed_icon(
                                lucide_gpui::icon!(folder_open),
                                16.,
                                colors.text_primary,
                            ))
                            .child(t!("CurseForge.open_download_folder"))
                            .on_click(move |event, _, cx| {
                                if event.standard_click() {
                                    crate::ui::views::settings::open_managed_download_folder(
                                        folder.clone(),
                                        false,
                                        cx,
                                    );
                                }
                            })
                    }))
                    .when(task.is_terminal(), |row| {
                        row.child(
                            button::ghost_control(colors, "task-details-remove-record")
                                .child(themed_icon(
                                    lucide_gpui::icon!(trash_2),
                                    16.,
                                    colors.text_primary,
                                ))
                                .child(t!("Tasks.remove_record"))
                                .on_click(move |event, _, cx| {
                                    if event.standard_click() {
                                        let id = task_id.clone();
                                        let _ = remove_target.update(cx, |this, cx| {
                                            this.close_task_details(cx);
                                            this.open_confirm(
                                                id,
                                                t!("Tasks.remove_record"),
                                                t!("Tasks.remove_record_description"),
                                                TaskConfirmAction::RemoveTask,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                        )
                    }),
            )
        });
    let card = task_detail_card(
        colors,
        content,
        move |cx| title_close.dismiss(cx),
        button::secondary_button(&system, "task-details-close", t!("common.close"))
            .h(px(34.))
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    footer_close.dismiss(cx);
                }
            }),
        button::command(colors, "task-details-download-options", false)
            .child(themed_icon(
                lucide_gpui::icon!(settings),
                16.,
                colors.text_primary,
            ))
            .child(t!("Tasks.detail_download_settings"))
            .h(px(34.))
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    let _ = settings_target.update(cx, |this, cx| this.close_task_details(cx));
                    crate::ui::views::settings::open_download_preferences(cx);
                }
            }),
    );
    modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(move |cx| {
            let _ = target.update(cx, |this, cx| this.close_task_details(cx));
        }),
        modal::DismissOptions::default().with_handle(handle),
    )
}

fn task_detail_body(
    colors: &ThemeColors,
    kind: TaskVisualKind,
    title: SharedString,
    status: SharedString,
    fields: [(SharedString, SharedString); 4],
) -> Stateful<Div> {
    v_stack()
        .id("task-details-scroll")
        .flex_shrink()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .px(px(24.))
        .pt(px(6.))
        .pb(px(18.))
        .child(
            h_stack()
                .min_h(px(62.))
                .items_center()
                .gap(px(12.))
                .px(px(8.))
                .child(task_tile(kind, colors))
                .child(
                    v_stack()
                        .min_w(px(0.))
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(colors.text_secondary)
                                .child(status),
                        ),
                ),
        )
        .children(
            fields
                .into_iter()
                .enumerate()
                .map(|(index, (label, value))| {
                    h_stack()
                        .min_h(px(52.))
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .when(index != 0, |row| {
                            row.border_t_1().border_color(colors.border)
                        })
                        .child(div().flex_none().text_size(px(13.)).child(label))
                        .child(
                            div()
                                .min_w(px(0.))
                                .text_size(px(13.))
                                .text_color(colors.text_secondary)
                                .truncate()
                                .child(value),
                        )
                }),
        )
}

fn task_detail_card(
    colors: &ThemeColors,
    content: impl IntoElement,
    close_title: impl Fn(&mut App) + 'static,
    close_footer: impl IntoElement,
    download_settings: impl IntoElement,
) -> Div {
    dialog::container(colors, px(472.))
        .child(dialog::title_bar(
            colors,
            t!("Tasks.detail_title"),
            close_title,
        ))
        .child(content)
        .child(dialog::actions(colors, close_footer, download_settings))
}

pub(crate) fn preview_task_details(
    c: &ThemeColors,
    backdrop: Hsla,
    close: impl Fn(&mut App) + 'static,
    settings: impl Fn(&mut App) + 'static,
) -> AnyElement {
    let handle = modal::DismissHandle::new();
    let title = handle.clone();
    let footer = handle.clone();
    let content = task_detail_body(
        c,
        task_visual_kind("downloading"),
        "Minecraft Preview 1.26.0.28".into(),
        t!("Tasks.status.paused"),
        [
            (t!("Tasks.detail_progress"), "64%".into()),
            (t!("Tasks.detail_total"), "1.31 GB".into()),
            (t!("Tasks.detail_workers"), "8".into()),
            (t!("Tasks.detail_location"), "BMCBL / downloads".into()),
        ],
    );
    let card = task_detail_card(
        c,
        content,
        move |cx| title.dismiss(cx),
        button::secondary_button(
            &c.system_actions(),
            "preview-task-detail-close",
            t!("common.close"),
        )
        .h(px(34.))
        .on_click(move |_, _, cx| footer.dismiss(cx)),
        button::command(c, "preview-task-download-settings", false)
            .child(themed_icon(
                lucide_gpui::icon!(settings),
                16.,
                c.text_primary,
            ))
            .child(t!("Tasks.detail_download_settings"))
            .h(px(34.))
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    settings(cx);
                }
            }),
    );
    modal::dismissible_layer(
        card,
        backdrop,
        Rc::new(close),
        modal::DismissOptions::default().with_handle(handle),
    )
}
