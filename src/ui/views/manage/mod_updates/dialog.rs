use super::*;
use crate::core::levilamina::updates::{CheckItem, CheckState};
use crate::ui::components::{dialog, tooltip::Tooltip};

pub(in crate::ui::views::manage) fn render(
    state: &UpdateDialog,
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> AnyElement {
    let dismiss = modal::DismissHandle::new();
    let cancel = ghost_button(
        colors,
        "mod-updates-dismiss",
        match state {
            UpdateDialog::Checking { .. } => t!("common.cancel"),
            _ => t!("common.close"),
        },
    )
    .on_click({
        let view = view.clone();
        move |_, _, cx| {
            let _ = view.update(cx, |this, cx| this.close_mod_updates(cx));
        }
    });
    let (body, action) = match state {
        UpdateDialog::Checking { progress, .. } => {
            let dismiss = dismiss.clone();
            let hide = ghost_button(colors, "mod-updates-hide", t!("LeviLaminaUpdates.hide"))
                .on_click(move |_, _, cx| dismiss.dismiss(cx));
            (render_progress(progress, colors), Some(hide))
        }
        UpdateDialog::Failed(error) => (
            div().text_color(colors.danger).child(error.clone()),
            Some(retry(colors, view.clone())),
        ),
        UpdateDialog::Ready { report, selected } => {
            let action = if !report.updates.is_empty() {
                Some(apply_button(selected, colors, view.clone()))
            } else if !report.failures.is_empty() {
                Some(retry(colors, view.clone()))
            } else {
                None
            };
            (
                render_report(report, selected, colors, view.clone()),
                action,
            )
        }
    };
    let content = dialog::container(colors, px(696.))
        .child(dialog::header(
            colors,
            t!("LeviLaminaUpdates.title"),
            None::<SharedString>,
        ))
        .child(
            div()
                .id("mod-updates-scroll")
                .w_full()
                .min_h(px(0.))
                .max_h(px(400.))
                .overflow_y_scrollbar()
                .px(px(22.))
                .pb(px(14.))
                .child(body),
        )
        .child(dialog::actions(colors, cancel, div().children(action)));
    modal::dismissible_layer(
        content,
        colors.backdrop,
        Rc::new(move |cx| {
            let _ = view.update(cx, |this, cx| {
                this.hide_mod_updates();
                cx.notify();
            });
        }),
        modal::DismissOptions::default().with_handle(dismiss),
    )
    .into_any_element()
}

fn render_progress(progress: &CheckProgress, colors: &ThemeColors) -> Div {
    let total = progress.items.len();
    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .text_size(px(13.))
        .text_color(colors.text_secondary)
        .child(if total == 0 {
            t!("LeviLaminaUpdates.reading")
        } else {
            t!(
                "LeviLaminaUpdates.progress",
                checked = progress.checked,
                total = total
            )
        });
    if total != 0 {
        let fraction = progress.checked as f32 / total as f32;
        content = content.child(
            div()
                .w_full()
                .h(px(4.))
                .flex_none()
                .rounded_full()
                .overflow_hidden()
                .bg(colors.surface_hover)
                .child(
                    div()
                        .w(relative(fraction))
                        .h_full()
                        .rounded_full()
                        .bg(colors.accent),
                ),
        );
    }
    content.child(
        div().flex().flex_col().children(
            progress
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| progress_row(index, item, colors)),
        ),
    )
}

