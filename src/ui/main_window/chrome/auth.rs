use crate::core::bedrock_auth::{AuthPhase, AuthSnapshot, XboxProfile};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::state::bedrock_auth::BedrockAuthState;
use crate::ui::theme::{ThemeColors, glass_backdrop_blur_style, tokens::motion};
use gpui::AnimationExt as _;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::time::Instant;
use std::{cell::Cell, rc::Rc};

mod accounts;
mod actions;
mod login;

use actions::{Action, button};

pub(in crate::ui::main_window) struct Row {
    profile: XboxProfile,
    opacity: f32,
    opacity_animating: bool,
    selection: f32,
    selection_animating: bool,
    present: bool,
}

pub(in crate::ui::main_window) struct RenderState {
    snapshot: AuthSnapshot,
    rows: Vec<Row>,
    open: bool,
    progress: f32,
    dialog_animating: bool,
    reduced_motion: bool,
    pending_delete: Option<String>,
    feedback: Option<String>,
    copied: Option<&'static str>,
    trigger_focus: FocusHandle,
    panel_focus: FocusHandle,
    trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    available: bool,
}

impl RenderState {
    pub(in crate::ui::main_window) fn new(
        state: &BedrockAuthState,
        now: Instant,
        reduced_motion: bool,
        focus: (FocusHandle, FocusHandle),
        trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    ) -> Self {
        let immediate = reduced_motion || state.keyboard_navigation;
        let sample = state.dialog_motion.sample(now);
        let rows: Vec<_> = state
            .rows
            .iter()
            .map(|row| Row {
                profile: row.profile.clone(),
                opacity: if immediate {
                    row.presence.target()
                } else {
                    row.presence.value(now).clamp(0.0, 1.0)
                },
                opacity_animating: !immediate && row.presence.is_animating(now),
                selection: if immediate {
                    row.selection.target()
                } else {
                    row.selection.value(now).clamp(0.0, 1.0)
                },
                selection_animating: !immediate && row.selection.is_animating(now),
                present: row.presence.target() > 0.0,
            })
            .filter(|row| row.present || row.opacity > 0.001)
            .collect();
        let dialog_animating = !immediate && !sample.done;
        Self {
            snapshot: state.snapshot.clone(),
            rows,
            open: state.dialog_open,
            progress: if immediate {
                f32::from(state.dialog_open)
            } else {
                sample.value
            },
            dialog_animating,
            reduced_motion: immediate,
            pending_delete: state.pending_delete_account_id.clone(),
            feedback: state.feedback.clone(),
            copied: state.copied,
            trigger_focus: focus.0,
            panel_focus: focus.1,
            trigger_bounds,
            available: true,
        }
    }

    pub(in crate::ui::main_window) fn blocked(mut self, blocked: bool) -> Self {
        if blocked {
            self.available = false;
            self.open = false;
            self.progress = 0.0;
            self.dialog_animating = false;
        }
        self
    }

    pub(in crate::ui::main_window) fn visible(&self) -> bool {
        popover_should_render(self.open, self.progress, self.dialog_animating)
    }

    fn interactive(&self) -> bool {
        self.open
            && matches!(
                self.snapshot.phase,
                AuthPhase::SignedOut | AuthPhase::SignedIn | AuthPhase::Error
            )
    }
}

fn popover_should_render(open: bool, progress: f32, dialog_animating: bool) -> bool {
    // Keep the popover mounted until the spring has fully settled. A damped close can
    // overshoot below zero before bouncing back; unmounting on that intermediate sample would
    // remove and recreate the backdrop-blur primitive across adjacent frames.
    open || dialog_animating || progress > 0.001
}

fn icon(path: &'static str, color: Hsla, size: f32) -> Svg {
    svg().path(path).size(px(size)).text_color(color)
}

fn avatar(profile: Option<&XboxProfile>, color: Hsla, size: f32) -> AnyElement {
    let frame = div()
        .size(px(size))
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(color.opacity(0.08))
        .flex()
        .items_center()
        .justify_center();
    if let Some(url) = profile.and_then(|profile| profile.avatar_url.as_ref()) {
        frame
            .child(
                img(SharedString::from(url.clone()))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .render_to_bounds(),
            )
            .into_any_element()
    } else {
        frame
            .child(icon(
                lucide_gpui::icon!(circle_user_round),
                color,
                size * 0.6,
            ))
            .into_any_element()
    }
}

