use std::time::{Duration, Instant};

const HIGH_REFRESH_FRAME_BUDGET_HEADROOM: f32 = 0.85;
const HIGH_REFRESH_FRAME_INTERVAL: Duration = Duration::from_millis(8);
// Exactly 1/240 s rounded to the nearest nanosecond. Integer microsecond
// rounding (4_167 us) is one nanosecond slower than Duration::from_secs_f64(1/240),
// so clamping to it changed a genuine 240 Hz interval.
const FASTEST_SUPPORTED_DISPLAY_INTERVAL: Duration = Duration::from_nanos(4_166_667);
const MIN_DYNAMIC_FRAME_BUDGET: Duration = Duration::from_millis(2);
const DEFAULT_DISPLAY_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
const FRAME_GENERATION_WARNING_HEADROOM: f32 = 0.95;
const FRAME_GENERATION_BUDGET_WARN_INTERVAL: Duration = Duration::from_secs(1);
const MIN_PLATFORM_FRAME_INTERVAL: Duration = Duration::from_millis(1);
const MAX_PLATFORM_FRAME_INTERVAL: Duration = Duration::from_secs(1);
const PLATFORM_FRAME_INTERVAL_HINT_MAX_AGE: Duration = Duration::from_secs(2);
const PRESENT_INTERVAL_HINT_MAX_AGE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::window) struct WindowFrameThrottle {
    retry_after: Option<Instant>,
    retry_generation: u64,
    armed_retry_generation: Option<u64>,
    last_frame_started_at: Option<Instant>,
    estimated_frame_interval: Option<Duration>,
    last_platform_frame_started_at: Option<Instant>,
    observed_platform_frame_interval: Option<Duration>,
    last_presented_frame_at: Option<Instant>,
    observed_present_interval: Option<Duration>,
    last_generation_budget_warning_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FrameActivity {
    pub(super) dirty: bool,
    pub(super) pending_present: bool,
    pub(super) window: crate::WindowActivity,
}

impl WindowFrameThrottle {
    pub(in crate::window) fn should_delay(self, now: Instant) -> bool {
        self.retry_after
            .is_some_and(|retry_after| now < retry_after)
    }

    pub(super) fn delay(&mut self, now: Instant, duration: Duration) {
        let retry_after = now + duration;
        if self.retry_after.is_none_or(|current| current < retry_after) {
            self.retry_after = Some(retry_after);
            self.retry_generation = self.retry_generation.saturating_add(1);
            self.armed_retry_generation = None;
        }
    }

    fn clear_if_ready(&mut self, now: Instant) {
        if self
            .retry_after
            .is_some_and(|retry_after| now >= retry_after)
        {
            self.retry_after = None;
            self.armed_retry_generation = None;
        }
    }

    pub(super) fn arm_retry_timer(&mut self) -> Option<(Instant, u64)> {
        let retry_after = self.retry_after?;
        if self.armed_retry_generation == Some(self.retry_generation) {
            return None;
        }
        self.armed_retry_generation = Some(self.retry_generation);
        Some((retry_after, self.retry_generation))
    }

    pub(super) fn retry_timer_fired(&mut self, generation: u64, now: Instant) -> bool {
        if self.retry_generation != generation {
            return false;
        }
        self.armed_retry_generation = None;
        self.clear_if_ready(now);
        !self.should_delay(now)
    }

    pub(in crate::window) fn clear_delay(&mut self) {
        if self.retry_after.is_none() && self.armed_retry_generation.is_none() {
            return;
        }
        self.retry_after = None;
        self.armed_retry_generation = None;
        self.retry_generation = self.retry_generation.wrapping_add(1);
    }

    pub(super) fn record_frame_start(&mut self, now: Instant) {
        if let Some(previous) = self.last_frame_started_at {
            let interval = now.saturating_duration_since(previous);
            if (Duration::from_millis(1)..=Duration::from_millis(100)).contains(&interval) {
                self.estimated_frame_interval = Some(match self.estimated_frame_interval {
                    Some(current) => average_duration(current, interval),
                    None => interval,
                });
            }
        }
        self.last_frame_started_at = Some(now);
    }

    /// Records native frame-callback cadence independently from GPUI draw cadence.
    ///
    /// A compositor may throttle an inactive but visible window well below its display rate.
    /// The watchdog uses this recent interval so it does not repeatedly re-request a frame before
    /// that window's platform callback would normally arrive.
    pub(super) fn record_platform_frame_start(&mut self, now: Instant) {
        if let Some(previous) = self.last_platform_frame_started_at {
            let interval = now.saturating_duration_since(previous);
            if interval >= MIN_PLATFORM_FRAME_INTERVAL {
                self.observed_platform_frame_interval =
                    (interval <= MAX_PLATFORM_FRAME_INTERVAL).then_some(interval);
            }
        }
        self.last_platform_frame_started_at = Some(now);
    }

    /// Returns the most recent platform callback interval while its sample is still useful.
    pub(super) fn platform_frame_interval_hint(self, now: Instant) -> Option<Duration> {
        let last_frame_started_at = self.last_platform_frame_started_at?;
        if now.saturating_duration_since(last_frame_started_at)
            > PLATFORM_FRAME_INTERVAL_HINT_MAX_AGE
        {
            return None;
        }
        self.observed_platform_frame_interval
    }

    /// Records the interval between frames submitted for presentation by this window.
    pub(super) fn record_presented_frame(&mut self, now: Instant) {
        if let Some(previous) = self.last_presented_frame_at {
            let interval = now.saturating_duration_since(previous);
            if interval >= MIN_PLATFORM_FRAME_INTERVAL {
                if interval <= MAX_PLATFORM_FRAME_INTERVAL {
                    self.observed_present_interval = Some(match self.observed_present_interval {
                        Some(current) if current > interval => average_duration(current, interval),
                        _ => interval,
                    });
                } else {
                    // A long idle gap is not this window's presentation cadence.
                    self.observed_present_interval = None;
                }
            }
        }
        self.last_presented_frame_at = Some(now);
    }

    /// Returns the recent presentation interval while its sample is still useful.
    pub(super) fn present_interval_hint(self, now: Instant) -> Option<Duration> {
        let last_presented_frame_at = self.last_presented_frame_at?;
        if now.saturating_duration_since(last_presented_frame_at) > PRESENT_INTERVAL_HINT_MAX_AGE {
            return None;
        }
        self.observed_present_interval
    }

    pub(in crate::window) fn frame_budget(self) -> Duration {
        // A UI burst (WM_SIZE coalescing, a burst of input, several queued
        // animation requests) can start frames far faster than the display can
        // present them. The old lower bound allowed those bursts to shrink the
        // generation budget to one quarter of the fastest supported display
        // interval, so ordinary frames were reported as budget misses and
        // progressive degradation could trigger during a resize. The budget
        // describes time available before a real presentation, so it must never
        // be smaller than the fastest supported display interval.
        let interval = self
            .estimated_frame_interval
            .unwrap_or(DEFAULT_DISPLAY_FRAME_INTERVAL)
            .max(FASTEST_SUPPORTED_DISPLAY_INTERVAL);
        let budget = interval.mul_f32(HIGH_REFRESH_FRAME_BUDGET_HEADROOM);
        budget.clamp(MIN_DYNAMIC_FRAME_BUDGET, DEFAULT_DISPLAY_FRAME_INTERVAL)
    }

    /// Best current estimate of one platform presentation interval.
    ///
    /// Image animation uses this only as a hand-off threshold: media that becomes ready within
    /// one display interval should request the next platform frame and let VSync own cadence,
    /// rather than arming a sub-VSync timer that can wake the foreground executor hundreds of
    /// times per second.
    pub(in crate::window) fn presentation_interval_hint(self) -> Duration {
        self.estimated_frame_interval
            .unwrap_or(DEFAULT_DISPLAY_FRAME_INTERVAL)
            .clamp(MIN_DYNAMIC_FRAME_BUDGET, DEFAULT_DISPLAY_FRAME_INTERVAL)
    }

    pub(super) fn retry_delay(self) -> Duration {
        let frame_interval = self
            .estimated_frame_interval
            .unwrap_or(HIGH_REFRESH_FRAME_INTERVAL);
        frame_interval.clamp(
            FASTEST_SUPPORTED_DISPLAY_INTERVAL,
            HIGH_REFRESH_FRAME_INTERVAL,
        )
    }

    pub(super) fn generation_warning_budget(self) -> Duration {
        self.estimated_frame_interval
            .filter(|interval| *interval <= DEFAULT_DISPLAY_FRAME_INTERVAL)
            .unwrap_or(DEFAULT_DISPLAY_FRAME_INTERVAL)
            .max(FASTEST_SUPPORTED_DISPLAY_INTERVAL)
            .mul_f32(FRAME_GENERATION_WARNING_HEADROOM)
    }

    pub(super) fn should_warn_generation_budget_miss(&mut self, now: Instant) -> bool {
        let should_warn = self.last_generation_budget_warning_at.is_none_or(|last| {
            now.saturating_duration_since(last) >= FRAME_GENERATION_BUDGET_WARN_INTERVAL
        });
        if should_warn {
            self.last_generation_budget_warning_at = Some(now);
        }
        should_warn
    }
}

fn average_duration(current: Duration, sample: Duration) -> Duration {
    let current_micros = current.as_micros();
    let sample_micros = sample.as_micros();
    let average_micros = (current_micros.saturating_mul(3) + sample_micros) / 4;
    Duration::from_micros(average_micros.min(u128::from(u64::MAX)) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_budget_warnings_are_rate_limited() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();

        assert!(throttle.should_warn_generation_budget_miss(now));
        assert!(
            !throttle.should_warn_generation_budget_miss(
                now + FRAME_GENERATION_BUDGET_WARN_INTERVAL / 2
            )
        );
        assert!(
            throttle
                .should_warn_generation_budget_miss(now + FRAME_GENERATION_BUDGET_WARN_INTERVAL)
        );
    }

    #[test]
    fn generation_warning_budget_defaults_to_sixty_hz_headroom() {
        let throttle = WindowFrameThrottle::default();

        assert_eq!(
            throttle.generation_warning_budget(),
            DEFAULT_DISPLAY_FRAME_INTERVAL.mul_f32(FRAME_GENERATION_WARNING_HEADROOM)
        );
    }

    #[test]
    fn generation_warning_budget_tracks_high_refresh_frames() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        let frame_interval = Duration::from_millis(8);
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + frame_interval);

        assert_eq!(
            throttle.generation_warning_budget(),
            frame_interval.mul_f32(FRAME_GENERATION_WARNING_HEADROOM)
        );
    }

    #[test]
    fn generation_warning_budget_ignores_sub_refresh_bursts() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + Duration::from_millis(2));

        assert_eq!(
            throttle.generation_warning_budget(),
            FASTEST_SUPPORTED_DISPLAY_INTERVAL.mul_f32(FRAME_GENERATION_WARNING_HEADROOM)
        );
    }

    #[test]
    fn generation_warning_budget_ignores_slow_interaction_gaps() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + Duration::from_millis(33));

        assert_eq!(
            throttle.generation_warning_budget(),
            DEFAULT_DISPLAY_FRAME_INTERVAL.mul_f32(FRAME_GENERATION_WARNING_HEADROOM)
        );
    }

    #[test]
    fn presentation_interval_hint_defaults_to_sixty_hz() {
        let throttle = WindowFrameThrottle::default();

        assert_eq!(
            throttle.presentation_interval_hint(),
            DEFAULT_DISPLAY_FRAME_INTERVAL
        );
    }

    #[test]
    fn presentation_interval_hint_tracks_observed_high_refresh() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        let interval = Duration::from_micros(4_167);
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + interval);

        assert_eq!(throttle.presentation_interval_hint(), interval);
    }

    #[test]
    fn frame_budget_tracks_observed_display_intervals() {
        for refresh_rate in [60, 120, 144, 165, 240] {
            let mut throttle = WindowFrameThrottle::default();
            let now = Instant::now();
            let interval = Duration::from_secs_f64(1.0 / f64::from(refresh_rate));
            throttle.record_frame_start(now);
            throttle.record_frame_start(now + interval);

            assert_eq!(
                throttle.frame_budget(),
                interval.mul_f32(HIGH_REFRESH_FRAME_BUDGET_HEADROOM),
                "refresh rate: {refresh_rate} Hz"
            );
        }
    }

    #[test]
    fn frame_budget_never_shrinks_below_supported_display_interval() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + Duration::from_millis(2));

        assert_eq!(
            throttle.frame_budget(),
            FASTEST_SUPPORTED_DISPLAY_INTERVAL.mul_f32(HIGH_REFRESH_FRAME_BUDGET_HEADROOM)
        );
    }

    #[test]
    fn retry_delay_uses_observed_high_refresh_interval() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();

        throttle.record_frame_start(now);
        throttle.record_frame_start(now + Duration::from_millis(8));

        assert_eq!(throttle.retry_delay(), Duration::from_millis(8));
    }

    #[test]
    fn retry_delay_tracks_two_hundred_forty_hertz() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.record_frame_start(now);
        throttle.record_frame_start(now + FASTEST_SUPPORTED_DISPLAY_INTERVAL);

        assert_eq!(throttle.retry_delay(), FASTEST_SUPPORTED_DISPLAY_INTERVAL);
    }

    #[test]
    fn retry_delay_is_capped_for_unknown_or_slow_refresh() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();

        assert_eq!(throttle.retry_delay(), HIGH_REFRESH_FRAME_INTERVAL);

        throttle.record_frame_start(now);
        throttle.record_frame_start(now + Duration::from_millis(33));

        assert_eq!(throttle.retry_delay(), HIGH_REFRESH_FRAME_INTERVAL);
    }

    #[test]
    fn clear_delay_invalidates_armed_retry_generation() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.delay(now, Duration::from_millis(8));
        let (_, generation) = throttle
            .arm_retry_timer()
            .expect("delayed throttle should arm one retry");

        throttle.clear_delay();

        assert!(!throttle.should_delay(now));
        assert!(!throttle.retry_timer_fired(generation, now + Duration::from_millis(8)));
    }

    #[test]
    fn long_idle_gaps_do_not_become_watchdog_cadence_hints() {
        let mut throttle = WindowFrameThrottle::default();
        let now = Instant::now();
        throttle.record_presented_frame(now);
        throttle.record_platform_frame_start(now);
        let idle = Duration::from_secs(600);
        throttle.record_presented_frame(now + idle);
        throttle.record_platform_frame_start(now + idle);

        assert_eq!(throttle.present_interval_hint(now + idle), None);
        assert_eq!(throttle.platform_frame_interval_hint(now + idle), None);
    }
}
