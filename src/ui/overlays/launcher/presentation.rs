//! View-only launch modal building blocks, shared by real tasks and isolated gallery fixtures.
use crate::ui::components::{button::icon_action, tooltip::Tooltip};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LaunchPhase {
    Running,
    Completed,
    Cancelled,
    Error,
}

pub(crate) struct LaunchSummary {
    pub(crate) artwork: ImageSource,
    pub(crate) folder: SharedString,
    pub(crate) version: SharedString,
    pub(crate) kind: SharedString,
    pub(crate) phase: LaunchPhase,
    pub(crate) phase_label: SharedString,
    pub(crate) percent: Option<f64>,
    pub(crate) result: Option<SharedString>,
}

pub(crate) fn header(colors: &ThemeColors, close: impl Fn(&mut App) + 'static) -> Div {
    h_stack()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .pl(px(24.))
        .pr(px(18.))
        .pt(px(16.))
        .pb(px(14.))
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_size(px(18.))
                .line_height(px(25.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("TopNav.launch_game")),
        )
        .child(
            Tooltip::new(t!("common.close")).attach(
                icon_action(colors, "launcher-dismiss", lucide_gpui::icon!(x))
                    .size(px(28.))
                    .rounded_full()
                    .flex_none()
                    .bg(colors.surface)
                    .on_click(move |_, _, cx| close(cx)),
            ),
        )
}

pub(crate) fn summary(
    colors: &ThemeColors,
    data: LaunchSummary,
    disclosure: Option<Stateful<Div>>,
) -> Div {
    let LaunchSummary {
        artwork,
        folder,
        version,
        kind,
        phase,
        phase_label,
        percent,
        result,
    } = data;
    let running = phase == LaunchPhase::Running;
    v_stack()
        .w_full()
        .flex_none()
        .gap(px(10.))
        .child(
            h_stack().w_full().items_center().gap(px(12.))
                .child(img(artwork).size(px(44.)).flex_none().rounded(px(9.)).object_fit(ObjectFit::Contain))
                .child(v_stack().flex_1().min_w(px(0.)).gap(px(2.))
                    .child(div().w_full().text_size(px(17.)).line_height(px(23.))
                        .font_weight(FontWeight::SEMIBOLD).truncate().child(folder))
                    .child(h_stack().items_center().flex_wrap().gap(px(6.))
                        .text_size(px(12.)).line_height(px(17.)).text_color(colors.text_secondary)
                        .children((!version.is_empty()).then(|| version.clone()))
                        .children((!version.is_empty() && !kind.is_empty()).then(|| SharedString::from("·")))
                        .children((!kind.is_empty()).then_some(kind)))),
        )
        .when((running && percent.is_some()) || phase == LaunchPhase::Completed, |summary| {
            let fill = if phase == LaunchPhase::Completed {
                1.
            } else {
                percent.unwrap_or(0.) / 100.
            };
            summary.child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(colors.progress_track)
                    .child(
                        div()
                            .w(relative(fill as f32))
                            .h_full()
                            .rounded_full()
                            .bg(colors.accent),
                    ),
            )
        })
        .child(
            h_stack()
                .w_full()
                .min_w(px(0.))
                .debug_selector(|| "launch-task-status".into())
                .items_center()
                .gap(px(8.))
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(match phase {
                    LaunchPhase::Completed => colors.stat_green_text,
                    LaunchPhase::Error => colors.danger,
                    _ => colors.text_secondary,
                })
                .child(
                    h_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .items_center()
                        .gap(px(8.))
                        .child(div().min_w(px(0.)).truncate().child(phase_label))
                        .when_some(percent.filter(|_| running), |row, value| {
                            row.child(div().flex_none().child(format!("{value:.0}%")))
                        }),
                )
                .children(disclosure),
        )
        .when_some(result, |summary, message| {
            summary.child(
                div()
                    .w_full()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(colors.text_secondary)
                    .whitespace_normal()
                    .child(message),
            )
        })
}

pub(crate) fn footer(colors: &ThemeColors) -> Div {
    h_stack()
        .debug_selector(|| "launch-task-footer".into())
        .flex_none()
        .items_center()
        .justify_end()
        .flex_wrap()
        .px(px(20.))
        .py(px(10.))
        .gap(px(9.))
        .border_t_1()
        .border_color(colors.border)
}

pub(crate) fn body_scroll(content: impl IntoElement) -> Stateful<Div> {
    div()
        .id("launch-dialog-body")
        .min_h(px(0.))
        .flex_shrink()
        .overflow_y_scroll()
        .child(
            v_stack()
                .w_full()
                .min_w(px(0.))
                .px(px(24.))
                .pt(px(6.))
                .pb(px(12.))
                .gap(px(8.))
                .child(content),
        )
}

pub(crate) fn card(
    colors: &ThemeColors,
    header: impl IntoElement,
    body_scroll: impl IntoElement,
    footer: impl IntoElement,
) -> Div {
    crate::ui::components::dialog::container(colors, px(472.))
        .debug_selector(|| "launch-task-paper".into())
        .text_color(colors.text_primary)
        .occlude()
        .child(header)
        .child(body_scroll)
        .child(footer)
}
