use gpui::{AnimationSpec, Bounds, Easing, PaintQuad, Pixels, Point, Window};
use std::cell::Cell;
use std::time::{Duration, Instant};

/// Paint-only state. Selection, IME and scroll reveal always use the real caret.
#[derive(Default)]
pub(super) struct CaretMotion(Cell<Option<Slide>>);

#[derive(Clone, Copy)]
struct Slide {
    generation: u64,
    from: Point<Pixels>,
    target: Point<Pixels>,
    started: Instant,
    duration: Duration,
    initial_slope: f32,
}

impl Slide {
    fn sample(self, now: Instant) -> (Point<Pixels>, bool) {
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.duration {
            return (self.target, false);
        }
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        // Cubic Hermite with zero final velocity. Slopes in [0, 3] cannot overshoot.
        let progress = t * (t * (3.0 - 2.0 * t) + self.initial_slope * (1.0 - t).powi(2));
        (self.from + (self.target - self.from) * progress, true)
    }

    fn horizontal_velocity(self, now: Instant) -> Pixels {
        let seconds = self.duration.as_secs_f32();
        let t = now.saturating_duration_since(self.started).as_secs_f32() / seconds;
        let slope = (1.0 - t) * (6.0 * t + self.initial_slope * (1.0 - 3.0 * t));
        (self.target.x - self.from.x) * (slope / seconds)
    }

    // Express the remaining Hermite segment as a Bezier with linear time.
    // A blink restart mid-flight can then resume at the same position and speed.
    fn remaining_spec(self, now: Instant) -> AnimationSpec {
        let elapsed = now.saturating_duration_since(self.started);
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        let slope = (6.0 * t + self.initial_slope * (1.0 - 3.0 * t))
            / (1.0 + (2.0 - self.initial_slope) * t);
        AnimationSpec::new(self.duration.saturating_sub(elapsed)).ease(Easing::CubicBezier {
            x1: 1.0 / 3.0,
            y1: slope / 3.0,
            x2: 2.0 / 3.0,
            y2: 1.0,
        })
    }
}

impl CaretMotion {
    pub(super) fn reset(&self) {
        self.0.set(None);
    }

    pub(super) fn apply(
        &self,
        cursor: &mut Option<PaintQuad>,
        viewport: Bounds<Pixels>,
        generation: u64,
        window: &Window,
    ) -> Option<(Point<Pixels>, AnimationSpec)> {
        let Some(quad) = cursor.as_mut().filter(|q| q.bounds.intersects(&viewport)) else {
            self.reset();
            return None;
        };
        // Keep parent layout changes out of the trajectory.
        let target = quad.bounds.origin - viewport.origin;
        let now = window.animation_time();
        let (position, moving) = self.advance(
            target,
            generation,
            now,
            crate::core::ui_prefs::reduced_motion,
        );
        if moving {
            if window.supports_blinking_quad() {
                return self
                    .0
                    .get()
                    .map(|slide| (position - target, slide.remaining_spec(now)));
            }
            // Blur and scroll captures cannot retain independent scene tracks.
            quad.bounds.origin = viewport.origin + position;
            window.request_animation_frame();
        }
        None
    }