// Prefer the configured active XUID over a profile left in a transient auth snapshot.
// Never borrow a cached avatar from a different account during restore or switching.
fn active_profile(snapshot: &AuthSnapshot) -> Option<&XboxProfile> {
    let active_id = snapshot.active_account_id.as_deref()?;
    snapshot
        .profile
        .as_ref()
        .filter(|profile| profile.xuid == active_id)
        .or_else(|| {
            snapshot
                .accounts
                .iter()
                .find(|profile| profile.xuid == active_id)
        })
}

fn status_label(snapshot: &AuthSnapshot) -> SharedString {
    match snapshot.phase {
        AuthPhase::SignedIn => active_profile(snapshot).map_or_else(
            || t!("Auth.xbox"),
            |profile| profile.gamertag.clone().into(),
        ),
        AuthPhase::Restoring => t!("Auth.restoring"),
        AuthPhase::RequestingCode => t!("Auth.requesting_code"),
        AuthPhase::WaitingForUser => t!("Auth.waiting_confirmation"),
        AuthPhase::AuthenticatingXbox => t!("Auth.authenticating"),
        AuthPhase::SwitchingAccount => t!("Auth.switching_account"),
        AuthPhase::SigningOut => t!("Auth.signing_out"),
        AuthPhase::Error => t!("Auth.login_failed"),
        AuthPhase::SignedOut => t!("Auth.xbox_login"),
    }
}

fn status_hint(phase: AuthPhase) -> SharedString {
    match phase {
        AuthPhase::SignedOut => t!("Auth.signed_out_hint"),
        AuthPhase::Restoring => t!("Auth.restoring_hint"),
        AuthPhase::RequestingCode => t!("Auth.requesting_code_hint"),
        AuthPhase::WaitingForUser => t!("Auth.waiting_confirmation_hint"),
        AuthPhase::AuthenticatingXbox => t!("Auth.authenticating_hint"),
        AuthPhase::SwitchingAccount => t!("Auth.switching_account_hint"),
        AuthPhase::SigningOut => t!("Auth.signing_out_hint"),
        AuthPhase::SignedIn | AuthPhase::Error => SharedString::default(),
    }
}

