use std::time::{Duration, Instant};

/// Native display cadence for retained presentation, independent of UI dispatch.
/// Idle, hidden and notification-backed readiness waits have no deadline.
#[derive(Default)]
pub(super) struct Schedule {
    submission_deadline: Option<Instant>,
    submission_retry_delay: Duration,
    retirement_only: bool,
    hidden: bool,
    #[cfg(any(test, not(target_os = "windows")))]
    interval: Option<Duration>,
    #[cfg(any(test, not(target_os = "windows")))]
    deadline: Option<Instant>,
    #[cfg(any(test, not(target_os = "windows")))]
    native_callbacks: bool,
    #[cfg(any(test, not(target_os = "windows")))]
    native_visible: bool,
    #[cfg(any(test, not(target_os = "windows")))]
    retry_delay: Duration,
}

impl Schedule {
    #[cfg(any(test, not(target_os = "windows")))]
    pub(super) fn set_interval(&mut self, interval: Option<Duration>) {
        self.interval = interval.filter(|interval| !interval.is_zero());
        self.deadline = None;
    }

    pub(super) fn is_enabled(&self) -> bool {
        if self.hidden {
            return false;
        }
        #[cfg(any(test, not(target_os = "windows")))]
        {
            self.interval.is_some() || (self.native_callbacks && self.native_visible)
        }
        #[cfg(all(not(test), target_os = "windows"))]
        {
            false
        }
    }

    #[cfg(any(test, not(target_os = "windows")))]
    pub(super) fn set_native_callbacks(&mut self) {
        self.native_callbacks = true;
    }

    pub(super) fn set_native_visible(&mut self, visible: bool) {
        self.hidden = !visible;
        #[cfg(any(test, not(target_os = "windows")))]
        {
            self.native_visible = visible;
            self.deadline = None;
            self.retry_delay = Duration::ZERO;
        }
        if !visible && !self.retirement_only {
            self.reset_submission_retry();
        }
    }

    pub(super) fn is_hidden(&self) -> bool {
        self.hidden
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        #[cfg(any(test, not(target_os = "windows")))]
        {
            self.deadline
                .into_iter()
                .chain(self.submission_deadline)
                .min()
        }
        #[cfg(all(not(test), target_os = "windows"))]
        {
            self.submission_deadline
        }
    }

    /// Poll only an unsubmitted packet whose GPU resources are still in flight. This is
    /// completion bookkeeping, not an animation clock; native presentation pacing stays intact.
    #[cfg(test)]
    pub(super) fn retry_submission(&mut self, now: Instant, pending: bool) {
        self.retry_work(now, pending, false, None);
    }

    /// A fence-only retirement is not a visual deadline. It may finish even
    /// when a window is hidden; never sample its animation to reclaim memory.
    /// Native feedback bounds retries when a display period is known.
    pub(super) fn retry_work(
        &mut self,
        now: Instant,
        presentation: bool,
        retirement: bool,
        refresh: Option<Duration>,
    ) {
        let presentation = presentation && !self.hidden;
        #[cfg(any(test, not(target_os = "windows")))]
        let presentation = presentation && (!self.native_callbacks || self.native_visible);
        if !presentation && !retirement {
            self.reset_submission_retry();
            return;
        }
        let retirement_only = !presentation;
        let (initial, maximum) = if retirement_only {
            (Duration::from_millis(4), Duration::from_millis(64))
        } else if let Some(period) = refresh.filter(|period| !period.is_zero()) {
            let initial = (period / 8).clamp(Duration::from_micros(500), Duration::from_millis(2));
            let maximum = (period / 2).clamp(initial, Duration::from_millis(16));
            (initial, maximum)
        } else {
            (Duration::from_millis(1), Duration::from_millis(16))
        };
        // A new interactive retry can preempt a slow memory-only deadline.
        // Repeated reports of the same class cannot postpone an armed poll.
        let promoted = self.retirement_only && !retirement_only;
        self.retirement_only = retirement_only;
        if promoted {
            self.submission_retry_delay = initial;
            self.submission_deadline = Some(self.submission_deadline
                .map_or(now + initial, |deadline| deadline.min(now + initial)));
            return;
        }
        if self.submission_deadline.is_some() {
            return;
        }
        self.submission_retry_delay = if self.submission_retry_delay.is_zero() {
            initial
        } else {
            (self.submission_retry_delay * 2).clamp(initial, maximum)
        };
        self.submission_deadline = Some(now + self.submission_retry_delay);
    }

    pub(super) fn retirement_due(&self, now: Instant) -> bool {
        self.retirement_only && self.submission_deadline.is_some_and(|deadline| deadline <= now)
    }

    pub(super) fn begin_submission_retry(&mut self, now: Instant) {
        if self
            .submission_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.submission_deadline = None;
        }
    }

    pub(super) fn reset_submission_retry(&mut self) {
        self.submission_deadline = None;
        self.submission_retry_delay = Duration::ZERO;
        self.retirement_only = false;
    }

    pub(super) fn is_retrying_submission(&self) -> bool {
        self.submission_deadline.is_some()
    }

    /// A discrete animation is already phase-aligned by its native Scene.
    /// Arm the existing owner wait, including immediately after submission,
    /// instead of relying on a second compositor callback to discover it.
    #[cfg(any(test, not(target_os = "windows")))]
    pub(super) fn defer_animation_until(&mut self, now: Instant, deadline: Option<Instant>) -> bool {
        if !self.native_callbacks || !self.is_enabled() {
            return false;
        }
        let Some(deadline) = deadline.filter(|deadline| *deadline > now) else {
            return false;
        };
        self.deadline = Some(deadline);
        self.retry_delay = Duration::ZERO;
        true
    }

    #[cfg(any(test, not(target_os = "windows")))]
    pub(super) fn after_frame(
        &mut self,
        now: Instant,
        pending: bool,
        waiting_for_ready: bool,
        presentation_deadline: Option<Instant>,
        submitted: bool,
    ) {
        if !pending || waiting_for_ready || !self.is_enabled() {
            self.deadline = None;
            self.retry_delay = Duration::ZERO;
            return;
        }
        if self.native_callbacks {
            if submitted {
                self.deadline = None;
                self.retry_delay = Duration::ZERO;
            } else if let Some(deadline) = presentation_deadline.filter(|deadline| *deadline > now)
            {
                self.deadline = Some(deadline);
            } else {
                // Vulkan can defer acquire without a readiness notification. No buffer commit
                // means no Wayland frame callback; retry only this outstanding work, with backoff.
                self.retry_delay = if self.retry_delay.is_zero() {
                    Duration::from_millis(1)
                } else {
                    (self.retry_delay * 2).min(Duration::from_millis(16))
                };
                self.deadline = Some(now + self.retry_delay);
            }
            return;
        }
        self.deadline = self.interval.map(|interval| {
            let next = self
                .deadline
                .map(|deadline| deadline + interval)
                .filter(|deadline| *deadline > now)
                .unwrap_or(now + interval);
            presentation_deadline.map_or(next, |deadline| next.max(deadline))
        });
    }
}

#[cfg(test)]
mod tests;
