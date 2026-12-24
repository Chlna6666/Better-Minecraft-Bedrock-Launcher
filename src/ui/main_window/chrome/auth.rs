use crate::core::bedrock_auth::{AuthPhase, AuthSnapshot, XboxProfile};
use crate::ui::components::page_shell::{page_frame, page_title};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::components::tooltip::Tooltip;
use crate::ui::navigation::{self, AppRoute};
use crate::ui::state::bedrock_auth::BedrockAuthState;
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::{ThemeColors, tokens::motion};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::time::Instant;

mod accounts;
mod actions;
mod login;
mod portrait;

use actions::{Action, button};

struct Row {
    profile: XboxProfile,
    opacity: f32,
    opacity_animating: bool,
    present: bool,
}

struct RenderState {
    snapshot: AuthSnapshot,
    device_login_dialog_open: bool,
    rows: Vec<Row>,
    reduced_motion: bool,
    immediate_press: bool,
    pending_delete: Option<String>,
    switching_to: Option<String>,
    feedback: Option<String>,
    copied: Option<&'static str>,
    page_focus: FocusHandle,
}

impl RenderState {
    fn new(
        state: &BedrockAuthState,
        now: Instant,
        reduced_motion: bool,
        page_focus: FocusHandle,
    ) -> Self {
        let immediate = reduced_motion || state.keyboard_navigation;
        let rows = state
            .rows
            .iter()
            .filter_map(|row| {
                let present = row.presence.target() > 0.;
                let opacity = if immediate {
                    row.presence.target()
                } else {
                    row.presence.value(now).clamp(0., 1.)
                };
                (present || opacity > 0.001).then(|| Row {
                    profile: row.profile.clone(),
                    opacity,
                    opacity_animating: !immediate && row.presence.is_animating(now),
                    present,
                })
            })
            .collect();
        Self {
            snapshot: state.snapshot.clone(),
            device_login_dialog_open: state.device_login_dialog_open,
            rows,
            reduced_motion,
            immediate_press: immediate,
            pending_delete: state.pending_delete_account_id.clone(),
            switching_to: (state.snapshot.phase == AuthPhase::SwitchingAccount)
                .then(|| state.retry_account_id.clone())
                .flatten(),
            feedback: state.feedback.clone(),
            copied: state.copied,
            page_focus,
        }
    }

    fn interactive(&self) -> bool {
        matches!(
            self.snapshot.phase,
            AuthPhase::SignedOut | AuthPhase::SignedIn | AuthPhase::Error
        )
    }
}

pub(in crate::ui::main_window) struct AccountPage {
    _subscriptions: Vec<Subscription>,
    focus: FocusHandle,
    active: bool,
    launcher_hover: Option<AppRoute>,
}

impl AccountPage {
    pub(in crate::ui::main_window) fn new(cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_global::<BedrockAuthState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<I18n>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            focus: cx.focus_handle(),
            active: false,
            launcher_hover: None,
        }
    }

    pub(in crate::ui::main_window) fn is_active(&self) -> bool {
        self.active
    }

    pub(in crate::ui::main_window) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            self.launcher_hover = None;
            cx.update_global(|state: &mut BedrockAuthState, _| {
                state.clear_account_deletion();
                state.keyboard_navigation = false;
                state.account_page_active = active;
            });
            cx.notify();
        }
    }
}

impl Render for AccountPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let c = theme.colors(now);
        if theme.is_animating(now) {
            crate::ui::animation::request_layout_frame(window);
        }
        let state = RenderState::new(
            cx.global::<BedrockAuthState>(),
            now,
            crate::core::ui_prefs::reduced_motion(),
            self.focus.clone(),
        );
        let title = page_title(t!("Auth.manage_accounts"))
            .mx(px(16.))
            .mt(px(16.));
        let groups = v_stack()
            .w_full()
            .max_w(px(880.))
            .min_w(px(0.))
            .gap(px(24.))
            .child(accounts::microsoft(&state, &c))
            .child(accounts::launcher(
                &c,
                self.launcher_hover,
                cx.entity().downgrade(),
            ));
        let scroll = div()
            .id("account-management-scroll")
            .flex_1()
            .min_h(px(0.))
            .px(px(16.))
            .pt(px(12.))
            .pb(px(20.))
            .overflow_y_scrollbar()
            .child(h_stack().w_full().justify_center().child(groups));
        page_frame(
            v_stack()
                .id("account-management-page")
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(|event, _, cx| {
                    if event.keystroke.key == "escape"
                        && cx
                            .global::<BedrockAuthState>()
                            .pending_delete_account_id
                            .is_some()
                    {
                        cx.update_global(|state: &mut BedrockAuthState, _| {
                            state.clear_account_deletion()
                        });
                        cx.stop_propagation();
                    }
                })
                .child(title)
                .child(scroll),
        )
    }
}

