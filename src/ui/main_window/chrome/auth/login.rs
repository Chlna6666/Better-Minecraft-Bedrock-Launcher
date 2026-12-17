use super::*;
use crate::ui::components::{dialog, modal};
use std::{rc::Rc, time::Duration};

pub(super) fn overlay(state: &RenderState, c: &ThemeColors) -> AnyElement {
    let phase = state.snapshot.phase;
    let finish = phase == AuthPhase::SignedIn;
    let has_link = phase == AuthPhase::WaitingForUser
        && state
            .snapshot
            .verification_url
            .as_ref()
            .is_some_and(|url| !url.is_empty());
    let actions = c.system_actions();
    let handle = modal::DismissHandle::default();
    let close = handle.clone();
    let cancel = handle.clone();
    let dismiss = Rc::new(move |cx: &mut App| {
        if cx.global::<BedrockAuthState>().snapshot.phase == AuthPhase::SignedIn {
            Action::FinishLogin.run(false, cx);
        } else {
            Action::CancelLogin.run(false, cx);
        }
    });
    let content = match phase {
        AuthPhase::WaitingForUser => device_code(state, c),
        AuthPhase::Error => div()
            .p(px(16.))
            .rounded(px(12.))
            .bg(c.danger.opacity(0.08))
            .text_size(px(13.))
            .text_color(c.danger)
            .child(
                state
                    .snapshot
                    .error
                    .clone()
                    .unwrap_or_else(|| t!("Auth.login_error").to_string()),
            )
            .into_any_element(),
        AuthPhase::SignedIn => success(state, c),
        _ => busy(state, c),
    };
    let left = div()
        .flex_1()
        .min_w(px(0.))
        .when(phase == AuthPhase::WaitingForUser, |view| {
            view.child(
                button(
                    "copy-xbox-login-link",
                    Action::CopyLink,
                    state,
                    c,
                    has_link,
                    0.45,
                )
                .h(px(34.))
                .px(px(2.))
                .gap(px(5.))
                .text_color(actions.accent_text)
                .child(icon(
                    if state.copied == Some("link") {
                        lucide_gpui::icon!(check)
                    } else {
                        lucide_gpui::icon!(link)
                    },
                    actions.accent_text,
                    15.,
                ))
                .child(t!("Auth.device_dialog_copy_link")),
            )
        });
    let exit = crate::ui::components::button::command(&actions, "xbox-login-close", finish)
        .min_w(px(76.))
        .h(px(34.))
        .border_color(transparent_black())
        .child(if finish {
            t!("Auth.device_dialog_done")
        } else {
            t!("common.cancel")
        })
        .on_click(move |_, _, cx| cancel.dismiss(cx));
    let right = h_stack()
        .items_center()
        .gap(px(12.))
        .child(exit)
        .when(phase == AuthPhase::WaitingForUser, |view| {
            view.child(
                actions::button_with_hover(
                    "open-xbox-login",
                    Action::OpenLink,
                    state,
                    &actions,
                    has_link,
                    0.45,
                    Some(actions.accent_hover),
                )
                .rounded(px(10.))
                .px(px(14.))
                .h(px(34.))
                .bg(actions.accent)
                .text_color(actions.btn_primary_text)
                .child(icon(
                    lucide_gpui::icon!(arrow_up_right),
                    actions.btn_primary_text,
                    15.,
                ))
                .child(t!("Auth.device_dialog_open")),
            )
        })
        .when(phase == AuthPhase::Error, |view| {
            view.child(
                actions::button_with_hover(
                    "retry-xbox-login",
                    Action::Login,
                    state,
                    &actions,
                    true,
                    0.45,
                    Some(actions.accent_hover),
                )
                .px(px(14.))
                .h(px(34.))
                .bg(actions.accent)
                .text_color(actions.btn_primary_text)
                .child(t!("Auth.retry_login")),
            )
        });
    let panel = dialog::container(c, px(472.))
        .child(dialog::title_bar(
            c,
            if finish {
                t!("Auth.device_dialog_success")
            } else {
                t!("Auth.device_dialog_title")
            },
            move |cx| close.dismiss(cx),
        ))
        .child(div().px(px(24.)).pt(px(7.)).pb(px(18.)).child(content))
        .child(dialog::actions(c, left, right));
    modal::dismissible_layer(
        panel,
        c.backdrop,
        dismiss,
        modal::DismissOptions::default().with_handle(handle),
    )
}

