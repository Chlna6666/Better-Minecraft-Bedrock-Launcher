use super::*;
use std::time::Duration;

pub(super) struct ManageTabBodyView {
    parent: WeakEntity<ManagePageView>,
    _subscriptions: Vec<Subscription>,
    active: bool,
    last_signature: ManageTabBodyRenderSignature,
    motion_sequence: u64,
    entrance: Option<PanelEntrance>,
}

impl ManageTabBodyView {
    pub(super) fn new(parent: WeakEntity<ManagePageView>, cx: &mut Context<Self>) -> Self {
        let last_signature =
            ManageTabBodyRenderSignature::from_state(cx.global::<ManagePageState>());
        let mut subscriptions = vec![
            cx.observe_global::<ManagePageState>(|this, cx| {
                if !this.active {
                    return;
                }
                let signature =
                    ManageTabBodyRenderSignature::from_state(cx.global::<ManagePageState>());
                if this.last_signature != signature {
                    this.last_signature = signature;
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::ui::state::bedrock_auth::BedrockAuthState>(|this, cx| {
                if this.active {
                    let state = cx.global::<ManagePageState>();
                    if is_gdk_user_scoped_tab(state.tab) {
                        cx.notify();
                    }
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

        if let Some(owner) = parent.upgrade() {
            subscriptions.push(cx.observe(&owner, |this, _, cx| {
                if this.active && cx.global::<ManagePageState>().tab == ManageTab::VersionSettings {
                    cx.notify();
                }
            }));
        }
        Self {
            parent,
            _subscriptions: subscriptions,
            active: false,
            last_signature,
            motion_sequence: cx.global::<ManagePageState>().tab_anim_seq,
            entrance: None,
        }
    }

    pub(super) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        self.entrance = None;
        if active {
            self.motion_sequence = cx.global::<ManagePageState>().tab_anim_seq;
            self.last_signature =
                ManageTabBodyRenderSignature::from_state(cx.global::<ManagePageState>());
            cx.notify();
        }
    }
}

impl Render for ManageTabBodyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = cx.global::<ManagePageState>();
        let sequence = state.tab_anim_seq;
        let direction = crate::ui::animation::tab_transition_direction(
            state.tab_anim_from.index(), state.tab.index(),
        );
        let now = window.animation_time();
        let reduced_motion = crate::core::ui_prefs::reduced_motion();
        if reduced_motion {
            self.entrance = None;
        } else if sequence != self.motion_sequence {
            // Use the frame actually rendering this destination, not time spent
            // in input dispatch, layout preflight, or waiting for a present.
            self.entrance = Some(PanelEntrance::begin(sequence, direction, now, self.entrance));
        }
        self.motion_sequence = sequence;
        let entrance = self.entrance.filter(|track| track.remaining(now) > Duration::ZERO);
        self.parent
            .update(cx, |parent, parent_cx| {
                parent.prepare_render(window, parent_cx);
                let now = window.animation_time();
                let theme = parent_cx.global::<ThemeState>();
                let colors = theme.colors(now);
                let state = parent_cx.global::<ManagePageState>().clone();
                parent.render_tab_body(window, &colors, &state, entrance, parent_cx)
            })
            .unwrap_or_else(|_| div().size_full().into_any_element())
    }
}

// Sample opacity and a small offset together. The rail, layout and hitboxes stay fixed.
#[derive(Clone, Copy)]
pub(super) struct PanelEntrance {
    sequence: u64,
    started: Instant,
    duration: Duration,
    from: f32,
    offset: f32,
}

impl PanelEntrance {
    const DURATION: Duration = Duration::from_millis(195);
    const START_ALPHA: f32 = 0.50;
    const TRAVEL: f32 = 5.;

    fn remaining(self, now: Instant) -> Duration {
        self.duration.saturating_sub(now.saturating_duration_since(self.started))
    }

    fn alpha(self, now: Instant) -> f32 {
        let progress = crate::ui::animation::eased_progress(now, self.started, self.duration);
        self.from + (1. - self.from) * progress
    }

    fn offset(self, now: Instant) -> f32 {
        let progress = crate::ui::animation::eased_progress(now, self.started, self.duration);
        self.offset * (1. - progress)
    }

    fn begin(sequence: u64, direction: f32, now: Instant, previous: Option<Self>) -> Self {
        let (duration, from, offset) = previous
            .filter(|track| track.remaining(now) > Duration::ZERO)
            .map_or((Self::DURATION, Self::START_ALPHA, Self::TRAVEL * direction), |track| {
                (track.remaining(now), track.alpha(now), track.offset(now))
            });
        Self { sequence, started: now, duration, from, offset }
    }

    pub(super) fn paint(self, body: AnyElement) -> AnyElement {
        use gpui::{Animation, AnimationExt as _, AnimationProperty, AnimationSpec, Easing, FillMode};
        body.with_visual_animation(
            ("manage-panel-entrance", self.sequence),
            Animation::from_spec(AnimationSpec::new(self.duration)
                .ease(Easing::OutCubic)
                .fill_mode(FillMode::Both))
                .with_property(AnimationProperty::clipped_translation_opacity(
                    point(px(self.offset), px(0.)), Point::default(), self.from, 1.,
                )),
        ).expect("tab entrance is presentation-only").into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::PanelEntrance;
    use std::time::{Duration, Instant};

    #[test]
    fn tab_body_interrupt_uses_visible_alpha_without_dipping_or_delaying() {
        let start = Instant::now();
        let before = PanelEntrance::begin(7, 1., start, None);
        let interrupt = start + Duration::from_millis(64);
        let after = PanelEntrance::begin(8, -1., interrupt, Some(before));
        assert!((before.alpha(interrupt) - after.alpha(interrupt)).abs() < 0.0001);
        assert_eq!(after.remaining(interrupt), before.remaining(interrupt));
        assert_eq!(after.offset(interrupt), before.offset(interrupt));
        let until = start + PanelEntrance::DURATION;
        assert_eq!(after.alpha(until), 1.);
        assert_eq!(PanelEntrance::begin(9, -1., until, Some(after)).alpha(until), PanelEntrance::START_ALPHA);
    }
}
