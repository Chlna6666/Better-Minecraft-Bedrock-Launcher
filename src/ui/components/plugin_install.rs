//! Native plugin review used by the catalog and the isolated settings preview.
//! Only the permission body scrolls and crossfades. Identity and actions stay put.
use gpui::*;

use super::{dialog, icon::themed_icon, scroll::ScrollableElement as _, tooltip::Tooltip};
use crate::ui::theme::ThemeColors;

pub(crate) struct Header {
    pub title: SharedString,
    pub icon: AnyElement,
    pub name: SharedString,
    pub metadata: SharedString,
}

fn identity(colors: &ThemeColors, header: Header) -> Div {
    let name = Tooltip::new(header.name.clone()).attach(
        div()
            .id("plugin-review-name")
            .truncate()
            .text_size(px(16.))
            .line_height(px(21.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(header.name),
    );
    let metadata = Tooltip::new(header.metadata.clone()).attach(
        div()
            .id("plugin-review-publisher")
            .truncate()
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(colors.text_secondary)
            .child(header.metadata),
    );
    h_stack()
        .min_w(px(0.))
        .flex_none()
        .items_center()
        .gap(px(12.))
        .pb(px(16.))
        .child(header.icon)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(name)
                .child(metadata),
        )
}

pub(crate) fn permissions(
    colors: &ThemeColors,
    heading: SharedString,
    explanation: SharedString,
) -> Div {
    v_stack().w_full().min_w(px(0.)).flex_none().child(
        v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(4.))
            .pb(px(12.))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(notice(colors, explanation)),
    )
}

pub(crate) fn permission_row(
    colors: &ThemeColors,
    icon: &'static str,
    label: SharedString,
    value: impl IntoElement,
) -> Div {
    // Wrap the *whole* value below the label when two readable columns no
    // longer fit. Rules and hostnames are never truncated or hidden in a badge.
    h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .min_h(px(44.))
        .py(px(10.))
        .flex_wrap()
        .gap(px(6.))
        .items_start()
        .border_t_1()
        .border_color(colors.border)
        .child(
            h_stack()
                .w(px(164.))
                .max_w_full()
                .min_w(px(0.))
                .items_start()
                .gap(px(9.))
                .child(div().mt(px(2.)).flex_none().child(themed_icon(
                    icon,
                    16.,
                    colors.text_secondary,
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                ),
        )
        .child(
            div()
                .flex_grow()
                .flex_basis(px(180.))
                .min_w(px(0.))
                .max_w_full()
                .child(value),
        )
}

pub(crate) fn notice(colors: &ThemeColors, text: SharedString) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .whitespace_normal()
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(colors.text_secondary)
        .child(text)
}

pub(crate) fn failure(colors: &ThemeColors, message: SharedString, reason: String) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(10.))
        .pt(px(14.))
        .pb(px(8.))
        .items_start()
        .border_t_1()
        .border_color(colors.border)
        .child(div().mt(px(1.)).flex_none().child(themed_icon(
            lucide_gpui::icon!(shield_alert),
            18.,
            colors.danger,
        )))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.danger)
                        .child(message),
                )
                .child(notice(colors, reason.into())),
        )
}

pub(crate) fn shell(
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    header: Header,
    body: impl IntoElement,
    cancel: impl IntoElement,
    confirm: impl IntoElement,
    close: impl Fn(&mut App) + 'static,
) -> Div {
    let inset = px(if viewport.width < px(500.) { 16. } else { 24. });
    let width = px(528.).min((viewport.width - px(32.)).max(px(0.)));
    dialog::container(colors, width)
        .max_h(viewport.height * 0.90)
        .child(dialog::title_bar(colors, header.title.clone(), close).pl(inset))
        .child(identity(colors, header).px(inset))
        .child(
            div()
                .id("plugin-review-scroll")
                .min_h(px(0.))
                .min_w(px(0.))
                .flex_shrink()
                .px(inset)
                .pb(px(10.))
                .overflow_y_scrollbar()
                .child(body),
        )
        .child(dialog::actions(colors, cancel, confirm).px(inset))
}
