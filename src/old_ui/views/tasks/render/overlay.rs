use super::*;
use crate::old_ui::components::button::Button;
use crate::old_ui::components::modal;
use crate::old_ui::state::i18n::I18n;
use std::rc::Rc;

pub fn render_overlay(
    colors: &ThemeColors,
    view: &Entity<TasksPageView>,
    cx: &App,
) -> Option<AnyElement> {
    let _i18n = cx.global::<I18n>();
    let confirm_dialog = view.read_with(cx, |this, _| this.confirm_dialog.clone());
    confirm_dialog.map(|dialog| {
        let entity = view.downgrade();
        let dismiss_entity = entity.clone();
        let confirm_entity = entity.clone();
        let confirm_task_id = dialog.task_id.clone();
        let confirm_action = dialog.action.clone();

        modal::dismissible_layer(
            div()
                .w(px(500.))
                .max_w(px(500.))
                .rounded(px(crate::old_ui::theme::tokens::radius::MD))
                .border_1()
                .border_color(Hsla {
                    a: 0.18,
                    ..colors.border
                })
                .bg(colors.surface)
                .p(px(22.))
                .flex()
                .flex_col()
                .gap(px(16.))
                .on_mouse_down(MouseButton::Left, |_ev, _window, app| {
                    app.stop_propagation()
                })
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(colors.text_primary)
                        .child(dialog.title),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(colors.text_secondary)
                        .child(dialog.description),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(10.))
                        .child(
                            Button::new("task-confirm-cancel")
                                .h(px(38.))
                                .px(px(16.))
                                .rounded(px(crate::old_ui::theme::tokens::radius::SM))
                                .bg(Hsla {
                                    a: 0.06,
                                    ..colors.text_secondary
                                })
                                .border_0()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.text_secondary)
                                .label(t!("common.cancel"))
                                .on_click(move |_ev, _window, app| {
                                    let _ = dismiss_entity.update(app, |this, cx| {
                                        this.close_confirm(cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("task-confirm-ok")
                                .h(px(38.))
                                .px(px(16.))
                                .rounded(px(crate::old_ui::theme::tokens::radius::SM))
                                .bg(colors.accent)
                                .border_0()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.btn_primary_text)
                                .label(t!("common.confirm"))
                                .on_click(move |_ev, _window, app| {
                                    let task_id = confirm_task_id.clone();
                                    let action = confirm_action.clone();
                                    let _ = confirm_entity.update(app, move |this, cx| {
                                        this.perform_confirm_action(task_id, action, cx);
                                    });
                                }),
                        ),
                ),
            hsla(0.0, 0.0, 0.0, 0.30),
            Rc::new(move |app| {
                let _ = entity.update(app, |this, cx| {
                    this.close_confirm(cx);
                });
            }),
            modal::DismissOptions::default(),
        )
        .into_any_element()
    })
}
