use crate::ui::state::i18n::I18n;
use crate::ui::{
    components::{
        button::{danger_button, icon_action, primary_button, secondary_button},
        modal::{self, DismissHandle},
        scroll::ScrollableElement,
    },
    theme::ThemeColors,
};
use gpui::*;
use std::rc::Rc;

/// Reusable modal dialog container shell with consistent styling, padding, and layout.
pub fn container(colors: &ThemeColors, max_width: Pixels) -> Div {
    super::page_shell::page_panel(colors)
        .w_full()
        .max_w(max_width)
        .max_h(relative(0.90))
        .rounded(px(20.))
        .shadow(vec![
            BoxShadow {
                color: rgba(0x10151d29).into(),
                blur_radius: px(38.),
                spread_radius: px(0.),
                offset: point(px(0.), px(12.)),
            },
            BoxShadow {
                color: rgba(0x10151d1a).into(),
                blur_radius: px(6.),
                spread_radius: px(0.),
                offset: point(px(0.), px(2.)),
            },
        ])
        .flex()
        .flex_col()
}

pub fn title_bar(
    c: &ThemeColors,
    title: impl Into<SharedString>,
    dismiss: impl Fn(&mut App) + 'static,
) -> Div {
    title_bar_with_pointer(c, title, false, dismiss)
}

