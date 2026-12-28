//! The standalone developer-tool workspace uses the same grouped detail controls as Settings.
use crate::ui::components::{
    page_shell, scroll::ScrollableElement as _, tabs::section_content_inset,
};
use crate::ui::theme::ThemeColors;
use gpui::{prelude::FluentBuilder as _, *};

pub(super) fn page(
    colors: &ThemeColors,
    width: Pixels,
    title: SharedString,
    version: SharedString,
    tabs: impl IntoElement,
    content: impl IntoElement,
    scroll: bool,
) -> Div {
    let gutter = page_shell::PAGE_INSET_X + section_content_inset(width);
    let compact = width <= px(760.);
    // This is an independent native window: keep its OS window controls instead of a faux
    // main-window title bar or a Back button with no destination.
    let heading = h_stack()
        .flex_none()
        .min_w(px(0.))
        .items_center()
        .gap(px(10.))
        .child(page_shell::detail_title(title))
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .whitespace_nowrap()
                .child(version),
        );
    let content = if scroll {
        div()
            .id("debug-scroll-content")
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .min_w(px(0.))
            .overflow_y_scrollbar()
            .child(
                v_stack()
                    .w_full()
                    .min_w(px(0.))
                    .pt(px(20.))
                    .pb(page_shell::PAGE_INSET_BOTTOM)
                    .child(content),
            )
            .into_any_element()
    } else {
        v_stack()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .w_full()
            .child(content)
            .into_any_element()
    };
    v_stack()
        .size_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .items_center()
        .bg(colors.bg)
        .text_color(colors.text_primary)
        .px(gutter)
        .pt(px(10.))
        .child(
            v_stack()
                .size_full()
                .max_w(page_shell::PAGE_MAX_WIDTH)
                .min_w(px(0.))
                .min_h(px(0.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .w_full()
                        .min_w(px(0.))
                        .gap(px(8.))
                        .when(compact, |row| row.flex_col().items_start().pb(px(8.)))
                        .when(!compact, |row| {
                            row.min_h(px(40.))
                                .items_center()
                                .justify_between()
                                .pb(px(4.))
                        })
                        .border_b_1()
                        .border_color(colors.border)
                        .child(heading)
                        .child(tabs),
                )
                .child(content),
        )
}

pub(super) fn section(
    c: &ThemeColors,
    title: impl Into<SharedString>,
    body: impl IntoElement,
) -> Div {
    page_shell::preference_group(
        title.into(),
        page_shell::preference_surface(c).p(px(13.)).child(body),
    )
}

pub(super) fn line(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    c: &ThemeColors,
) -> Div {
    metric_row(false, label, value, c)
}

/// Dense read-only rows use the standard preference-row text roles and separators; controls keep
/// the full 61-DIP row height. Values wrap instead of being clipped at high scaling.
pub(super) fn metric_row(
    divided: bool,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    c: &ThemeColors,
) -> Div {
    page_shell::preference_row(c, divided)
        .min_h(px(38.))
        .px(px(0.))
        .py(px(8.))
        .items_start()
        .flex_nowrap()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(14.))
                .line_height(px(19.))
                .child(label.into()),
        )
        .child(
            div()
                .max_w(relative(0.65))
                .min_w(px(0.))
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(c.text_secondary)
                .text_align(TextAlign::Right)
                .whitespace_normal()
                .child(value.into()),
        )
}
