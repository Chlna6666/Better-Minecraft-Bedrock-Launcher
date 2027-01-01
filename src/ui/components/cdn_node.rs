//! The standalone GDK node chooser and its offline design specimen.
use super::{button, icon::themed_icon};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) fn row(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    title: SharedString,
    detail: Option<SharedString>,
    separated: bool,
    selected: bool,
    enabled: bool,
) -> Stateful<Div> {
    let row = if enabled {
        button::selectable(colors, id)
    } else {
        div().id(id).text_color(colors.text_secondary)
    };
    row.w_full()
        .min_w(px(0.))
        .min_h(px(52.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(15.))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .when(separated, |row| {
            row.border_t_1().border_color(colors.border)
        })
        .child(themed_icon(
            if !enabled && detail.is_some() { lucide_gpui::icon!(circle_x) } else { lucide_gpui::icon!(network) },
            18.,
            if enabled { colors.text_primary } else { colors.text_muted },
        ).flex_none())
        .child(div().flex_1().min_w(px(0.)).truncate().child(title))
        .children(detail.map(|label| {
            div()
                .flex_none()
                .text_color(colors.text_secondary)
                .child(label)
        }))
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |slot| {
                    slot.child(themed_icon(
                        lucide_gpui::icon!(check),
                        16.,
                        colors.text_primary,
                    ))
                }),
        )
}

pub(crate) fn retest_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: SharedString,
) -> Stateful<Div> {
    button::command(colors, id, false)
        .h(px(34.))
        .min_w(px(107.))
        .px(px(15.))
        .child(themed_icon(
            lucide_gpui::icon!(refresh_cw),
            16.,
            colors.text_primary,
        ))
        .child(label)
}