pub(crate) fn title_bar_with_pointer(
    c: &ThemeColors,
    title: impl Into<SharedString>,
    activate_on_press: bool,
    dismiss: impl Fn(&mut App) + 'static,
) -> Div {
    title_bar_with_content(
        c,
        div()
            .min_w(px(0.))
            .flex_1()
            .line_clamp(2)
            .text_size(px(18.))
            .line_height(px(26.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(title.into()),
        None,
        activate_on_press,
        dismiss,
    )
}

/// The standard dialog chrome with a replaceable heading and an optional
/// trailing action. A field may animate within that heading without changing
/// the title bar or moving the dismissal target.
pub(crate) fn title_bar_with_content(
    c: &ThemeColors,
    heading: impl IntoElement,
    action: Option<AnyElement>,
    activate_on_press: bool,
    dismiss: impl Fn(&mut App) + 'static,
) -> Div {
    let dismiss = Rc::new(dismiss);
    let dismiss_on_press = dismiss.clone();
    let quiet = ThemeColors {
        text_primary: c.text_muted,
        ..*c
    };
    h_stack()
        .pl(px(24.))
        .pr(px(18.))
        .py(px(10.))
        .min_h(px(56.))
        .flex_none()
        .items_center()
        .gap(px(12.))
        .child(heading)
        .children(action)
        .child(
            super::tooltip::Tooltip::new(t!("common.close")).attach(
                icon_action(&quiet, "dialog-close", lucide_gpui::icon!(x))
                    .debug_selector(|| "dialog-close".to_string())
                    .size(px(30.))
                    .rounded_full()
                    .bg(c.surface)
                    .border_color(transparent_black())
                    .when(activate_on_press, |button| {
                        button.on_mouse_down(MouseButton::Left, move |_, _, cx| dismiss_on_press(cx))
                    })
                    .on_click(move |event, _, cx| {
                        if event.standard_click() && (!activate_on_press || event.is_keyboard()) {
                            dismiss(cx);
                        }
                    }),
            ),
        )
}

/// Header section for standard dialogs (Title + optional Description).
pub fn header(
    colors: &ThemeColors,
    title: impl Into<SharedString>,
    description: Option<impl Into<SharedString>>,
) -> Div {
    let mut header = div()
        .px(px(24.))
        .pt(px(16.))
        .pb(px(14.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(18.))
                .line_height(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(title.into()),
        );

    if let Some(desc) = description {
        header = header.child(
            div()
                .text_size(px(13.))
                .line_height(relative(1.5))
                .text_color(colors.text_secondary)
                .child(desc.into()),
        );
    }

    header
}

/// Action buttons footer for standard dialogs.
pub fn actions(
    colors: &ThemeColors,
    cancel_button: impl IntoElement,
    confirm_button: impl IntoElement,
) -> Div {
    h_stack()
        .px(px(24.))
        .py(px(12.))
        .min_h(px(60.))
        .flex_none()
        .items_center()
        .justify_end()
        .gap(px(9.))
        .flex_wrap()
        .border_t_1()
        .border_color(colors.border)
        .child(cancel_button)
        .child(confirm_button)
}

/// Match the reference confirmation pair while letting translations grow if necessary.
pub(crate) fn confirm_cancel_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: SharedString,
) -> Stateful<Div> {
    secondary_button(colors, id, label)
        .h(px(34.))
        .min_w(px(76.))
        .px(px(15.))
        .rounded(px(10.))
        .border_color(transparent_black())
}

pub(crate) fn confirm_danger_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: SharedString,
) -> Stateful<Div> {
    let swatch = ThemeColors {
        // Keep the destructive action fill distinct from the denser error ink.
        danger: colors.destructive_action,
        ..*colors
    };
    danger_button(&swatch, id, label)
        .h(px(34.))
        .min_w(px(76.))
        .px(px(15.))
        .rounded(px(10.))
        .border_color(transparent_black())
}

/// Short decisions use a single Cancel action, rather than a redundant close control.
fn decision_heading(c: &ThemeColors, title: SharedString, danger: bool, prompt: bool) -> Div {
    let (glyph, tint) = if danger {
        (lucide_gpui::icon!(triangle_alert), c.danger)
    } else if prompt {
        (lucide_gpui::icon!(pencil), c.accent)
    } else {
        (lucide_gpui::icon!(info), c.accent)
    };
    h_stack()
        .px(px(24.))
        .pt(px(21.))
        .pb(px(10.))
        .flex_none()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_none()
                .size(px(36.))
                .rounded(px(11.))
                .bg(tint.alpha(0.12))
                .flex()
                .items_center()
                .justify_center()
                .child(super::icon::themed_icon(glyph, 19., tint)),
        )
        .child(
            div()
                .min_w(px(0.))
                .flex_1()
                .line_clamp(2)
                .text_size(px(19.))
                .line_height(px(25.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn decision_options(pending: bool, handle: DismissHandle) -> modal::DismissOptions {
    let options = modal::DismissOptions::default().with_handle(handle);
    if pending {
        options.explicit_close()
    } else {
        options
    }
}

/// Unified Confirmation Dialog Component.
pub fn confirm_dialog(
    i18n: &I18n,
    colors: &ThemeColors,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    confirm_label: impl Into<SharedString>,
    danger: bool,
    pending: bool,
    dismiss_handle: DismissHandle,
    on_dismiss: Rc<dyn Fn(&mut App)>,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let cancel_dismiss = dismiss_handle.clone();
    let confirm_label: SharedString = confirm_label.into();
    let mut cancel_button = confirm_cancel_button(
        colors,
        "dialog-confirm-cancel",
        i18n.t_key(crate::i18n_key!("common.cancel")),
    )
    .tab_stop(!pending);
    if pending {
        cancel_button = cancel_button.opacity(0.55);
    } else {
        cancel_button = cancel_button.on_click(move |_, _, cx| {
            cancel_dismiss.dismiss(cx);
        });
    }
    let label = if pending {
        i18n.t_key(crate::i18n_key!("common.processing"))
    } else {
        confirm_label
    };
    let mut confirm_button = if danger {
        confirm_danger_button(colors, "dialog-confirm-save", label)
    } else {
        primary_button(colors, "dialog-confirm-save", label)
    }
    .rounded(px(10.))
    .min_w(px(76.))
    .h(px(34.))
    .tab_stop(!pending)
    .opacity(if pending { 0.72 } else { 1.0 });

    if !pending {
        confirm_button = confirm_button.on_click(on_confirm);
    }

    let content = container(colors, px(456.))
        .child(decision_heading(colors, title.into(), danger, false))
        .child(
            div()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .px(px(24.))
                .pt(px(2.))
                .pb(px(20.))
                .text_size(px(14.))
                .line_height(px(21.))
                .text_color(colors.text_secondary)
                .child(description.into()),
        )
        .child(actions(colors, cancel_button, confirm_button).gap(px(12.)));

    modal::dismissible_layer(
        content,
        colors.backdrop,
        on_dismiss,
        decision_options(pending, dismiss_handle),
    )
}

/// Unified Single-Input Prompt Dialog Component.
pub fn prompt_dialog(
    i18n: &I18n,
    colors: &ThemeColors,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    input_element: impl IntoElement,
    confirm_label: impl Into<SharedString>,
    pending: bool,
    dismiss_handle: DismissHandle,
    on_dismiss: Rc<dyn Fn(&mut App)>,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let cancel_dismiss = dismiss_handle.clone();
    let confirm_label: SharedString = confirm_label.into();

    let description: SharedString = description.into();
    let content = container(colors, px(480.))
        .child(decision_heading(colors, title.into(), false, true))
        .child(
            v_stack()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .px(px(24.))
                .pt(px(2.))
                .pb(px(20.))
                .gap(px(12.))
                .when(!description.trim().is_empty(), |body| {
                    body.child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .text_color(colors.text_secondary)
                            .child(description),
                    )
                })
                .child(input_element),
        )
        .child(actions(
            colors,
            secondary_button(
                colors,
                "dialog-prompt-cancel",
                i18n.t_key(crate::i18n_key!("common.cancel")),
            )
            .rounded(px(10.))
            .min_w(px(76.))
            .h(px(34.))
            .border_color(transparent_black())
            .tab_stop(!pending)
            .on_click(move |_, _, cx| {
                if !pending {
                    cancel_dismiss.dismiss(cx);
                }
            }),
            primary_button(
                colors,
                "dialog-prompt-save",
                if pending {
                    i18n.t_key(crate::i18n_key!("common.processing"))
                } else {
                    confirm_label
                },
            )
            .rounded(px(10.))
            .min_w(px(76.))
            .h(px(34.))
            .tab_stop(!pending)
            .opacity(if pending { 0.72 } else { 1.0 })
            .on_click(move |e, w, cx| {
                if !pending {
                    on_confirm(e, w, cx)
                }
            }),
        ));

    modal::dismissible_layer(
        content,
        colors.backdrop,
        on_dismiss,
        decision_options(pending, dismiss_handle),
    )
}

#[cfg(test)]
mod tests {
    use super::{actions, container};
    use gpui::{AlignItems, Overflow, Refineable, Style, Styled, div, px, relative};

    #[test]
    fn dialog_container_is_bounded_by_the_available_window_height() {
        let mut container = container(&crate::ui::theme::ThemeColors::new(0., None), px(480.));
        let mut style = Style::default();
        style.refine(container.style());

        assert_eq!(style.max_size.height, relative(0.90).into());
        assert_eq!(style.overflow.x, Overflow::Hidden);
        assert_eq!(style.overflow.y, Overflow::Hidden);
    }

    #[test]
    fn dialog_actions_reserve_button_height_and_bottom_spacing() {
        let mut actions = actions(&crate::ui::theme::ThemeColors::new(0., None), div(), div());
        let mut style = Style::default();
        style.refine(actions.style());

        assert_eq!(style.min_size.height, px(60.).into());
        assert_eq!(style.padding.bottom, px(12.).into());
        assert_eq!(style.align_items, Some(AlignItems::Center));
        assert_eq!(style.flex_shrink, 0.0);
    }
}
