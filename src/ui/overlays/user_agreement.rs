use crate::config::agreement;
use crate::ui::components::markdown::{Document, render_document};
use crate::ui::components::scroll::Scrollbar;
use crate::ui::components::{button::command, dialog, modal};
use crate::ui::state::agreement::AgreementState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone)]
pub struct UserAgreementModalOptions {
    pub show_close_button: bool,
    pub show_accept_button: bool,
    pub on_close: Option<Rc<dyn Fn(&mut App)>>,
    check_acceptance: fn(&mut Window, &mut App),
    on_accept: fn(&mut App),
    preview_dismiss: Option<Rc<dyn Fn(&mut App)>>,
}

impl UserAgreementModalOptions {
    pub fn required_acceptance() -> Self {
        Self {
            show_close_button: false,
            show_accept_button: true,
            on_close: None,
            check_acceptance,
            on_accept: persist_acceptance,
            preview_dismiss: None,
        }
    }

    pub fn read_only(on_close: Rc<dyn Fn(&mut App)>) -> Self {
        Self {
            show_close_button: true,
            show_accept_button: false,
            on_close: Some(on_close),
            check_acceptance,
            on_accept: persist_acceptance,
            preview_dismiss: None,
        }
    }

    pub(crate) fn preview(
        require_acceptance: bool,
        dismiss: fn(&mut App),
        check_acceptance: fn(&mut Window, &mut App),
    ) -> Self {
        Self {
            show_close_button: !require_acceptance,
            show_accept_button: require_acceptance,
            on_close: Some(Rc::new(dismiss)),
            check_acceptance,
            on_accept: dismiss,
            preview_dismiss: Some(Rc::new(dismiss)),
        }
    }
}

fn check_acceptance(_window: &mut Window, cx: &mut App) {
    cx.update_global(|agreement: &mut AgreementState, _cx| {
        agreement.unlock_accept_if_scrolled_to_end();
    });
}

pub fn render(
    markdown_document: Arc<Document>,
    window_width: Pixels,
    window_height: Pixels,
    theme_factor: f32,
    accent_override: Option<Hsla>,
    title: SharedString,
    accept_label: SharedString,
    agreement_scroll_handle: ScrollHandle,
    accept_unlocked: bool,
    options: UserAgreementModalOptions,
) -> impl IntoElement {
    let colors = crate::ui::theme::ThemeColors::new(theme_factor, accent_override);
    let card_w = (window_width - px(32.)).max(px(1.)).min(px(628.));
    let card_h = (window_height * 0.82).max(px(1.));
    let overlay_bg = colors.backdrop;
    let quiet_close = options.on_close.clone();
    let header = if let (true, Some(on_close)) = (options.show_close_button, quiet_close) {
        dialog::title_bar(&colors, title, move |cx| on_close(cx))
    } else {
        h_stack()
            .h(px(59.))
            .flex_none()
            .px(px(24.))
            .items_center()
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(18.))
                    .line_height(px(26.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
    }
    .border_b_1()
    .border_color(colors.border);

    let check = options.check_acceptance;
    let body = document_body(
        markdown_document.as_ref(),
        &colors,
        theme_factor > 0.5,
        agreement_scroll_handle,
        options
            .show_accept_button
            .then(|| Rc::new(check) as ScrollCheck),
        DocumentLayout::Dialog,
    )
    .flex_1()
    .px(px(24.))
    .pt(px(12.))
    .pb(px(10.));

    let on_accept = options.on_accept;
    let preview = options.preview_dismiss.is_some();
    let footer_note = if options.show_accept_button {
        if accept_unlocked && preview {
            t!("AgreementUi.preview_not_saved")
        } else if !accept_unlocked {
            t!("AgreementUi.read_to_end")
        } else {
            SharedString::default()
        }
    } else {
        t!(
            "AgreementUi.version",
            version = agreement::CURRENT_AGREEMENT_VERSION
        )
    };
    let footer = h_stack()
        .w_full()
        .min_h(px(55.))
        .flex_none()
        .px(px(22.))
        .py(px(10.))
        .gap(px(10.))
        .items_center()
        .justify_between()
        .border_t_1()
        .border_color(colors.border)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(colors.text_secondary)
                .child(footer_note),
        )
        .when(options.show_accept_button && accept_unlocked, |footer| {
            footer.child(
                command(&colors, "user-agreement-accept-button", true)
                    .h(px(34.))
                    .flex_none()
                    .child(accept_label.clone())
                    .on_click(move |event, _, cx| {
                        if event.standard_click() {
                            on_accept(cx);
                        }
                    }),
            )
        })
        .when(options.show_accept_button && !accept_unlocked, |footer| {
            footer.child(
                div()
                    .h(px(34.))
                    .flex_none()
                    .px(px(13.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .text_size(px(13.))
                    .bg(colors.surface)
                    .text_color(colors.text_muted)
                    .child(accept_label),
            )
        })
        .when_some(
            options
                .on_close
                .clone()
                .filter(|_| !options.show_accept_button),
            |footer, on_close| {
                footer.child(
                    command(&colors, "agreement-done", true)
                        .h(px(34.))
                        .child(t!("AgreementUi.done"))
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                on_close(cx);
                            }
                        }),
                )
            },
        );

    let card = dialog::container(&colors, px(628.))
        .w(card_w)
        .h(card_h)
        .max_h(card_h)
        .occlude()
        .child(header)
        .child(body)
        .child(footer);

    // Only the optional read-only view can dismiss without accepting.
    let optional_dismiss = options.preview_dismiss.or_else(|| {
        if options.show_close_button && !options.show_accept_button {
            options.on_close
        } else {
            None
        }
    });
    if let Some(on_dismiss) = optional_dismiss {
        return modal::dismissible_layer(
            card,
            overlay_bg,
            on_dismiss,
            modal::DismissOptions::default(),
        );
    }

    div()
        .absolute()
        .inset_0()
        .child(modal::backdrop(overlay_bg))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(card),
        )
        .into_any_element()
}

