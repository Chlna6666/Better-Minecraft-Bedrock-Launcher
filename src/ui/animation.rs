use gpui::{
    Animation, AnimationDriver, AnimationExt as _, AnimationProperty, AnimationSpec, AnyElement,
    Easing, FillMode, IntoElement as _, Point, RepeatMode, Spring, SpringPhysics, Window, point, px,
};
use std::time::{Duration, Instant};

const MIN_ANIMATION_DURATION: Duration = Duration::from_millis(1);
const MAX_RETARGET_NORMALIZED_VELOCITY: f32 = 12.0;

/// Apple 风格弹簧参数化：`response` 为周期（秒），`damping_fraction` 为阻尼比。
/// 与 SwiftUI 的 `spring(response:dampingFraction:)` 对齐：
/// stiffness = (2π / response)²，damping = 2 · ζ · √(stiffness · mass)。
pub fn apple_spring(response: f32, damping_fraction: f32) -> Spring {
    let response = response.max(0.01);
    let stiffness = (std::f32::consts::TAU / response).powi(2);
    let damping = 2.0 * damping_fraction.max(0.0) * stiffness.sqrt();
    Spring {
        physics: SpringPhysics {
            stiffness,
            damping,
            mass: 1.0,
        },
        settle_position: 0.001,
        settle_velocity: 0.001,
    }
}

/// 平滑弹簧：临界阻尼，无回弹（用于宽度/透明度等布局属性）。
pub fn spring_smooth() -> Spring {
    apple_spring(0.32, 1.0)
}

/// 干脆弹簧：轻微回弹，响应快（用于状态切换、收起方向）。
pub fn spring_snappy() -> Spring {
    apple_spring(0.30, 0.82)
}

/// Q 弹弹簧：明显回弹（用于展开、导航胶囊等重点交互）。
pub fn spring_bouncy() -> Spring {
    apple_spring(0.42, 0.62)
}

pub fn tab_transition_direction(from_index: usize, to_index: usize) -> f32 {
    if to_index >= from_index { 1.0 } else { -1.0 }
}

pub fn settled_animation() -> Animation {
    Animation::from_spec(
        AnimationSpec::new(Duration::ZERO)
            .fill_mode(FillMode::Both)
            .ease(Easing::Linear),
    )
}

/// One short, non-overshooting timing curve for every visible day. The bar and
/// its annotation are sampled together; the summary itself is immediately readable.
pub fn statistics_entrance_spec() -> AnimationSpec {
    AnimationSpec::new(Duration::from_millis(260))
        .fill_mode(FillMode::Both)
        .ease(Easing::OutCubic)
}

/// 一次采样得到的弹簧状态。
#[derive(Clone, Copy, Debug)]
pub struct SpringValueSample {
    pub value: f32,
    pub velocity: f32,
    pub done: bool,
}

/// 可中断、可重定向的弹簧值。
#[derive(Clone, Copy, Debug)]
pub struct SpringValue {
    from: f32,
    to: f32,
    initial_velocity: f32,
    started_at: Option<Instant>,
    spring: Spring,
}

impl SpringValue {
    pub fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            initial_velocity: 0.0,
            started_at: None,
            spring: spring_smooth(),
        }
    }

    pub fn with_spring(mut self, spring: Spring) -> Self {
        self.spring = spring;
        self
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn snap_to(&mut self, value: f32) {
        self.from = value;
        self.to = value;
        self.initial_velocity = 0.0;
        self.started_at = None;
    }

    pub fn retarget(&mut self, target: f32, now: Instant) {
        if (target - self.to).abs() <= f32::EPSILON {
            return;
        }
        let current = self.sample(now);
        let delta = target - current.value;
        self.from = current.value;
        self.initial_velocity = responsive_retarget_velocity(current.velocity, delta);
        self.to = target;
        if delta.abs() <= 1e-5 && current.velocity.abs() <= 1e-4 {
            self.snap_to(target);
        } else {
            self.started_at = Some(now);
        }
    }

    pub fn retarget_with_spring(&mut self, target: f32, spring: Spring, now: Instant) {
        if (target - self.to).abs() <= f32::EPSILON {
            return;
        }
        let current = self.sample(now);
        let delta = target - current.value;
        self.spring = spring;
        self.from = current.value;
        self.initial_velocity = responsive_retarget_velocity(current.velocity, delta);
        self.to = target;
        if delta.abs() <= 1e-5 && current.velocity.abs() <= 1e-4 {
            self.snap_to(target);
        } else {
            self.started_at = Some(now);
        }
    }

    pub fn sample(&self, now: Instant) -> SpringValueSample {
        let Some(started_at) = self.started_at else {
            return SpringValueSample {
                value: self.to,
                velocity: 0.0,
                done: true,
            };
        };
        let delta = self.to - self.from;
        if delta.abs() <= 1e-6 {
            return SpringValueSample {
                value: self.to,
                velocity: 0.0,
                done: true,
            };
        }
        let elapsed = now.saturating_duration_since(started_at).as_secs_f32();
        let sample = self
            .spring
            .sample_with_velocity(elapsed, self.initial_velocity / delta);
        if sample.done {
            SpringValueSample {
                value: self.to,
                velocity: 0.0,
                done: true,
            }
        } else {
            SpringValueSample {
                value: self.from + delta * sample.progress,
                velocity: delta * sample.velocity,
                done: false,
            }
        }
    }

    pub fn value(&self, now: Instant) -> f32 {
        self.sample(now).value
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        !self.sample(now).done
    }
}