pub(in crate::ui::main_window) fn trigger(state: &RenderState, colors: &ThemeColors) -> AnyElement {
    let trigger_bounds = state.trigger_bounds.clone();
    let chevron = icon(lucide_gpui::icon!(chevron_down), colors.text_secondary, 12.)
        .with_stable_sampled_animation(
            "xbox-auth-chevron-motion",
            AnimationProperty::rotation(radians(0.0), radians(std::f32::consts::PI)),
            state.progress,
            state.dialog_animating,
        );

    button(
        "xbox-auth-status",
        Action::Toggle {
            panel: state.panel_focus.clone(),
            trigger: state.trigger_focus.clone(),
        },
        state,
        colors,
        state.available,
        1.0,
    )
    .relative()
    .when(state.available, |trigger| {
        trigger.track_focus(&state.trigger_focus)
    })
    .window_control_area(WindowControlArea::Client)
    .when(cfg!(target_os = "android"), |button| {
        let profile = active_profile(&state.snapshot);
        button.size(px(44.)).child(if profile.is_some_and(|profile| profile.avatar_url.is_some()) {
            avatar(profile, colors.text_primary, 32.)
        } else {
            icon(
                lucide_gpui::icon!(circle_user_round),
                if state.open { colors.accent } else { colors.text_primary },
                24.,
            ).into_any_element()
        })
    })
    .when(!cfg!(target_os = "android"), |button| {
        button
            .h(px(38.))
            .max_w(px(178.))
            .px(px(7.))
            .pr(px(11.))
            .rounded(px(19.))
            .border_1()
            .border_color(colors.border.opacity(0.55))
            .bg(colors.text_primary.opacity(if state.open { 0.07 } else { 0.035 }))
            .child(avatar(active_profile(&state.snapshot), colors.text_primary, 28.))
            .child(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(status_label(&state.snapshot)),
        ).child(chevron)
    })
    .child(
        canvas(
            move |bounds, _, _| trigger_bounds.set(Some(bounds)),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
    .into_any_element()
}

fn header(state: &RenderState, colors: &ThemeColors) -> AnyElement {
    let selected_profile = active_profile(&state.snapshot);
    let title = selected_profile.map_or_else(
        || t!("Auth.microsoft_xbox"),
        |profile| profile.display_name.clone().into(),
    );
    let subtitle = selected_profile.map_or_else(
        || status_hint(state.snapshot.phase),
        |profile| {
            profile
                .gamerscore
                .as_ref()
                .map_or_else(
                    || format!("@{}", profile.gamertag),
                    |score| format!("@{} · {score} G", profile.gamertag),
                )
                .into()
        },
    );
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(avatar(selected_profile, colors.text_primary, 40.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(colors.text_secondary)
                        .child(subtitle),
                ),
        )
        .child(
            button(
                "close-xbox-panel",
                Action::Close(state.trigger_focus.clone()),
                state,
                colors,
                state.open,
                0.45,
            )
            .size(px(30.))
            .child(icon(lucide_gpui::icon!(x), colors.text_secondary, 15.)),
        )
        .into_any_element()
}

pub(in crate::ui::main_window) fn panel(
    state: &RenderState,
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    glass_effect_enabled: bool,
) -> AnyElement {
    let android = cfg!(target_os = "android");
    let top = if android { crate::ui::components::page_shell::chrome_height() + px(6.) } else { px(66.) };
    let max_height = (viewport.height - top - px(16.)).max(px(0.));
    let close_focus = state.trigger_focus.clone();
    let trigger_bounds = state.trigger_bounds.clone();
    let width = px(340.).min((viewport.width - px(32.)).max(px(0.)));
    let origin = trigger_bounds.get().map_or(0.5, |bounds| {
        ((bounds.center().x - (viewport.width - px(16.) - width)) / width).clamp(0.0, 1.0)
    });
    let progress = state.progress;
    let material_progress = progress.clamp(0.0, 1.0);
    let content_progress = progress.max(0.0);

    // Backdrop filters must keep stable sampling geometry while a popover spring is running.
    // Animate only the material opacity; the text/content subtree may still use the intentional
    // spring scale overshoot. This avoids turning every overshoot sample into a different blur
    // capture region and prevents stale blur rectangles when the close spring crosses below zero.
    let material = div()
        .absolute()
        .inset_0()
        .rounded(px(16.))
        .bg(colors
            .surface
            .opacity(if glass_effect_enabled && !android { 0.92 } else { 1.0 }))
        .when(glass_effect_enabled && !android, |material| {
            material.background_blur(glass_backdrop_blur_style())
        })
        .border_1()
        .border_color(colors.border.opacity(0.65))
        .when(!android, |material| material.shadow_lg())
        .with_stable_sampled_animation(
            "xbox-auth-panel-material-opacity",
            AnimationProperty::opacity(0.0, 1.0),
            material_progress,
            state.dialog_animating,
        );

    let content = div()
        .relative()
        .w_full()
        .max_h(max_height)
        .p(px(16.))
        .rounded(px(16.))
        .overflow_y_scrollbar()
        .text_color(colors.text_primary)
        .child(header(state, colors))
        .when(cfg!(target_os = "android"), |panel| {
            panel.child(
                div()
                    .mt(px(10.))
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(t!("Android.launcher_account_scope")),
            )
        })
        .when(!state.rows.is_empty(), |panel| {
            panel.child(accounts::list(state, colors))
        })
        .child(login::body(state, colors))
        .when(cfg!(target_os = "android"), |panel| {
            #[cfg(target_os = "android")]
            let panel = panel.child(
                div()
                    .mt(px(12.))
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(colors.border.opacity(0.55))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button("play-games-open", Action::OpenPlayGames, state, colors, state.open, 0.55)
                            .min_h(px(32.))
                            .px(px(8.))
                            .bg(colors.text_primary.opacity(0.05))
                            .child(t!("Android.play_games_progress")),
                    )
                    .child(
                        button("play-games-help", Action::PlayGamesHelp, state, colors, state.open, 0.55)
                            .min_h(px(32.))
                            .px(px(8.))
                            .child(t!("Android.play_games_help")),
                    ),
            );
            panel
        })
        .when_some(state.feedback.as_ref(), |panel, message| {
            panel.child(
                div()
                    .mt(px(12.))
                    .text_size(px(12.))
                    .text_color(rgb(0xdc2626))
                    .child(message.clone()),
            )
        })
        .with_stable_sampled_animation(
            "xbox-auth-panel-content-motion",
            AnimationProperty::scale_opacity(
                motion::POPOVER_SCALE,
                1.0,
                0.0,
                1.0,
                TransformOrigin::new(origin, 0.0),
            ),
            content_progress,
            state.dialog_animating,
        );

    div()
        .absolute()
        .top(top)
        .right(px(16.))
        .w(width)
        .max_h(max_height)
        .id("xbox-auth-panel")
        .rounded(px(16.))
        .occlude()
        .tab_group()
        .track_focus(&state.panel_focus)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(move |event, _, cx| {
            if !trigger_bounds
                .get()
                .is_some_and(|bounds| bounds.contains(&event.position))
            {
                cx.update_global(|state: &mut BedrockAuthState, _| state.close_dialog());
            }
        })
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                cx.update_global(|state: &mut BedrockAuthState, _| {
                    state.keyboard_navigation = true;
                    state.close_dialog();
                });
                window.focus(&close_focus, cx);
            }
        })
        .child(material)
        .child(content)
        .into_any_element()
}

