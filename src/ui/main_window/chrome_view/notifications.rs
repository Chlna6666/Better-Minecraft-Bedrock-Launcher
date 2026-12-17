use crate::tasks::task_manager::{self, TaskSnapshot};
use crate::ui::components::{
    button::selectable, dialog, icon::themed_icon, modal, scroll::ScrollableElement as _,
};
use crate::ui::navigation::{self, AppRoute};
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;

use super::{Panel, chrome};

fn close(cx: &mut App) {
    chrome::show(Panel::Closed, cx);
}

#[derive(Clone, Copy)]
enum Target {
    Update,
    Task,
    Guide,
}

struct Notice {
    glyph: &'static str,
    ink: Hsla,
    tile: Hsla,
    title: SharedString,
    note: SharedString,
    target: Target,
}

fn row(
    c: &ThemeColors,
    id: usize,
    notice: Notice,
    separated: bool,
    action: Rc<dyn Fn(Target, &mut App)>,
) -> Div {
    let link = c.system_actions().accent_text;
    let target = notice.target;
    h_stack()
        .w_full()
        .min_h(px(76.))
        .px(px(8.))
        .items_center()
        .gap(px(14.))
        .when(separated, |row| row.border_t_1().border_color(c.border))
        .child(
            center()
                .size(px(46.))
                .rounded(px(14.))
                .flex_none()
                .bg(notice.tile)
                .child(themed_icon(notice.glyph, 19., notice.ink)),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(notice.title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .truncate()
                        .child(notice.note),
                ),
        )
        .child(
            selectable(c, ("notice-view", id))
                .rounded(px(7.))
                .px(px(7.))
                .h(px(32.))
                .flex()
                .items_center()
                .gap(px(3.))
                .text_size(px(13.))
                .text_color(link)
                .child(match target {
                    Target::Guide => t!("AccountNotifications.guide_action"),
                    _ => t!("AccountNotifications.view"),
                })
                .child(themed_icon(lucide_gpui::icon!(chevron_right), 14., link))
                .on_click(move |ev, _, cx| {
                    if ev.standard_click() {
                        action(target, cx);
                    }
                }),
        )
}

fn task_notice(c: &ThemeColors, task: &TaskSnapshot) -> Notice {
    let (glyph, ink, tile, note) = match task.status.as_ref() {
        "completed" => (
            lucide_gpui::icon!(circle_check),
            c.stat_green_text,
            c.stat_green_bg,
            t!("Tasks.status.completed"),
        ),
        "cancelled" => (
            lucide_gpui::icon!(circle_minus),
            c.text_secondary,
            c.surface,
            t!("Tasks.status.cancelled"),
        ),
        "error" => (
            lucide_gpui::icon!(circle_alert),
            c.danger,
            c.danger.alpha(0.10),
            t!("Tasks.status.error"),
        ),
        "paused" => (
            lucide_gpui::icon!(pause),
            c.text_secondary,
            c.surface,
            t!("Tasks.status.paused"),
        ),
        "pausing" => (
            lucide_gpui::icon!(pause),
            c.text_secondary,
            c.surface,
            t!("Tasks.status.pausing"),
        ),
        "cancelling" => (
            lucide_gpui::icon!(circle_minus),
            c.text_secondary,
            c.surface,
            t!("Tasks.status.cancelling"),
        ),
        "queued" => (
            lucide_gpui::icon!(clock_3),
            c.text_secondary,
            c.surface,
            t!("Tasks.status.queued"),
        ),
        _ => (
            lucide_gpui::icon!(activity),
            c.accent_text,
            c.accent_wash,
            t!("Tasks.status.running"),
        ),
    };
    let title = if task.generic_title {
        task.detail.clone().unwrap_or_else(|| task.title.clone())
    } else {
        task.title.clone()
    };
    Notice {
        glyph,
        ink,
        tile,
        title: title.into(),
        note,
        target: Target::Task,
    }
}

