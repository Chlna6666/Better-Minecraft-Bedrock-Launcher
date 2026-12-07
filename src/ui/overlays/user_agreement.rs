use crate::config::agreement;
use crate::ui::components::markdown::{Document, render_document};
use crate::ui::components::modal;
use crate::ui::components::scroll::Scrollbar;
use crate::ui::state::agreement::AgreementState;
use crate::ui::theme::{DarkColors, LightColors, lerp_theme_colors};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone)]
pub struct UserAgreementModalOptions {
    pub show_close_button: bool,
    pub show_accept_button: bool,
    pub on_close: Option<Rc<dyn Fn(&mut App)>>,
}

impl UserAgreementModalOptions {
    pub fn required_acceptance() -> Self {
        Self {
            show_close_button: false,
            show_accept_button: true,
            on_close: None,
        }
    }

    pub fn read_only(on_close: Rc<dyn Fn(&mut App)>) -> Self {
        Self {
            show_close_button: true,
            show_accept_button: false,
            on_close: Some(on_close),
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
    let colors = lerp_theme_colors(
        &LightColors::theme(),
        &DarkColors::theme(),
        theme_factor,
        accent_override,
    );
    let card_w = (window_width - px(40.)).max(px(360.)).min(px(560.));
    let card_h = px(((window_height / px(1.)) * 0.82).clamp(420.0, 700.0));
    #[cfg(target_os = "android")]
    let (card_w, card_h) = (card_w.min((window_width - px(16.)).max(px(0.))), card_h.min((window_height - px(16.)).max(px(0.))));
    let content = render_document(markdown_document.as_ref(), &colors, theme_factor > 0.5);
    let overlay_bg = hsla(0., 0., 0.12, 0.30);

    let mut header = div()
        .px(px(24.))
        .pt(px(22.))
        .pb(px(14.))
        .flex()
        .items_center()
        .gap(px(12.))
        .border_b_1()
        .border_color(colors.border)
        .child(
            div()
                .w(px(38.))
                .h(px(38.))
                .rounded(px(crate::ui::theme::tokens::radius::SM))
                .bg(Hsla {
                    h: colors.accent.h,
                    s: colors.accent.s,
                    l: colors.accent.l,
                    a: 0.16,
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(lucide_gpui::icon!(shield_check))
                        .w(px(20.))
                        .h(px(20.))
                        .text_color(colors.accent),
                ),
        )
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::BOLD)
                .text_color(colors.text_primary)
                .child(title),
        );

    if options.show_close_button {
        if let Some(on_close) = options.on_close.clone() {
            header = header.child(div().flex_1()).child(
                div()
                    .id("agreement-close")
                    .w(px(34.))
                    .h(px(34.))
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.surface)
                    .cursor_pointer()
                    .hover(|this| this.bg(colors.surface_hover))
                    .child(
                        svg()
                            .path(lucide_gpui::icon!(x))
                            .w(px(16.))
                            .h(px(16.))
                            .text_color(colors.text_primary),
                    )
                    .on_mouse_down(MouseButton::Left, move |_ev, _window, cx| {
                        (on_close)(cx);
                    }),
            );
        }
    }

    let scroll_area = div()
        .id("agreement-scroll")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_y_scroll()
        .track_scroll(&agreement_scroll_handle)
        .when(options.show_accept_button, |this| {
            this.on_scroll_wheel(|_, window, _cx| {
                window.on_next_frame(check_acceptance);
            })
            .child(
                canvas(
                    |_, window, cx| {
                        let agreement = cx.global::<AgreementState>();
                        let handle = &agreement.agreement_scroll_handle;
                        if !agreement.accept_unlocked
                            && handle.bounds().size.height > px(1.)
                            && handle.max_offset().height <= px(1.)
                        {
                            window.on_next_frame(check_acceptance);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
        })
        .child(
            div()
                .pr(px(4.0))
                .text_size(px(14.))
                .line_height(px(22.))
                .text_color(colors.text_secondary)
                .pb(px(12.))
                .child(content),
        );

    let scrollbar = Scrollbar::new("agreement-scrollbar", &agreement_scroll_handle, &colors)
        .when(options.show_accept_button, |this| {
            this.on_scroll(check_acceptance)
        });

    let body = div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .px(px(24.))
        .pt(px(12.))
        .pb(px(10.))
        .child(scroll_area)
        .child(scrollbar);

    let accept_button = if accept_unlocked {
        div()
            .id("user-agreement-accept-button")
            .w_full()
            .h(px(48.))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .bg(colors.accent)
            .border_1()
            .border_color(colors.accent)
            .cursor_pointer()
            .hover(|s| s.bg(colors.accent_hover))
            .active(|s| s.scale(crate::ui::theme::tokens::motion::PRESS_SCALE))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(15.))
            .font_weight(FontWeight::BOLD)
            .text_color(colors.btn_primary_text)
            .child(accept_label)
            .on_mouse_down(MouseButton::Left, |_, _window, cx| {
                cx.update_global(|agreement: &mut AgreementState, _cx| {
                    agreement.accept();
                });

                if let Err(error) = crate::tasks::runtime::spawn_io(async {
                    let result =
                        crate::tasks::runtime::blocking::run_io(agreement::accept_current_agreement)
                            .await;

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
            })
            .into_any_element()
    } else {
        div()
            .w_full()
            .h(px(48.))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .bg(colors.surface)
            .border_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(15.))
            .font_weight(FontWeight::BOLD)
            .text_color(colors.text_muted)
            .child(accept_label)
            .into_any_element()
    };

    let footer = div()
        .px(px(24.))
        .pt(px(14.))
        .pb(px(22.))
        .child(accept_button);

    let card = div()
        .w(card_w)
        .h(card_h)
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .overflow_hidden()
        .occlude()
        .bg(colors.bg)
        .border_1()
        .border_color(colors.border)
        .shadow(vec![BoxShadow {
            color: Hsla {
                h: 0.,
                s: 0.,
                l: 0.,
                a: 0.16,
            },
            blur_radius: px(24.),
            spread_radius: px(0.),
            offset: point(px(0.), px(12.)),
        }])
        .flex()
        .flex_col()
        .child(header)
        .child(body)
        .when(options.show_accept_button, |this| this.child(footer));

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
}
