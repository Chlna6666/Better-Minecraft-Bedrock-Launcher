use super::common::{card_text, snapshot_from_state, spawn_persist_settings};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::{icon::themed_icon, toggle_switch::ToggleSwitch};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) fn section_placeholder(
    colors: &ThemeColors,
    title: SharedString,
    desc: SharedString,
) -> impl IntoElement {
    crate::ui::components::page_shell::page_panel(colors)
        .shadow(Vec::new())
        .bg(Hsla {
            a: 0.94,
            ..colors.surface
        })
        .border_color(Hsla {
            a: 0.28,
            ..colors.border
        })
        .w_full()
        .p(px(12.))
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(title),
        )
        .child(
            div()
                .mt(px(4.))
                .text_size(px(11.))
                .text_color(colors.text_secondary)
                .child(desc),
        )
}

const FORM_ROW_MIN: f32 = 61.;
const FORM_ROW_PAD_X: f32 = 19.;
const FORM_ROW_PAD_Y: f32 = 13.;

/// Standard settings row. Separators follow the reference's adjacent-row rule:
/// the first setting never adds an inner line to its surrounding surface.
pub(super) fn form_row_with_divider(c: &ThemeColors, divided: bool) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .min_h(px(FORM_ROW_MIN))
        .px(px(FORM_ROW_PAD_X))
        .py(px(FORM_ROW_PAD_Y))
        .gap(px(12.))
        .flex_wrap()
        .items_center()
        .justify_between()
        .text_color(c.text_primary)
        .text_size(px(14.))
        .font_weight(FontWeight::NORMAL)
        .when(divided, |row| row.border_t_1().border_color(c.border))
}

pub(super) fn form_row(c: &ThemeColors) -> Div {
    form_row_with_divider(c, true)
}

pub(super) fn setting_dropdown_row(
    colors: &ThemeColors,
    _section: SharedString,
    title: SharedString,
    desc: SharedString,
    id: &'static str,
    width: Pixels,
    label: SharedString,
    options: Vec<DropdownOption>,
    selected_index: usize,
    enabled: bool,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    form_row(colors)
        .id(id)
        .child(card_text(colors, title, desc))
        .child(setting_select(
            SharedString::from(format!("{id}-dropdown")),
            colors,
            width,
            label,
            options,
            selected_index,
            enabled,
            on_select,
        ))
}

/// Final HTML's compact preference select; uses the shared native
/// popup/keyboard implementation with the prototype's field text geometry.
pub(super) fn setting_select(
    id: impl Into<ElementId>,
    colors: &ThemeColors,
    width: Pixels,
    label: SharedString,
    options: Vec<DropdownOption>,
    selected_index: usize,
    enabled: bool,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Dropdown {
    Dropdown::with_trigger(
        id,
        colors,
        width,
        px(39.),
        label,
        options,
        selected_index,
        enabled,
        |c, _, _, enabled, motion, label| {
            h_stack()
                .size_full()
                .items_center()
                .px(px(11.))
                .gap(px(14.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(14.))
                        .child(label.clone()),
                )
                .child(motion.chevron(themed_icon(
                    lucide_gpui::icon!(chevron_down),
                    12.,
                    if enabled {
                        c.text_secondary
                    } else {
                        c.text_muted
                    },
                )))
                .into_any_element()
        },
        on_select,
    )
    .fit_trigger_label_with_metrics(px(14.), px(50.))
    .align_menu_end()
}

pub(super) fn setting_toggle_row(
    colors: &ThemeColors,
    _section: SharedString,
    title: SharedString,
    desc: SharedString,
    enabled: bool,
    id: &'static str,
    on_toggle: fn(&mut SettingsPageState),
) -> Stateful<Div> {
    form_row(colors)
        .id(id)
        .child(card_text(colors, title.clone(), desc))
        .child(ToggleSwitch::new(
            SharedString::from(format!("{id}-toggle")),
            colors,
            enabled,
            move |cx| {
                let snapshot = cx.update_global(|s: &mut SettingsPageState, _cx| {
                    on_toggle(s);
                    snapshot_from_state(s)
                });
                spawn_persist_settings(snapshot, None, cx);
            },
        ))
}