    fn advance(
        &self,
        target: Point<Pixels>,
        generation: u64,
        now: Instant,
        reduced_motion: impl FnOnce() -> bool,
    ) -> (Point<Pixels>, bool) {
        let mut slide = Slide {
            generation,
            from: target,
            target,
            started: now,
            duration: Duration::ZERO,
            initial_slope: 1.5,
        };
        if let Some(previous) = self.0.get() {
            if previous.target == target {
                // A blink restart (e.g. key-down) must not restart a slide.
                slide = Slide {
                    generation,
                    ..previous
                };
            } else if previous.generation != generation && !reduced_motion() {
                // A new edit or click interrupts the current trajectory. Scrolling
                // alone leaves the generation unchanged and follows the text exactly.
                let (from, moving) = previous.sample(now);
                slide.from = from;
                let distance = (target - slide.from).magnitude();
                if distance >= 0.5 {
                    // Let one keystroke read clearly, then catch up during auto-repeat.
                    let base = if moving { 0.052 } else { 0.084 };
                    slide.duration = Duration::from_secs_f64((base + distance * 0.0004).min(0.15));
                    if moving && previous.from.y == from.y && from.y == target.y {
                        let dx = target.x - from.x;
                        let slope =
                            previous.horizontal_velocity(now) / dx * slide.duration.as_secs_f32();
                        slide.initial_slope = slope.clamp(0.0, 3.0);
                    }
                }
            }
        }
        self.0.set(Some(slide));
        slide.sample(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    fn pos(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn one_character_slides_both_ways_then_stops() {
        let caret = CaretMotion::default();
        let start = Instant::now();
        for (a, b) in [(0., 8.), (16., 0.), (0., 23.5)] {
            caret.reset();
            let from = pos(a, 0.);
            let to = pos(b, 0.);
            assert_eq!(caret.advance(from, 0, start, || false), (from, false));
            assert_eq!(caret.advance(to, 1, start, || false), (from, true));
            let mut previous = 0.;
            for ms in [16, 33, 50, 66] {
                let (p, moving) = caret.advance(to, 1, start + Duration::from_millis(ms), || false);
                let progress = (p.x - from.x) / (to.x - from.x);
                assert!(moving && progress > previous && progress < 1.);
                previous = progress;
            }
            assert_eq!(
                caret.advance(to, 1, start + Duration::from_millis(100), || false),
                (to, false)
            );
        }
    }

    #[test]
    fn held_backspace_preserves_velocity_without_queuing_steps() {
        let caret = CaretMotion::default();
        let mut now = Instant::now();
        caret.advance(pos(240., 0.), 0, now, || false);
        for step in 1..=30 {
            let target = pos(240. - step as f32 * 8., 0.);
            let before = caret.0.get().unwrap();
            let (p, moving) = caret.advance(target, step, now, || false);
            assert!(moving);
            assert_eq!(p, before.sample(now).0);
            if step > 1 {
                let after = caret.0.get().unwrap();
                let delta = after.horizontal_velocity(now) - before.horizontal_velocity(now);
                assert!(delta.abs() < px(0.01));
            }
            now += Duration::from_millis(33);
            let (next, _) = caret.advance(target, step, now, || false);
            assert!(next.x < p.x && next.x >= target.x && next.x - target.x < px(8.));
        }
        assert_eq!(
            caret.advance(pos(0., 0.), 30, now + Duration::from_millis(60), || false),
            (pos(0., 0.), false)
        );
    }

    #[test]
    fn click_across_lines_can_reverse_mid_slide() {
        let caret = CaretMotion::default();
        let now = Instant::now();
        let a = pos(10., 21.);
        let b = pos(410., 231.);
        caret.advance(a, 0, now, || false);
        caret.advance(b, 1, now, || false);
        let mid = now + Duration::from_millis(40);
        let (turn, _) = caret.advance(b, 2, mid, || false);
        assert!(a.x < turn.x && turn.x < b.x && a.y < turn.y && turn.y < b.y);
        assert_eq!(caret.advance(a, 3, mid, || false), (turn, true));
        assert_eq!(
            caret.advance(a, 3, mid + Duration::from_millis(150), || false),
            (a, false)
        );
    }

    #[test]
    fn retained_and_captured_motion_match_after_blink_restart() {
        let start = Instant::now();
        for initial_slope in [0., 0.6, 1.5, 3.] {
            let slide = Slide {
                generation: 1,
                from: pos(100., 0.),
                target: pos(0., 250.),
                started: start,
                duration: Duration::from_millis(100),
                initial_slope,
            };
            for ms in [0, 17, 55, 98] {
                let now = start + Duration::from_millis(ms);
                let spec = slide.remaining_spec(now);
                let (from, _) = slide.sample(now);
                for t in [0., 0.25, 0.5, 0.75, 1.] {
                    let retained = from + (slide.target - from) * spec.easing.sample(t);
                    let (captured, _) = slide.sample(now + spec.duration.mul_f32(t));
                    assert!((retained - captured).magnitude() < 0.01);
                }
            }
        }
    }

    #[test]
    fn scrolling_reset_and_reduced_motion_are_immediate() {
        let caret = CaretMotion::default();
        let now = Instant::now();
        caret.advance(pos(0., 10.), 1, now, || false);
        let p = pos(12., 32.);
        assert_eq!(caret.advance(p, 1, now, || panic!()), (p, false));
        let q = pos(20., 32.);
        assert_eq!(caret.advance(q, 2, now, || true), (q, false));
        caret.reset();
        assert_eq!(caret.advance(p, 3, now, || panic!()), (p, false));
    }
}