#[cfg(test)]
mod panel_state_tests {
    use super::{active_profile, popover_should_render};
    use crate::core::bedrock_auth::{AuthPhase, AuthSnapshot, XboxProfile};

    fn profile(xuid: &str, avatar: &str) -> XboxProfile {
        XboxProfile {
            xuid: xuid.to_owned(),
            gamertag: xuid.to_owned(),
            display_name: xuid.to_owned(),
            gamerscore: None,
            avatar_url: Some(avatar.to_owned()),
        }
    }

    #[test]
    fn restoring_uses_configured_account_avatar_not_stale_profile() {
        let mut snapshot = AuthSnapshot::signed_out();
        snapshot.phase = AuthPhase::AuthenticatingXbox;
        snapshot.profile = Some(profile("111", "old-account.png"));
        snapshot.accounts = vec![
            profile("111", "old-account.png"),
            profile("222", "selected-account.png"),
        ];
        snapshot.active_account_id = Some("222".to_owned());
        assert_eq!(
            active_profile(&snapshot).and_then(|profile| profile.avatar_url.as_deref()),
            Some("selected-account.png"),
        );
    }

    #[test]
    fn missing_active_account_never_falls_back_to_another_avatar() {
        let mut snapshot = AuthSnapshot::signed_out();
        snapshot.profile = Some(profile("111", "other-account.png"));
        snapshot.accounts.push(profile("111", "other-account.png"));
        snapshot.active_account_id = Some("222".to_owned());
        assert!(active_profile(&snapshot).is_none());
        snapshot.active_account_id = None;
        assert!(active_profile(&snapshot).is_none());
    }

    #[test]
    fn active_profile_takes_updated_profile_over_saved_catalog() {
        let mut snapshot = AuthSnapshot::signed_out();
        snapshot.profile = Some(profile("222", "new-avatar.png"));
        snapshot.accounts.push(profile("222", "old-avatar.png"));
        snapshot.active_account_id = Some("222".to_owned());
        assert_eq!(
            active_profile(&snapshot).and_then(|profile| profile.avatar_url.as_deref()),
            Some("new-avatar.png"),
        );
    }

    #[test]
    fn closing_popover_remains_mounted_during_negative_spring_overshoot() {
        assert!(popover_should_render(false, -0.08, true));
        assert!(popover_should_render(false, 0.25, true));
        assert!(!popover_should_render(false, 0.0, false));
    }
}