pub(in crate::ui::main_window) fn render_login_overlay(
    c: &ThemeColors,
    page: &Entity<AccountPage>,
    now: Instant,
    cx: &App,
) -> Option<AnyElement> {
    let auth = cx.global::<BedrockAuthState>();
    auth.device_login_dialog_open.then(|| {
        let state = RenderState::new(
            auth,
            now,
            crate::core::ui_prefs::reduced_motion(),
            page.read(cx).focus.clone(),
        );
        login::overlay(&state, c)
    })
}

fn icon(path: &'static str, color: Hsla, size: f32) -> Svg {
    svg().path(path).size(px(size)).text_color(color)
}

#[derive(IntoElement)]
struct BusyIndicator {
    id: &'static str,
    ink: Hsla,
    edge: f32,
    reduced_motion: bool,
}

impl RenderOnce for BusyIndicator {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let glyph = BusyGlyph {
            ink: self.ink,
            edge: self.edge,
        };
        if self.reduced_motion {
            return glyph.svg().into_any_element();
        }
        // Keep the animation frame scoped to the small glyph, not AccountPage.
        let view = window.use_keyed_state(self.id, cx, |_, _| glyph);
        if *view.read(cx) != glyph {
            view.update(cx, |state, cx| {
                *state = glyph;
                cx.notify();
            });
        }
        view.into_any_element()
    }
}

#[derive(Clone, Copy, PartialEq)]
struct BusyGlyph {
    ink: Hsla,
    edge: f32,
}

impl BusyGlyph {
    fn svg(self) -> Svg {
        icon(lucide_gpui::icon!(loader_circle), self.ink, self.edge)
    }
}

impl Render for BusyGlyph {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.svg().with_animation(
            "spin",
            crate::ui::animation::repeating_linear_motion(std::time::Duration::from_millis(900)),
            |svg, progress| svg.with_transformation(Transformation::rotate(percentage(progress))),
        )
    }
}

fn avatar(profile: Option<&XboxProfile>, color: Hsla, size: f32) -> AnyElement {
    portrait::Portrait {
        path: profile
            .and_then(|profile| profile.avatar_url.as_deref())
            .map(Into::into),
        color,
        size: px(size),
    }
    .into_any_element()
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
        AuthPhase::SignedOut => t!("Dock.local_account"),
    }
}

const HEADER_AVATAR_DIAMETER: f32 = 27.;
const HEADER_STATUS_DIAMETER: f32 = 8.;

fn header_avatar(snapshot: &AuthSnapshot, colors: &ThemeColors) -> Div {
    // The badge center intersects the portrait outline at 45 degrees.
    let radius = HEADER_AVATAR_DIAMETER * 0.5;
    let badge_inset = radius * (1. - std::f32::consts::FRAC_1_SQRT_2)
        - HEADER_STATUS_DIAMETER * 0.5;
    let verifying = matches!(
        snapshot.phase,
        AuthPhase::Restoring | AuthPhase::AuthenticatingXbox | AuthPhase::SwitchingAccount
    );
    div()
        .debug_selector(|| "titlebar-avatar".into())
        .relative()
        .size(px(HEADER_AVATAR_DIAMETER))
        .flex_none()
        .group_hover("titlebar-avatar-hit-target", |style| style.opacity(0.82))
        .child(avatar(
            active_profile(snapshot),
            colors.text_primary,
            HEADER_AVATAR_DIAMETER,
        ))
        .when(verifying, |frame| {
            // Anchor to the portrait, not to the larger title bar hit target.
            frame.child(
                div()
                    .debug_selector(|| "titlebar-avatar-status".into())
                    .absolute()
                    .right(px(badge_inset))
                    .bottom(px(badge_inset))
                    .size(px(HEADER_STATUS_DIAMETER))
                    .rounded_full()
                    .bg(colors.accent)
                    .border_1()
                    .border_color(colors.paper),
            )
        })
}

