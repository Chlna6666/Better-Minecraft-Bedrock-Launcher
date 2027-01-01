//! BMCBL-owned, best-effort allocator maintenance. Never trim an OS working
//! set here: the explicit diagnostics command is a separate operation.

use super::{MemoryStats, trigger_mimalloc_collect};
use gpui::{App, AppContext, Task, Timer};
use std::{
    cell::Cell,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const STARTUP_SETTLE: Duration = Duration::from_secs(4);
const INPUT_QUIET: Duration = Duration::from_secs(3);
const LONG_QUIET: Duration = Duration::from_secs(15);
const HIDDEN_GRACE: Duration = Duration::from_secs(10);
const SWEEP_COOLDOWN: Duration = Duration::from_secs(90);
const SWEEP_TTL_MS: u64 = 8_000;
const POST_SWEEP_SAMPLE: Duration = Duration::from_secs(9);
const GROWTH_KIB: u64 = 64 * 1024;

static MINIMIZED: AtomicBool = AtomicBool::new(false);
static WAKE: Notify = Notify::const_new();
static CLOCK: OnceLock<Instant> = OnceLock::new();
// The deadline is also the unique request token (requests are rate-limited).
// Publishing one atomic prevents reviving a stale epoch with a new deadline.
static SWEEP_REQUEST: AtomicU64 = AtomicU64::new(0);
static COLLECTING: AtomicBool = AtomicBool::new(false);
static COLLECTED: AtomicU64 = AtomicU64::new(0);
static COLLECT_US: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static SEEN_EPOCH: Cell<u64> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Startup,
    Minimized,
    Pressure,
    IdleGrowth,
}

#[derive(Clone, Copy, Default)]
struct Activity {
    ready: bool,
    quiet: bool,
    long_quiet: bool,
    app_inactive: bool,
    main_minimized: bool,
}

#[derive(Clone, Copy, Default)]
struct Reading {
    private_kib: u64,
    available_kib: u64,
    total_kib: u64,
}

#[derive(Default)]
struct Policy {
    startup_seen: Option<Duration>,
    startup_done: bool,
    hidden_since: Option<Duration>,
    last_sweep: Option<Duration>,
    last_private_kib: Option<u64>,
    under_pressure: bool,
    swept_this_pressure: bool,
}

impl Policy {
    fn note_activity(&mut self, now: Duration, activity: Activity, minimized: bool) {
        if activity.ready {
            self.startup_seen.get_or_insert(now);
        }
        if minimized && activity.main_minimized {
            self.hidden_since.get_or_insert(now);
        } else if !activity.main_minimized {
            self.hidden_since = None;
        }
    }

    fn observe_pressure(&mut self, reading: Reading) {
        if reading.total_kib == 0 {
            return;
        }
        // Conservative hysteresis: no repeated sweep when free RAM oscillates
        // around a threshold. Scale the admission threshold with host RAM,
        // capped at 2 GiB so large hosts are not repeatedly swept.
        let low = (reading.total_kib / 12)
            .clamp(256 * 1024, 2 * 1024 * 1024)
            .min(reading.total_kib / 3);
        let high = low.saturating_add(low / 2).min(reading.total_kib);
        if self.under_pressure {
            if reading.available_kib >= high {
                self.under_pressure = false;
                self.swept_this_pressure = false;
            }
        } else if reading.available_kib < low {
            self.under_pressure = true;
            self.swept_this_pressure = false;
        }
    }

    fn admit(
        &mut self,
        now: Duration,
        activity: Activity,
        reading: Reading,
        busy: bool,
    ) -> Option<Reason> {
        self.observe_pressure(reading);
        let visible_since = self.startup_seen?;
        if busy || !activity.quiet || now.saturating_sub(visible_since) < STARTUP_SETTLE {
            return None;
        }
        if self
            .last_sweep
            .is_some_and(|last| now.saturating_sub(last) < SWEEP_COOLDOWN)
        {
            return None;
        }

        let reason = if !self.startup_done {
            Reason::Startup
        } else if activity.app_inactive
            && activity.main_minimized
            && self
                .hidden_since
                .is_some_and(|since| now.saturating_sub(since) >= HIDDEN_GRACE)
        {
            Reason::Minimized
        } else if self.under_pressure && !self.swept_this_pressure {
            Reason::Pressure
        } else if activity.long_quiet
            && self
                .last_private_kib
                .is_some_and(|base| reading.private_kib.saturating_sub(base) >= GROWTH_KIB)
        {
            Reason::IdleGrowth
        } else {
            return None;
        };

        self.startup_done = true;
        self.last_sweep = Some(now);
        self.last_private_kib = (reading.private_kib > 0).then_some(reading.private_kib);
        // Coalesce startup, minimize and pressure into the same opportunity.
        if self
            .hidden_since
            .is_some_and(|since| now.saturating_sub(since) >= HIDDEN_GRACE)
        {
            self.hidden_since = None;
        }
        if self.under_pressure {
            self.swept_this_pressure = true;
        }
        Some(reason)
    }

