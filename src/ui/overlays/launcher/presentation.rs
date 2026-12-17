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

pub(crate) fn summary(colors: &ThemeColors, data: LaunchSummary) -> Div {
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
        .items_center()
        .gap(px(18.))
        .text_center()
        .child(
            h_stack().h(px(73.)).flex_none().justify_center().child(
                img(artwork)
                    .size(px(68.))
                    .flex_none()
                    .rounded(px(14.))
                    .object_fit(ObjectFit::Contain),
            ),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .text_size(px(20.))
                .line_height(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(folder.clone()),
        )
        .child(
            h_stack()
                .w_full()
                .min_w(px(0.))
                .justify_center()
                .items_center()
                .gap(px(7.))
                .flex_wrap()
                .text_size(px(13.))
                .line_height(px(23.))
                .text_color(colors.text_secondary)
                .children((!version.is_empty()).then(|| version.clone()))
                .children(
                    (!version.is_empty() && !kind.is_empty()).then(|| SharedString::from("·")),
                )
                .children((!kind.is_empty()).then(|| kind.clone())),
        )
        .when(running || phase == LaunchPhase::Completed, |summary| {
            let fill = if phase == LaunchPhase::Completed {
                1.
            } else {
                percent.unwrap_or(0.) / 100.
            };
            summary.child(
                div()
                    .w_full()
                    .h(px(7.))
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
                .items_center()
                .justify_center()
                .gap(px(7.))
                .text_size(px(13.))
                .line_height(px(23.))
                .text_color(match phase {
                    LaunchPhase::Completed => colors.stat_green_text,
                    LaunchPhase::Error => colors.danger,
                    _ => colors.text_secondary,
                })
                .child(div().min_w(px(0.)).truncate().child(phase_label))
                .when_some(percent.filter(|_| running), |row, value| {
                    row.child(div().flex_none().child(format!("{value:.0}%")))
                }),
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
        .flex_none()
        .items_center()
        .justify_end()
        .flex_wrap()
        .px(px(22.))
        .py(px(15.))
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
                .pb(px(18.))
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
        .occlude()
        .child(header)
        .child(body_scroll)
        .child(footer)
}