pub(in crate::ui::main_window) fn trigger(
    snapshot: &AuthSnapshot,
    colors: &ThemeColors,
    blocked: bool,
    focus: FocusHandle,
) -> AnyElement {
    let base = div()
        .id("xbox-auth-status")
        .relative()
        .size(px(36.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(transparent_black())
        .window_control_area(WindowControlArea::Client)
        .child(header_avatar(snapshot, colors))
        .when(!blocked, |view| {
            view.group("titlebar-avatar-hit-target")
                .track_focus(&focus)
                .tab_index(0)
                .cursor_pointer()
                .focus_visible(|style| style.border_color(colors.accent))
                .on_click(|event, _, cx| {
                    if event.standard_click() {
                        cx.stop_propagation();
                        if navigation::current_route(cx) != AppRoute::Account {
                            navigation::set_route(cx, AppRoute::Account);
                        }
                    }
                })
        });
    Tooltip::new(t!("Auth.manage_accounts"))
        .attach(base)
        .into_any_element()
}

#[cfg(test)]
mod panel_state_tests {
    use super::active_profile;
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

    struct HeaderAvatarProbe(AuthSnapshot);

    impl gpui::Render for HeaderAvatarProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{ParentElement as _, Styled as _, px};
            gpui::div().size(px(36.)).flex().justify_center().items_center()
                .child(super::header_avatar(&self.0, &crate::ui::theme::ThemeColors::new(0., None)))
        }
    }

    #[gpui::test]
    fn avatar_status_center_is_on_the_45_degree_portrait_edge(cx: &mut gpui::TestAppContext) {
        use gpui::px;
        let (probe, visual) = cx.add_window_view(|_, _| HeaderAvatarProbe(AuthSnapshot::signed_out()));
        assert!(visual.debug_bounds("titlebar-avatar-status").is_none());
        probe.update(visual, |probe, cx| {
            probe.0.phase = AuthPhase::SwitchingAccount;
            cx.notify();
        });
        for scale in [1., 1.25, 1.5, 2.] {
            visual.simulate_scale_factor_change(scale);
            let avatar = visual.debug_bounds("titlebar-avatar").expect("avatar visible");
            let badge = visual.debug_bounds("titlebar-avatar-status").expect("status visible");
            let dx = (badge.center().x - avatar.center().x) / px(1.);
            let dy = (badge.center().y - avatar.center().y) / px(1.);
            let radius = avatar.size.width / px(2.);
            let tolerance = 0.75 / scale;
            assert!(dx > 0. && dy > 0., "badge is in the lower right");
            assert!((dx - dy).abs() <= tolerance, "badge must follow the 45-degree diagonal");
            assert!(
                (dx.hypot(dy) - radius).abs() <= tolerance,
                "badge {badge:?} must straddle avatar {avatar:?} at {scale}x"
            );
            assert!(badge.right() > avatar.right() - px(1.) && badge.bottom() > avatar.bottom() - px(1.));
        }
        probe.update(visual, |probe, cx| {
            probe.0.phase = AuthPhase::SignedIn;
            cx.notify();
        });
        assert!(visual.debug_bounds("titlebar-avatar-status").is_none());
    }

    #[gpui::test]
    fn keyboard_switch_keeps_busy_motion_unless_reduced_motion_is_enabled(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{BedrockAuthState, RenderState};
        let mut auth = BedrockAuthState::default();
        auth.keyboard_navigation = true;
        auth.snapshot.phase = AuthPhase::SwitchingAccount;
        auth.retry_account_id = Some("fixture".into());
        cx.update(|cx| {
            for reduced in [false, true] {
                let view =
                    RenderState::new(&auth, std::time::Instant::now(), reduced, cx.focus_handle());
                assert_eq!(view.reduced_motion, reduced);
                assert!(view.immediate_press);
                assert_eq!(view.switching_to.as_deref(), Some("fixture"));
            }
        });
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
}