    fn due_for_sample(&self, now: Duration) -> bool {
        self.startup_seen
            .is_some_and(|visible| now.saturating_sub(visible) >= STARTUP_SETTLE)
            && self
                .last_sweep
                .is_none_or(|last| now.saturating_sub(last) >= SWEEP_COOLDOWN)
    }

    fn observe_after_sweep(&mut self, private_kib: u64) {
        if private_kib > 0 {
            // Only establish a new low-water baseline from observed memory;
            // logical cache bytes and allocator requests are not RSS samples.
            self.last_private_kib = Some(private_kib);
        }
    }

    fn next_delay(&self, now: Duration) -> Duration {
        if let Some(hidden) = self.hidden_since {
            let due = hidden + HIDDEN_GRACE;
            let cooldown = self
                .last_sweep
                .map_or(due, |last| (last + SWEEP_COOLDOWN).max(due));
            return cooldown
                .saturating_sub(now)
                .clamp(Duration::from_secs(5), Duration::from_secs(60));
        }
        if !self.startup_done {
            return if now < Duration::from_secs(30) {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(10)
            };
        }
        if self.under_pressure {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(60)
        }
    }
}

fn monotonic_ms() -> u64 {
    CLOCK
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn live_work() -> bool {
    crate::tasks::task_manager::has_live_work_for_maintenance()
}

/// No thread is created to collect. A request is consumed by a runtime worker
/// only when that worker naturally parks, and only once for this short epoch.
pub(crate) fn runtime_thread_idle() {
    let request = SWEEP_REQUEST.load(Ordering::Acquire);
    if request == 0 {
        return;
    }
    SEEN_EPOCH.with(|seen| {
        if seen.get() == request {
            return;
        }
        if monotonic_ms() > request {
            // Do not act on a stale startup request hours later.
            seen.set(request);
            return;
        }
        if COLLECTING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }

        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                COLLECTING.store(false, Ordering::Release);
            }
        }
        let _permit = Permit;
        seen.set(request);
        if SWEEP_REQUEST.load(Ordering::Acquire) != request
            || monotonic_ms() > request
            || live_work()
        {
            return;
        }
        let started = Instant::now();
        // mi_collect(false) operates on this initialized owner's heap and
        // naturally expired arena pages. It cannot collect arbitrary live
        // heaps on other workers, and must never be replaced by force=true.
        trigger_mimalloc_collect(false);
        COLLECT_US.fetch_add(
            started.elapsed().as_micros().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        COLLECTED.fetch_add(1, Ordering::Release);
    });
}

pub(crate) fn request_after_minimize() {
    MINIMIZED.store(true, Ordering::Release);
    WAKE.notify_one();
}

fn activity(cx: &mut App, ready: fn(&mut App) -> bool) -> Activity {
    let ready = ready(cx)
        && cx
            .try_global::<crate::ui::state::agreement::AgreementState>()
            .is_none_or(|state| state.accepted)
        && cx
            .try_global::<crate::ui::onboarding::state::OnboardingTourState>()
            .is_none_or(|state| !state.blocks_startup());
    #[cfg(windows)]
    let ready = ready && !crate::ui::overlays::storage_migration::visible(cx);

    let main_id = cx
        .try_global::<crate::ui::window::debug::DebugState>()
        .and_then(|state| state.main_window_id);
    let no_drag = !cx.has_active_drag();
    let mut result = Activity {
        ready,
        quiet: no_drag,
        long_quiet: no_drag,
        app_inactive: true,
        main_minimized: false,
    };
    for handle in cx.windows() {
        match handle.update(cx, |_, window, _| {
            (
                window.is_idle_for_memory_maintenance(INPUT_QUIET),
                window.is_idle_for_memory_maintenance(LONG_QUIET),
                window.is_window_active(),
                window.is_minimized(),
            )
        }) {
            Ok((quiet, long_quiet, active, minimized)) => {
                result.quiet &= quiet;
                result.long_quiet &= long_quiet;
                result.app_inactive &= !active;
                if Some(handle.window_id().as_u64()) == main_id {
                    result.main_minimized = minimized;
                }
            }
            Err(_) => {
                // A closing or reentrant window is not a proof of quiescence.
                result.quiet = false;
                result.long_quiet = false;
            }
        }
    }
    result
}