type ScrollCheck = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) enum DocumentLayout {
    Dialog,
    ReadingPage { narrow: bool },
}

pub(crate) fn document_body(
    document: &Document,
    colors: &crate::ui::theme::ThemeColors,
    dark: bool,
    handle: ScrollHandle,
    check: Option<ScrollCheck>,
    layout: DocumentLayout,
) -> Div {
    let reading_page = matches!(layout, DocumentLayout::ReadingPage { .. });
    let gutter = match layout {
        DocumentLayout::Dialog => 0.,
        DocumentLayout::ReadingPage { narrow: true } => 18.,
        DocumentLayout::ReadingPage { narrow: false } => 28.,
    };
    let content = render_document(document, colors, dark);
    let area = div()
        .id("agreement-scroll")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_y_scroll()
        .track_scroll(&handle)
        .when_some(check.clone(), |area, check| {
            area.on_scroll_wheel(move |_, window, _| {
                let check = check.clone();
                window.on_next_frame(move |window, cx| check(window, cx));
            })
        })
        .child(
            div()
                .pr(px(4.))
                .text_size(px(if reading_page { 15. } else { 14. }))
                .line_height(px(if reading_page { 24. } else { 22. }))
                .text_color(colors.text_secondary)
                .pb(px(12.))
                .child(content),
        );
    let scrollbar = Scrollbar::new("agreement-scrollbar", &handle, colors)
        .when(reading_page, |bar| bar.compact())
        .when_some(check, |bar, check| {
            bar.on_scroll(move |window, cx| check(window, cx))
        });
    div()
        .min_h(px(0.))
        .min_w(px(0.))
        .flex()
        .gap(px(gutter))
        .child(area)
        .child(scrollbar)
}

fn persist_acceptance(cx: &mut App) {
    cx.update_global(|agreement: &mut AgreementState, _cx| {
        agreement.accept();
    });

    if let Err(error) = crate::tasks::runtime::spawn_io(async {
        let result =
            crate::tasks::runtime::blocking::run_io(agreement::accept_current_agreement).await;

        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                eprintln!("persist agreement version failed: {error}");
            }
            Err(join_error) => {
                eprintln!("persist agreement version join error: {join_error}");
            }
        }
    }) {
        tracing::error!(%error, "failed to schedule agreement version persistence");
    }
}