fn update_notice(c: &ThemeColors, version: SharedString) -> Notice {
    let accent = c.system_actions();
    Notice {
        glyph: lucide_gpui::icon!(arrow_down_to_line),
        ink: accent.accent_text,
        tile: accent.accent_wash,
        title: t!("AccountNotifications.update"),
        note: version,
        target: Target::Update,
    }
}

fn guide_notice(c: &ThemeColors) -> Notice {
    let accent = c.system_actions();
    Notice {
        glyph: lucide_gpui::icon!(compass),
        ink: accent.accent_text,
        tile: accent.accent_wash,
        title: t!("AccountNotifications.guide"),
        note: t!("AccountNotifications.guide_hint"),
        target: Target::Guide,
    }
}

// Both real notifications and the gallery call this same shell. The data and
// button dispatch are the only differences between the two modes.
fn shell(
    c: &ThemeColors,
    backdrop: Hsla,
    entries: Vec<Notice>,
    on_close: fn(&mut App),
    action: Rc<dyn Fn(Target, &mut App)>,
) -> AnyElement {
    let dismiss = modal::DismissHandle::new();
    let top = dismiss.clone();
    let list = v_stack().w_full().min_w(px(0.)).children(
        entries
            .into_iter()
            .enumerate()
            .map(|(i, entry)| row(c, i, entry, i > 0, action.clone())),
    );
    let frame = dialog::container(c, px(472.))
        .child(dialog::title_bar(
            c,
            t!("AccountNotifications.title"),
            move |cx| top.dismiss(cx),
        ))
        .child(
            div()
                .id("account-notifications-scroll")
                .min_h(px(0.))
                .px(px(24.))
                .pt(px(6.))
                .pb(px(22.))
                .overflow_y_scrollbar()
                .child(list),
        );
    modal::dismissible_layer(
        frame,
        backdrop,
        Rc::new(on_close),
        modal::DismissOptions::default().with_handle(dismiss),
    )
}

pub(super) fn panel(c: &ThemeColors, _: Pixels, cx: &App) -> AnyElement {
    let update = cx.global::<UpdateState>().available.as_ref();
    let snapshots = task_manager::render_snapshots_limited(4, 8, 8);
    let mut tasks = snapshots.active;
    tasks.extend(snapshots.finished);
    tasks.sort_by(|left, right| {
        right
            .last_update_unix
            .cmp(&left.last_update_unix)
            .then_with(|| right.sequence.cmp(&left.sequence))
    });
    tasks.truncate(8);
    let entries = update
        .into_iter()
        .map(|release| update_notice(c, format!("BMCBL · {}", release.tag).into()))
        .chain(tasks.iter().map(|task| task_notice(c, task)))
        .chain(std::iter::once(guide_notice(c)))
        .collect();
    shell(
        c,
        c.backdrop,
        entries,
        close,
        Rc::new(|target, cx| {
            close(cx);
            match target {
                Target::Update => cx.update_global(|state: &mut UpdateState, _| {
                    state.request_open_modal(std::time::Instant::now())
                }),
                Target::Task => navigation::set_route(cx, AppRoute::Tasks),
                Target::Guide => crate::ui::onboarding::reopen(cx),
            }
        }),
    )
}

pub(crate) fn notification_preview(
    c: &ThemeColors,
    backdrop: Hsla,
    on_close: fn(&mut App),
    action: impl Fn(usize, &mut App) + 'static,
) -> AnyElement {
    let entries = vec![
        update_notice(c, "BMCBL · 0.2.4".into()),
        Notice {
            glyph: lucide_gpui::icon!(circle_check),
            ink: c.stat_green_text,
            tile: c.stat_green_bg,
            title: t!("AccountNotifications.example_backup"),
            note: "11:20".into(),
            target: Target::Task,
        },
        guide_notice(c),
    ];
    shell(
        c,
        backdrop,
        entries,
        on_close,
        Rc::new(move |target, cx| {
            action(
                match target {
                    Target::Update => 38,
                    Target::Task => 27,
                    Target::Guide => 2,
                },
                cx,
            )
        }),
    )
}