fn read_memory() -> (Reading, MemoryStats) {
    let mut stats = MemoryStats::new();
    stats.refresh();
    let mut system = sysinfo::System::new();
    system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
    (
        Reading {
            private_kib: stats.private_kb,
            available_kib: system.available_memory() / 1024,
            total_kib: system.total_memory() / 1024,
        },
        stats,
    )
}

fn publish_sweep() -> (u64, u64, u64) {
    let before_count = COLLECTED.load(Ordering::Acquire);
    let before_us = COLLECT_US.load(Ordering::Relaxed);
    let epoch = monotonic_ms().saturating_add(SWEEP_TTL_MS);
    SWEEP_REQUEST.store(epoch, Ordering::Release);
    // One no-op makes an existing IO worker eligible to observe the epoch
    // when it next parks. Other workers are never forcibly woken.
    let _ = crate::tasks::runtime::spawn_io(async {});
    (epoch, before_count, before_us)
}

async fn wait_or_minimize(delay: Duration) {
    let timer = Timer::after(delay);
    let minimized = WAKE.notified();
    futures::pin_mut!(timer, minimized);
    let _ = futures::future::select(timer, minimized).await;
}

/// BMCBL owns the timer's lifetime. Keep the GPU/image cache policy separate
/// from allocator arena sampling. Neither task touches the front-end renderer,
/// forces a collection or trims any OS working set.
pub(crate) fn start_application_maintenance(cx: &App, ready: fn(&mut App) -> bool) -> Task<()> {
    let bitmap_maintenance = cx.spawn_idle_bitmap_maintenance();
    cx.spawn(async move |cx| {
        let _bitmap_maintenance = bitmap_maintenance;
        let started = Instant::now();
        let mut policy = Policy::default();
        // Do not even query window state on the first event-loop turn.
        // Resolving the initial native window and paint always goes first.
        wait_or_minimize(Duration::from_secs(1)).await;
        loop {
            let Ok(current) = cx.update(|cx| activity(cx, ready)) else {
                break;
            };
            let now = started.elapsed();
            let minimized = MINIMIZED.swap(false, Ordering::AcqRel);
            policy.note_activity(now, current, minimized);

            if policy.due_for_sample(now) && current.quiet && !live_work() {
                let (reading, before) = cx.background_spawn(async { read_memory() }).await;
                // Recheck after sampling, in case the user interacted or a
                // launch/download started while the background task ran.
                let Ok(current) = cx.update(|cx| activity(cx, ready)) else {
                    break;
                };
                let now = started.elapsed();
                policy.note_activity(now, current, MINIMIZED.swap(false, Ordering::AcqRel));
                if let Some(reason) = policy.admit(now, current, reading, live_work()) {
                    let (epoch, before_count, before_us) = publish_sweep();
                    tracing::debug!(
                        ?reason,
                        epoch,
                        "memory maintenance requested on idle runtime owners"
                    );
                    Timer::after(POST_SWEEP_SAMPLE).await;
                    // Return ordinary runtime parks to the single atomic
                    // load/zero fast path after the bounded request expires.
                    let _ = SWEEP_REQUEST.compare_exchange(
                        epoch,
                        0,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    );
                    let (_, after) = cx.background_spawn(async { read_memory() }).await;
                    policy.observe_after_sweep(after.private_kb);
                    let owners = COLLECTED
                        .load(Ordering::Acquire)
                        .saturating_sub(before_count);
                    tracing::debug!(
                        ?reason,
                        epoch,
                        owners,
                        collect_us = COLLECT_US.load(Ordering::Relaxed).saturating_sub(before_us),
                        working_set_before_kib = before.working_set_kb,
                        working_set_after_kib = after.working_set_kb,
                        private_before_kib = before.private_kb,
                        private_after_kib = after.private_kb,
                        peak_kib = after.peak_working_set_kb,
                        "memory maintenance observations (not a guaranteed RSS reduction)"
                    );
                }
            }
            wait_or_minimize(policy.next_delay(started.elapsed())).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn time(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }
    fn quiet() -> Activity {
        Activity {
            ready: true,
            quiet: true,
            long_quiet: true,
            app_inactive: false,
            main_minimized: false,
        }
    }
    fn memory(private: u64, available: u64) -> Reading {
        Reading {
            private_kib: private * 1024,
            available_kib: available * 1024,
            total_kib: 16 * 1024 * 1024,
        }
    }

    #[test]
    fn startup_requires_visible_content_grace_and_no_active_work() {
        let mut p = Policy::default();
        let m = memory(256, 4096);
        assert_eq!(p.admit(time(0), quiet(), m, false), None);
        p.note_activity(time(10), quiet(), false);
        assert!(!p.due_for_sample(time(13)));
        assert!(p.due_for_sample(time(14)));
        assert_eq!(p.admit(time(13), quiet(), m, false), None);
        assert_eq!(p.admit(time(14), quiet(), m, true), None);
        let mut active = quiet();
        active.quiet = false;
        assert_eq!(p.admit(time(15), active, m, false), None);
        assert_eq!(p.admit(time(16), quiet(), m, false), Some(Reason::Startup));
        assert!(!p.due_for_sample(time(30)));
        assert!(p.due_for_sample(time(106)));
        assert_eq!(p.admit(time(200), quiet(), m, false), None);
    }

    #[test]
    fn minimize_is_debounced_and_restore_cancels() {
        let mut p = Policy::default();
        let m = memory(256, 4096);
        p.note_activity(time(0), quiet(), false);
        assert_eq!(p.admit(time(4), quiet(), m, false), Some(Reason::Startup));
        let hidden = Activity {
            ready: false,
            quiet: true,
            long_quiet: true,
            app_inactive: true,
            main_minimized: true,
        };
        p.note_activity(time(100), hidden, true);
        assert_eq!(p.admit(time(105), hidden, m, false), None);
        p.note_activity(time(106), quiet(), false);
        assert_eq!(p.admit(time(120), quiet(), m, false), None);
        p.note_activity(time(121), hidden, true);
        assert_eq!(
            p.admit(time(131), hidden, m, false),
            Some(Reason::Minimized)
        );
        assert_eq!(p.admit(time(300), hidden, m, false), None);
    }

    #[test]
    fn pressure_hysteresis_sweeps_once_and_respects_cooldown() {
        let mut p = Policy::default();
        let normal = memory(256, 4096);
        let pressure = memory(256, 512);
        p.note_activity(time(0), quiet(), false);
        assert_eq!(
            p.admit(time(4), quiet(), normal, false),
            Some(Reason::Startup)
        );
        assert_eq!(p.admit(time(20), quiet(), pressure, false), None);
        assert_eq!(p.admit(time(100), quiet(), pressure, true), None);
        assert_eq!(
            p.admit(time(101), quiet(), pressure, false),
            Some(Reason::Pressure)
        );
        assert_eq!(p.admit(time(300), quiet(), pressure, false), None);
        assert_eq!(p.admit(time(301), quiet(), normal, false), None);
        assert_eq!(
            p.admit(time(302), quiet(), pressure, false),
            Some(Reason::Pressure)
        );
    }

    #[test]
    fn idle_growth_requires_actual_growth_and_long_quiet() {
        let mut p = Policy::default();
        let normal = memory(256, 4096);
        p.note_activity(time(0), quiet(), false);
        assert_eq!(
            p.admit(time(4), quiet(), normal, false),
            Some(Reason::Startup)
        );
        p.observe_after_sweep(192 * 1024);
        let mut a = quiet();
        a.long_quiet = false;
        assert_eq!(p.admit(time(120), a, memory(384, 4096), false), None);
        assert_eq!(p.admit(time(130), quiet(), memory(240, 4096), false), None);
        assert_eq!(
            p.admit(time(140), quiet(), memory(260, 4096), false),
            Some(Reason::IdleGrowth)
        );
        assert_eq!(p.admit(time(300), quiet(), memory(260, 4096), false), None);
    }
}