fn progress_row(index: usize, item: &CheckItem, colors: &ThemeColors) -> Stateful<Div> {
    let (icon, label, color) = match item.state {
        CheckState::Queued => (
            lucide_gpui::icon!(clock),
            t!("TaskStage.queued"),
            colors.text_muted,
        ),
        CheckState::Checking => (
            lucide_gpui::icon!(loader_circle),
            t!("LeviLaminaMods.checking"),
            colors.accent,
        ),
        CheckState::Finished => (
            lucide_gpui::icon!(check),
            t!("TaskStage.completed"),
            colors.text_secondary,
        ),
        CheckState::Failed => (
            lucide_gpui::icon!(circle_alert),
            t!("Tasks.status.error"),
            colors.danger,
        ),
    };
    let name = item.id.strip_prefix("github.com/").unwrap_or(&item.id);
    Tooltip::new(item.id.to_string()).attach(
        div()
            .id(("mod-update-item", index))
            .h(px(26.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(svg().path(icon).size(px(14.)).flex_none().text_color(color))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .child(name.to_owned()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(color)
                    .child(label),
            ),
    )
}

fn render_report(
    report: &UpdateReport,
    selected: &[bool],
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> Div {
    let count = report.updates.len();
    let summary = if report.checked == 0 {
        t!("LeviLaminaUpdates.no_registered")
    } else if count == 0 && report.failures.is_empty() {
        t!("LeviLaminaUpdates.no_updates")
    } else if count != 0 {
        t!("LeviLaminaUpdates.found", count = count)
    } else {
        t!("LeviLaminaUpdates.checked", count = report.checked)
    };
    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .text_size(px(13.))
        .text_color(colors.text_secondary)
        .child(
            h_stack()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .pb(px(8.))
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(summary),
                )
                .when(count != 0, |row| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(t!("LeviLaminaUpdates.checked", count = report.checked)),
                    )
                }),
        );
    if count != 0 {
        let all = selected.iter().all(|selected| *selected);
        content = content.child(selection_header(all, colors, view.clone()));
        content =
            content.child(div().flex().flex_col().children(
                report.updates.iter().zip(selected).enumerate().map(
                    |(index, (update, selected))| {
                        update_row(index, update, *selected, colors, view.clone())
                    },
                ),
            ));
    }
    if !report.unavailable.is_empty() {
        content = content.child(
            div()
                .child(t!(
                    "LeviLaminaUpdates.unavailable",
                    count = report.unavailable.len()
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .child(report.unavailable.join(", ")),
                ),
        );
    }
    if !report.failures.is_empty() {
        content = content.child(
            div()
                .text_color(colors.danger)
                .child(t!(
                    "LeviLaminaUpdates.incomplete",
                    count = report.failures.len()
                ))
                .children(report.failures.iter().map(|(package, error)| {
                    div()
                        .text_size(px(12.))
                        .child(format!("{package} · {error}"))
                })),
        );
    }
    content
}

fn selection_header(
    all: bool,
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> Stateful<Div> {
    div()
        .id("mod-updates-select-all")
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(9.))
        .py(px(6.))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(colors.surface_hover)
        .cursor_pointer()
        .child(checkmark(all, colors))
        .child(t!("LeviLaminaUpdates.select_all"))
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.edit_mod_selection(cx, |selected| selected.fill(!all));
            });
        })
}

fn update_row(
    index: usize,
    update: &ModUpdate,
    selected: bool,
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> Div {
    let toggle = div()
        .id(("mod-update-row", index))
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(8.))
        .cursor_pointer()
        .child(checkmark(selected, colors))
        .child(
            div()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text_primary)
                        .child(update.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(colors.text_muted)
                        .child(if update.installed.variant.is_empty() {
                            update.installed.package_id.clone()
                        } else {
                            format!(
                                "{}#{}",
                                update.installed.package_id, update.installed.variant
                            )
                        }),
                ),
        )
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.edit_mod_selection(cx, |selected| {
                    if let Some(checked) = selected.get_mut(index) {
                        *checked = !*checked;
                    }
                });
            });
        });
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(9.))
        .border_b_1()
        .border_color(colors.border)
        .child(toggle)
        .child(
            div()
                .flex_none()
                .text_size(px(12.))
                .child(format!("{} → {}", update.installed.version, update.version)),
        )
        .child(
            div()
                .flex_none()
                .w(px(90.))
                .text_size(px(11.))
                .child("LeviMC"),
        )
        .child(
            div()
                .flex_none()
                .w(px(78.))
                .children(update.release_url.clone().map(|url| {
                    ghost_button(
                        colors,
                        ("mod-update-notes", index),
                        t!("LeviLaminaUpdates.release_notes"),
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url))
                })),
        )
}

fn checkmark(selected: bool, colors: &ThemeColors) -> Div {
    div()
        .flex_none()
        .size(px(16.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(if selected {
            colors.accent
        } else {
            colors.border
        })
        .bg(if selected {
            colors.accent
        } else {
            colors.surface
        })
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |mark| {
            mark.child(
                svg()
                    .path(lucide_gpui::icon!(check))
                    .size(px(12.))
                    .text_color(colors.btn_primary_text),
            )
        })
}

fn apply_button(
    selected: &[bool],
    colors: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> Stateful<Div> {
    let count = selected.iter().filter(|selected| **selected).count();
    primary_button(
        colors,
        "mod-updates-apply",
        t!("LeviLaminaUpdates.apply", count = count),
    )
    .opacity(if count == 0 { 0.55 } else { 1.0 })
    .when(count != 0, |button| {
        button.on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| this.apply_mod_updates(cx));
        })
    })
}

fn retry(colors: &ThemeColors, view: WeakEntity<ManagePageView>) -> Stateful<Div> {
    primary_button(colors, "mod-updates-retry", t!("common.retry")).on_click(move |_, _, cx| {
        let _ = view.update(cx, |this, cx| this.retry_mod_updates(cx));
    })
}