fn device_code(state: &RenderState, c: &ThemeColors) -> AnyElement {
    let code = state.snapshot.user_code.clone().unwrap_or_default();
    let has_code = !code.is_empty();
    let status = match state.copied {
        Some("code") => t!("Auth.device_dialog_code_copied"),
        Some("link") => t!("Auth.device_dialog_link_copied"),
        _ => t!("Auth.device_dialog_waiting"),
    };
    v_stack()
        .gap(px(18.))
        .child(
            v_stack()
                .items_center()
                .gap(px(16.))
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(t!("Auth.device_dialog_hint"))
                .child(
                    h_stack()
                        .gap(px(10.))
                        .items_center()
                        .child(
                            div()
                                .font_family("monospace")
                                .text_size(px(28.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.text_primary)
                                .child(code),
                        )
                        .child(
                            button(
                                "copy-xbox-device-code",
                                Action::CopyCode,
                                state,
                                c,
                                has_code,
                                0.45,
                            )
                            .size(px(34.))
                            .rounded_full()
                            .child(icon(
                                if state.copied == Some("code") {
                                    lucide_gpui::icon!(check)
                                } else {
                                    lucide_gpui::icon!(copy)
                                },
                                c.text_muted,
                                16.,
                            )),
                        ),
                )
                .child(
                    h_stack()
                        .gap(px(6.))
                        .items_center()
                        .child(icon(lucide_gpui::icon!(clock_3), c.text_muted, 15.))
                        .child(status),
                ),
        )
        .child(
            div()
                .rounded(px(12.))
                .bg(c.surface)
                .p(px(16.))
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(t!("Auth.device_dialog_note")),
        )
        .into_any_element()
}

fn success(state: &RenderState, c: &ThemeColors) -> AnyElement {
    let profile = active_profile(&state.snapshot);
    h_stack()
        .gap(px(12.))
        .items_center()
        .child(avatar(profile, c.text_primary, 48.))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .child(
                    div().font_weight(FontWeight::SEMIBOLD).truncate().child(
                        profile
                            .map(|profile| SharedString::from(profile.gamertag.clone()))
                            .unwrap_or_else(|| t!("Auth.xbox")),
                    ),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .child(t!("Auth.device_dialog_gamertag")),
                ),
        )
        .child(icon(lucide_gpui::icon!(circle_check), c.accent_text, 21.))
        .into_any_element()
}

pub(super) fn busy(state: &RenderState, colors: &ThemeColors) -> AnyElement {
    let spinner = icon(lucide_gpui::icon!(loader_circle), colors.accent_text, 16.);
    let spinner = if state.reduced_motion {
        spinner.into_any_element()
    } else {
        spinner
            .with_visual_animation(
                "xbox-auth-busy-spinner",
                crate::ui::animation::repeating_linear_motion(Duration::from_millis(900))
                    .with_property(AnimationProperty::rotation(
                        radians(0.0),
                        radians(std::f32::consts::TAU),
                    )),
            )
            .expect("auth rotation is a renderer visual property")
            .into_any_element()
    };
    div()
        .h(px(42.))
        .rounded(px(10.))
        .bg(colors.accent.opacity(0.08))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(9.))
        .text_size(px(12.))
        .text_color(colors.accent_text)
        .child(spinner)
        .child(status_label(&state.snapshot))
        .into_any_element()
}