fn responsive_retarget_velocity(current_velocity: f32, delta: f32) -> f32 {
    if !current_velocity.is_finite() || !delta.is_finite() || delta.abs() <= f32::EPSILON {
        return 0.0;
    }

    // A retarget behind the current direction is a new user intent, not inertial scrolling.
    // Carrying the obsolete velocity makes the indicator continue toward the old tab for a few
    // frames and reads as "the animation cannot be interrupted". Preserve momentum only when it
    // already points toward the new target.
    if current_velocity != 0.0 && current_velocity.signum() != delta.signum() {
        return 0.0;
    }

    let max_velocity = delta.abs() * MAX_RETARGET_NORMALIZED_VELOCITY;
    current_velocity.clamp(-max_velocity, max_velocity)
}

#[derive(Clone, Copy)]
struct SectionEntrance {
    section: usize,
    generation: usize,
    flight: Option<(Instant, f32)>,
}

impl SectionEntrance {
    fn update(&mut self, section: usize, now: Instant, duration: Duration, enabled: bool) {
        let previous = std::mem::replace(&mut self.section, section);
        if !enabled {
            self.flight = None;
        } else if previous != section && !self.flight.is_some_and(|(started, _)| {
            now.saturating_duration_since(started) < duration
        }) {
            self.generation = self.generation.wrapping_add(1);
            self.flight = Some((now, tab_transition_direction(previous, section)));
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SectionMotion {
    pub duration: Duration,
    pub travel: f32,
    pub from_opacity: f32,
}

/// Keep the section's layout, hitboxes and scroll geometry stable during an entrance.
/// GPUI captures the panel once and samples the retained visual track on the renderer.
pub(crate) fn section_entrance(
    window: &mut Window,
    key: &'static str,
    section: usize,
    motion: SectionMotion,
) -> impl FnOnce(AnyElement) -> AnyElement + use<> {
    let now = window.animation_time();
    let enabled = !crate::core::ui_prefs::reduced_motion();
    let entrance = window.with_global_id(key.into(), |id, window| {
        window.with_element_state::<SectionEntrance, _>(id, |old, _| {
            let mut state = old.unwrap_or(SectionEntrance {
                section, generation: 0, flight: None,
            });
            state.update(section, now, motion.duration, enabled);
            (state, state)
        })
    });
    move |panel| {
        let (animation, offset, opacity) = match entrance.flight {
            Some((_, direction)) => (
                ease_out_cubic_motion(motion.duration),
                point(px(motion.travel * direction), px(0.)),
                motion.from_opacity,
            ),
            None => (settled_animation(), Point::default(), 1.),
        };
        panel.with_visual_animation(
            (key, entrance.generation),
            animation.with_property(AnimationProperty::clipped_translation_opacity(
                offset, Point::default(), opacity, 1.,
            )),
        ).expect("section uses a presentation-only property").into_any_element()
    }
}

const TAB_CONTENT_FADE: Duration = Duration::from_millis(180);

/// Consecutive selections share the current fade rather than dipping back to its
/// starting opacity when the user quickly changes their mind.
pub(crate) fn tab_fade_anchor(previous: Option<Instant>, now: Instant) -> Instant {
    previous.filter(|&start| now.saturating_duration_since(start) < TAB_CONTENT_FADE)
        .unwrap_or(now)
}

pub(crate) fn fade_tab_content(
    content: impl gpui::IntoElement + 'static,
    id: &'static str,
    started_at: Option<Instant>,
    now: Instant,
) -> gpui::AnyElement {
    use gpui::{AnimationExt as _, IntoElement as _};

    let progress = started_at
        .filter(|_| !crate::core::ui_prefs::reduced_motion())
        .map_or(1., |start| eased_progress(now, start, TAB_CONTENT_FADE));
    // Sample on the scene lane. Text, clips, and hitboxes keep exactly the
    // same position during the transition, including when loading finishes.
    content.with_stable_sampled_animation(
        id,
        AnimationProperty::opacity(0.72, 1.),
        progress,
        progress < 1.,
    ).into_any_element()
}

pub fn ease_out_cubic(t: f32) -> f32 {
    Easing::OutCubic.sample(t)
}

pub fn ease_in_cubic(t: f32) -> f32 {
    Easing::InCubic.sample(t)
}

pub fn ease_out_back(t: f32, overshoot: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let p = t - 1.0;
    1.0 + (overshoot + 1.0) * p.powi(3) + overshoot * p.powi(2)
}

pub fn raw_progress(now: Instant, started_at: Instant, duration: Duration) -> f32 {
    let elapsed = now.saturating_duration_since(started_at);
    AnimationSpec::new(duration.max(MIN_ANIMATION_DURATION))
        .sample_elapsed(elapsed)
        .raw_progress
}

pub fn eased_progress(now: Instant, started_at: Instant, duration: Duration) -> f32 {
    let elapsed = now.saturating_duration_since(started_at);
    AnimationSpec::new(duration.max(MIN_ANIMATION_DURATION))
        .ease(Easing::OutCubic)
        .sample_elapsed(elapsed)
        .eased_progress
}

pub fn is_running(now: Instant, started_at: Option<Instant>, duration: Duration) -> bool {
    started_at.is_some_and(|t0| now.saturating_duration_since(t0) < duration)
}

pub fn motion(duration: Duration, easing: Easing) -> Animation {
    element_motion_from_spec(AnimationSpec::new(duration).ease(easing))
}

pub fn spring_motion(spring: Spring) -> Animation {
    Animation::spring(spring)
}

pub fn repeating_motion(duration: Duration, easing: Easing) -> Animation {
    element_motion_from_spec(
        AnimationSpec::new(duration)
            .ease(easing)
            .repeat(RepeatMode::Forever),
    )
}

pub fn ease_out_cubic_motion(duration: Duration) -> Animation {
    motion(duration, Easing::OutCubic)
}

pub fn repeating_linear_motion(duration: Duration) -> Animation {
    repeating_motion(duration, Easing::Linear)
}

/// Request another layout-animation sample.
///
/// When called from an element lifecycle GPUI captures the current retained path and invalidates
/// only that subtree. Calls made before an element boundary exists conservatively fall back to the
/// owning view. Prefer `AnimationExt::with_layout_animation_target` for caller-sampled View code.
#[track_caller]
pub fn request_layout_frame(window: &mut Window) {
    window.request_animation_engine_frame(AnimationDriver::Layout);
}

fn element_motion_from_spec(spec: AnimationSpec) -> Animation {
    let mut spec = spec;
    spec.duration = spec.duration.max(MIN_ANIMATION_DURATION);
    Animation::from_spec(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_entrance_keeps_in_flight_motion_and_does_not_replay_on_refresh() {
        let start = Instant::now();
        let duration = Duration::from_millis(200);
        let mut state = SectionEntrance { section: 0, generation: 0, flight: None };
        state.update(0, start, duration, true);
        assert!(state.flight.is_none());
        state.update(1, start, duration, true);
        assert_eq!(state.flight, Some((start, 1.)));
        state.update(0, start + Duration::from_millis(40), duration, true);
        assert_eq!(state.flight, Some((start, 1.)));
        assert_eq!(state.generation, 1);
        let later = start + duration;
        state.update(0, later, duration, true);
        assert_eq!(state.generation, 1);
        state.update(2, later, duration, true);
        assert_eq!(state.flight, Some((later, 1.)));
        state.update(0, later + duration, duration, true);
        assert_eq!(state.flight, Some((later + duration, -1.)));
        state.update(0, later + duration, duration, false);
        state.update(0, later + duration, duration, true);
        assert!(state.flight.is_none());
    }

    #[test]
    fn rapid_tab_switch_does_not_restart_fade() {
        let start = Instant::now();
        let midway = start + Duration::from_millis(80);
        let end = start + TAB_CONTENT_FADE;
        assert_eq!(tab_fade_anchor(None, start), start);
        assert_eq!(tab_fade_anchor(Some(start), midway), start);
        assert_eq!(tab_fade_anchor(Some(start), end), end);
    }

    #[test]
    fn statistics_marks_start_together_without_stagger() {
        let spec = statistics_entrance_spec();
        assert_eq!(spec.delay, Duration::ZERO);
        assert_eq!(spec.duration, Duration::from_millis(260));
        assert_eq!(spec.sample_elapsed(Duration::ZERO).eased_progress, 0.0);
        assert!(spec.sample_elapsed(spec.duration).done);
    }

    #[test]
    fn eased_progress_applies_default_easing() {
        let started_at = Instant::now();
        let duration = Duration::from_millis(100);
        let now = started_at + Duration::from_millis(50);

        let raw = raw_progress(now, started_at, duration);
        let eased = eased_progress(now, started_at, duration);

        assert_eq!(raw, 0.5);
        assert!(eased > raw);
    }

    #[test]
    fn back_easing_reaches_the_target_after_overshoot() {
        assert!(ease_out_back(0.0, 0.22).abs() < f32::EPSILON);
        assert!((ease_out_back(1.0, 0.22) - 1.0).abs() < f32::EPSILON);
        assert!(ease_out_back(0.8, 0.22) > 0.8);
    }

    #[test]
    fn spring_value_settles_at_target() {
        let now = Instant::now();
        let mut spring = SpringValue::new(0.0).with_spring(spring_bouncy());
        spring.retarget(1.0, now);

        assert!(spring.is_animating(now));
        assert!(spring.value(now) < 0.1);

        let later = now + Duration::from_secs(5);
        let sample = spring.sample(later);
        assert!(sample.done);
        assert!((sample.value - 1.0).abs() < f32::EPSILON);
        assert!(!spring.is_animating(later));
    }

    #[test]
    fn spring_value_retarget_preserves_motion_continuity() {
        let now = Instant::now();
        let mut spring = SpringValue::new(0.0).with_spring(spring_smooth());
        spring.retarget(1.0, now);

        let mid = now + Duration::from_millis(120);
        let before = spring.value(mid);
        assert!(before > 0.0 && before < 1.0);
        spring.retarget(0.0, mid);
        let after = spring.value(mid);
        assert!((after - before).abs() < 1e-4);
        assert!(spring.is_animating(mid));
    }

    #[test]
    fn spring_value_reverse_retarget_moves_toward_the_new_target_immediately() {
        let now = Instant::now();
        let mut spring = SpringValue::new(0.0).with_spring(spring_bouncy());
        spring.retarget(1.0, now);

        let reverse_at = now + Duration::from_millis(40);
        let before = spring.sample(reverse_at);
        assert!(before.value > 0.0);
        assert!(before.velocity > 0.0);

        spring.retarget_with_spring(0.0, spring_snappy(), reverse_at);
        let after = spring.sample(reverse_at + Duration::from_millis(10));
        assert!(after.value < before.value);
    }

    #[test]
    fn spring_value_retarget_to_same_target_is_a_no_op() {
        let now = Instant::now();
        let mut spring = SpringValue::new(0.0).with_spring(spring_snappy());
        spring.retarget(1.0, now);

        let mid = now + Duration::from_millis(80);
        let before = spring.value(mid);
        spring.retarget(1.0, mid);
        assert!((spring.value(mid) - before).abs() < f32::EPSILON);
    }

    #[test]
    fn retarget_velocity_preserves_physical_velocity_and_caps_short_distance_momentum() {
        assert_eq!(responsive_retarget_velocity(4.0, -0.5), 0.0);
        assert_eq!(responsive_retarget_velocity(-4.0, 0.5), 0.0);
        assert_eq!(responsive_retarget_velocity(4.0, 0.5), 4.0);
        assert_eq!(responsive_retarget_velocity(-4.0, -0.5), -4.0);

        let capped = responsive_retarget_velocity(100.0, 0.25);
        assert!((capped - 3.0).abs() < f32::EPSILON);
        let capped_negative = responsive_retarget_velocity(-100.0, -0.25);
        assert!((capped_negative + 3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn bouncy_spring_overshoots_the_target() {
        let spring = spring_bouncy();
        let mut peak = 0.0f32;
        for i in 0..200 {
            let t = i as f32 * 0.01;
            peak = peak.max(spring.sample(t));
        }
        assert!(peak > 1.01);
    }
}
