use super::{
    AppChromeView,
    chrome::{self, Panel},
};
use crate::core::version::covers::{InstanceCover, PRESETS};
use crate::ui::components::{
    button, dialog, icon::themed_icon, modal, scroll::ScrollableElement as _,
};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{path::PathBuf, rc::Rc};

pub(super) struct CoverEditor {
    path: SharedString,
    current: Option<InstanceCover>,
    ticket: Rc<()>,
    dismiss: modal::DismissHandle,
    busy: bool,
    error: Option<SharedString>,
}

impl CoverEditor {
    pub(super) fn new(path: SharedString, current: Option<InstanceCover>) -> Self {
        Self {
            path,
            current,
            ticket: Rc::new(()),
            dismiss: modal::DismissHandle::new(),
            busy: false,
            error: None,
        }
    }
}

impl AppChromeView {
    fn save_cover(&mut self, choice: Option<InstanceCover>, cx: &mut Context<Self>) {
        let Some(editor) = self.cover_editor.as_mut().filter(|editor| !editor.busy) else {
            return;
        };
        if editor.current == choice {
            editor.dismiss.dismiss(cx);
            return;
        }
        let path = PathBuf::from(editor.path.as_ref());
        let ticket = editor.ticket.clone();
        editor.busy = true;
        editor.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                crate::core::version::game_info::set_home_cover(&path, choice)
            })
            .await
            .and_then(std::convert::identity);
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = this
                    .cover_editor
                    .as_mut()
                    .filter(|editor| Rc::ptr_eq(&editor.ticket, &ticket))
                else {
                    return;
                };
                match result {
                    Ok(()) => editor.dismiss.dismiss(cx),
                    Err(error) => {
                        editor.busy = false;
                        editor.error = Some(error.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cover_panel(
        &self,
        c: &ThemeColors,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let editor = self.cover_editor.as_ref()?;
        let actions = c.system_actions();
        let labels = [
            t!("InstanceCover.prairie"),
            t!("InstanceCover.cave"),
            t!("InstanceCover.station"),
        ];
        let narrow = window.viewport_size().width <= px(760.);
        let inset: f32 = if narrow { 16. } else { 24. };
        let image_width = 530. - inset * 2. - 26.;
        let image_heights = [
            (image_width * 1440. / 2058.).min(323.4),
            image_width * 9. / 16.,
            image_width * 9. / 16.,
        ];
        let mut body = v_stack()
            .w_full()
            .px(px(inset))
            .pt(px(6.))
            .pb(px(21.))
            .gap(px(18.));
        for (index, asset) in PRESETS.iter().enumerate() {
            let preset = InstanceCover::Preset(index as u8);
            let art_h = image_heights[index];
            body = body.child(
                button::command(&actions, ("instance-cover-preset", index), false)
                    .w_full()
                    .h(px(art_h + 55.))
                    .min_h(px(art_h + 55.))
                    .flex_none()
                    .px(px(12.))
                    .py(px(7.))
                    .flex_col()
                    .items_center()
                    .justify_start()
                    .bg(transparent_black())
                    .text_size(px(14.))
                    .font_weight(FontWeight::NORMAL)
                    .gap(px(18.))
                    .tab_stop(!editor.busy)
                    .child(
                        img(*asset)
                            .w_full()
                            .h(px(art_h))
                            .flex_none()
                            .rounded(px(14.))
                            .object_fit(ObjectFit::Cover),
                    )
                    .child(
                        div()
                            .h(px(21.))
                            .line_height(px(21.))
                            .child(labels[index].clone()),
                    )
                    .when(!editor.busy, |tile| {
                        tile.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if event.standard_click() {
                                this.save_cover(Some(preset.clone()), cx);
                            }
                        }))
                    }),
            );
        }
        if let Some(error) = editor.error.clone() {
            body = body.child(div().text_color(c.danger).text_size(px(12.)).child(error));
        }
        let reset =
            button::secondary_button(&actions, "instance-cover-reset", t!("TopNav.icon_default"))
                .h(px(34.))
                .tab_stop(!editor.busy)
                .when(!editor.busy, |button| {
                    button.on_click(cx.listener(|this, _, _, cx| this.save_cover(None, cx)))
                });
        let local = button::command(&actions, "instance-cover-local", true)
            .gap(px(7.))
            .h(px(34.))
            .tab_stop(!editor.busy)
            .child(themed_icon(lucide_gpui::icon!(upload), 15., actions.paper))
            .child(t!("TopNav.icon_local_image"))
            .when(!editor.busy, |button| {
                button.on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    if event.standard_click()
                        && let Some(path) = crate::utils::file_picker::pick_file_path(
                            Some(window),
                            "PNG, JPEG, WebP",
                            &["png", "jpg", "jpeg", "webp"],
                        )
                    {
                        this.save_cover(Some(InstanceCover::Local(path.into())), cx);
                    }
                }))
            });
        let dismiss = editor.dismiss.clone();
        let title_close = dismiss.clone();
        let content = v_stack()
            .size_full()
            .min_h(px(0.))
            .min_w(px(0.))
            .rounded_l(px(22.))
            .bg(c.paper)
            .text_color(c.text_primary)
            .overflow_hidden()
            .child(
                dialog::title_bar(c, t!("InstanceCover.title"), move |cx| {
                    title_close.dismiss(cx)
                })
                .px(px(inset))
                .h(px(if narrow { 60. } else { 76. })),
            )
            .child(
                div()
                    .id("instance-cover-scroll")
                    .min_h(px(0.))
                    .flex_1()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .child(
                dialog::actions(c, Empty, h_stack().gap(px(12.)).child(reset).child(local))
                    .px(px(inset))
                    .py(px(if narrow { 12. } else { 15. }))
                    .min_h(px(if narrow { 59. } else { 65. })),
            );
        Some(modal::dismissible_layer(
            content,
            c.backdrop,
            Rc::new(|cx| chrome::show(Panel::Closed, cx)),
            modal::DismissOptions::default()
                .right_sheet(px(530.))
                .with_handle(dismiss),
        ))
    }
}
