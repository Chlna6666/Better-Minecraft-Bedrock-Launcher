use super::*;
use crate::ui::components::{button::command, icon::themed_icon, page_shell::page_title};
use crate::ui::navigation::{self, AppRoute};
use crate::ui::views::tasks::{TaskCardMotionKind, TaskCardViewModel, TaskFilter, TasksPageView};

fn loading_state(c: &ThemeColors) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .text_color(task_text_secondary(c))
        .child(t!("common.loading"))
        .into_any_element()
}

fn empty_state(
    c: &ThemeColors,
    filtered: bool,
    cx: &mut Context<TasksPageView>,
) -> AnyElement {
    let (icon, message, button_id, action) = if filtered {
        (
            lucide_gpui::icon!(list_filter),
            t!("Tasks.empty_filtered"),
            "tasks-show-all",
            t!("Tasks.show_all"),
        )
    } else {
        (
            lucide_gpui::icon!(inbox),
            t!("Dock.no_tasks"),
            "tasks-browse-explore",
            t!("Tasks.browse_downloads"),
        )
    };
    v_stack()
        .w_full()
        .items_center()
        .px(px(20.))
        .py(px(48.))
        .gap(px(9.))
        .child(themed_icon(icon, 30., c.text_secondary))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.5))
                .text_color(c.text_secondary)
                .child(message),
        )
        .child(
            command(c, button_id, false)
                .child(action)
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.standard_click() {
                        this.select_filter(TaskFilter::All, cx);
                        if !filtered {
                            navigation::set_route(cx, AppRoute::Download);
                        }
                    }
                })),
        )
        .into_any_element()
}

fn status_filters(c: &ThemeColors, this: &TasksPageView, cx: &mut Context<TasksPageView>) -> Div {
    h_stack()
        .items_center()
        .flex_wrap()
        .p(px(3.))
        .rounded(px(10.))
        .bg(c.surface)
        .children(
            TaskFilter::OPTIONS
                .into_iter()
                .enumerate()
                .map(|(index, filter)| {
                    let label = match filter {
                        TaskFilter::All => t!("common.all"),
                        TaskFilter::Running => SharedString::from(
                            t!("Tasks.status.running")
                                .trim_end_matches(['.', '…'])
                                .to_owned(),
                        ),
                        TaskFilter::Paused => t!("Tasks.status.paused"),
                        TaskFilter::Completed => t!("Tasks.status.completed"),
                        TaskFilter::Cancelled => t!("Tasks.status.cancelled"),
                    };
                    let selected = this.filter == filter;
                    div()
                        .id(("tasks-status-filter", index))
                        .h(px(30.))
                        .px(px(12.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .tab_index(0)
                        .text_size(px(13.))
                        .text_color(if selected {
                            c.text_primary
                        } else {
                            c.text_secondary
                        })
                        .when(selected, |pill| {
                            pill.bg(c.paper)
                                .shadow(vec![BoxShadow {
                                    color: Hsla::black().alpha(0.13),
                                    offset: point(px(0.), px(1.)),
                                    blur_radius: px(5.),
                                    spread_radius: px(0.),
                                }])
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!selected, |pill| {
                            pill.hover(|style| style.bg(c.surface_hover))
                        })
                        .focus_visible(|style| style.text_color(c.accent_text).underline())
                        .active(|style| style.opacity(0.78))
                        .child(label)
                        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if event.standard_click() {
                                this.select_filter(filter, cx);
                            }
                        }))
                }),
        )
}

fn task_list(
    c: &ThemeColors,
    this: &TasksPageView,
    compact: bool,
    cx: &mut Context<TasksPageView>,
) -> AnyElement {
    let mut entries: Vec<(&TaskCardViewModel, Option<TaskCardMotionKind>)> = this
        .render_model
        .active
        .iter()
        .chain(this.render_model.finished.iter())
        .map(|item| (item, this.task_motion_kind(item.id.as_ref())))
        .collect();

    for transition_card in this.transition_cards() {
        if entries
            .iter()
            .any(|(item, _)| item.id == transition_card.model.id)
        {
            continue;
        }
        entries.push((&transition_card.model, Some(transition_card.motion)));
    }
    if entries.is_empty() {
        return empty_state(c, this.render_model.filtered_empty, cx);
    }
    entries.sort_by(|(left, _), (right, _)| {
        right
            .started_at_unix
            .cmp(&left.started_at_unix)
            .then_with(|| left.id.cmp(&right.id))
    });
    v_stack()
        .w_full()
        .gap(px(18.))
        .children(entries.into_iter().map(|(model, motion)| {
            super::card::render(c, model, motion, compact, this.expanded_workflows.contains(&model.id), cx).into_any_element()
        }))
        .into_any_element()
}

pub(super) fn render(
    c: ThemeColors,
    this: &TasksPageView,
    window: &mut Window,
    cx: &mut Context<TasksPageView>,
) -> impl IntoElement {
    let width = window.viewport_size().width;
    let compact = width <= px(760.);
    let gutter = if compact {
        px(18.)
    } else {
        (width * 0.031_f32).clamp(px(24.), px(64.))
    };
    let inset = gutter - crate::ui::components::page_shell::PAGE_INSET_X;
    let can_clear = matches!(this.filter, TaskFilter::All | TaskFilter::Completed)
        && this.has_clearable_completed();
    let header = v_stack()
        .w_full()
        .px(inset)
        .pt(px(20.))
        .pb(px(20.))
        .gap(px(16.))
        .child(page_title(t!("Tasks.title")).text_color(task_text_main(&c)))
        .child(
            h_stack()
                .w_full()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(status_filters(&c, this, cx))
                .when(can_clear, |row| {
                    row.child(
                        command(&c, "tasks-clear-completed", false)
                            .flex_none()
                            .child(themed_icon(
                                lucide_gpui::icon!(trash_2),
                                15.,
                                c.text_primary,
                            ))
                            .child(t!("Tasks.clear_completed"))
                            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                if event.standard_click() {
                                    this.prompt_clear_completed(cx);
                                }
                            })),
                    )
                }),
        );

    let list = if this.render_model.loading {
        loading_state(&c)
    } else {
        task_list(&c, this, compact, cx)
    };
    let content = div()
        .id("tasks-list")
        .flex_1()
        .min_h(px(0.))
        .px(inset)
        .overflow_y_scrollbar()
        .child(list);

    div()
        .size_full()
        .relative()
        .child(page_shell(
            v_stack().size_full().child(header).child(content),
            &c,
        ))
        .into_any_element()
}
