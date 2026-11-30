use super::*;

#[test]
fn idle_and_hidden_windows_have_no_deadline() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_interval(Some(Duration::from_millis(10)));
    schedule.after_frame(now, false, false, None, false);
    assert_eq!(schedule.deadline(), None);
    schedule.after_frame(now, true, false, None, false);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(10)));
    schedule.set_interval(None);
    schedule.after_frame(now, true, false, None, false);
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn readiness_suspends_deadlines_without_disabling_cadence() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_interval(Some(Duration::from_millis(10)));
    schedule.after_frame(now, true, true, None, false);
    assert!(schedule.is_enabled());
    assert_eq!(schedule.deadline(), None);
    schedule.after_frame(now, true, false, None, false);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(10)));
}

#[test]
fn explicit_frame_limit_and_missed_deadlines_do_not_queue_old_samples() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_interval(Some(Duration::from_millis(10)));
    let limited = now + Duration::from_millis(100);
    schedule.after_frame(now, true, false, Some(limited), false);
    assert_eq!(schedule.deadline(), Some(limited));
    let resumed = now + Duration::from_millis(200);
    schedule.after_frame(resumed, true, false, Some(limited), false);
    assert_eq!(
        schedule.deadline(),
        Some(resumed + Duration::from_millis(10))
    );
}

#[test]
fn zero_interval_cannot_start_a_busy_loop() {
    let mut schedule = Schedule::default();
    schedule.set_interval(Some(Duration::ZERO));
    schedule.after_frame(Instant::now(), true, false, None, false);
    assert!(!schedule.is_enabled());
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn submission_cost_does_not_accumulate_into_display_cadence() {
    let now = Instant::now();
    let interval = Duration::from_millis(10);
    let mut schedule = Schedule::default();
    schedule.set_interval(Some(interval));
    schedule.after_frame(now, true, false, None, false);
    schedule.after_frame(
        now + interval + Duration::from_millis(3),
        true,
        false,
        None,
        false,
    );
    assert_eq!(schedule.deadline(), Some(now + interval * 2));
}

#[test]
fn native_callbacks_wait_after_submission_and_respect_explicit_limits() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_native_callbacks();
    schedule.set_native_visible(true);
    assert!(schedule.is_enabled());
    schedule.after_frame(now, true, false, None, true);
    assert_eq!(schedule.deadline(), None);
    let limited = now + Duration::from_millis(20);
    schedule.after_frame(now, true, false, Some(limited), false);
    assert_eq!(schedule.deadline(), Some(limited));
    schedule.after_frame(limited, true, false, Some(limited), true);
    assert_eq!(schedule.deadline(), None);
    schedule.after_frame(now, true, true, Some(limited), false);
    assert_eq!(schedule.deadline(), None);
    schedule.after_frame(now, false, false, Some(limited), false);
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn discrete_animation_arms_absolute_wait_after_native_submission() {
    let now = Instant::now();
    let deadline = now + Duration::from_millis(500);
    let mut schedule = Schedule::default();
    schedule.set_native_callbacks();
    schedule.set_native_visible(true);
    schedule.after_frame(now, true, false, None, true);
    assert_eq!(schedule.deadline(), None);
    assert!(schedule.defer_animation_until(now, Some(deadline)));
    assert_eq!(schedule.deadline(), Some(deadline));
    // A compositor callback between edges cannot restart the interval.
    assert!(schedule.defer_animation_until(now + Duration::from_millis(17), Some(deadline)));
    assert_eq!(schedule.deadline(), Some(deadline));
    assert!(!schedule.defer_animation_until(deadline, Some(deadline)));
    // Fence retirement remains independent and may wake sooner.
    schedule.retry_work(now, false, true, None);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(4)));
    schedule.set_native_visible(false);
    assert!(!schedule.defer_animation_until(now, Some(deadline)));
}

#[test]
fn deferred_native_acquire_backs_off_and_stops_on_hide_or_completion() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_native_callbacks();
    schedule.set_native_visible(true);
    for delay in [1, 2, 4, 8, 16, 16] {
        schedule.after_frame(now, true, false, None, false);
        assert_eq!(
            schedule.deadline(),
            Some(now + Duration::from_millis(delay))
        );
    }
    schedule.after_frame(now, true, false, None, true);
    assert_eq!(schedule.deadline(), None);
    schedule.after_frame(now, true, false, None, false);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
    schedule.set_native_visible(false);
    schedule.after_frame(now, true, false, None, false);
    assert!(!schedule.is_enabled());
    assert_eq!(schedule.deadline(), None);
    schedule.set_native_visible(true);
    schedule.after_frame(now, false, false, None, false);
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn gpu_only_retirement_poll_backs_off_and_stops_without_visual_work() {
    let mut now = Instant::now();
    let mut schedule = Schedule::default();
    // No UI animation interval, active Scene request or presentation clock.
    for delay_ms in [1, 2, 4, 8, 16, 16] {
        schedule.retry_submission(now, true);
        assert_eq!(
            schedule.deadline(),
            Some(now + Duration::from_millis(delay_ms))
        );
        now = schedule.deadline().expect("armed retirement poll");
        schedule.begin_submission_retry(now);
    }
    schedule.retry_submission(now, true);
    schedule.retry_submission(now, false);
    assert!(!schedule.is_retrying_submission());
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn new_reports_do_not_postpone_an_existing_submission_retry() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.retry_submission(now, true);
    for elapsed_us in [100, 200, 500, 900] {
        schedule.retry_submission(now + Duration::from_micros(elapsed_us), true);
        assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
    }
    schedule.retry_submission(now + Duration::from_millis(2), true);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
    schedule.begin_submission_retry(now + Duration::from_millis(2));
    schedule.retry_submission(now + Duration::from_millis(2), true);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(4)));
}

#[test]
fn successful_submission_resets_backoff_before_polling_remaining_retirements() {
    let mut now = Instant::now();
    let mut schedule = Schedule::default();
    for delay_ms in [1, 2, 4, 8, 16] {
        schedule.retry_submission(now, true);
        assert_eq!(
            schedule.deadline(),
            Some(now + Duration::from_millis(delay_ms))
        );
        now = schedule.deadline().expect("pending retry");
        schedule.begin_submission_retry(now);
    }
    schedule.reset_submission_retry();
    schedule.retry_submission(now, true);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
}

#[test]
fn early_ready_notification_does_not_consume_a_future_retry() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.retry_submission(now, true);
    schedule.begin_submission_retry(now + Duration::from_micros(100));
    schedule.retry_submission(now + Duration::from_micros(100), true);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
}

#[test]
fn hidden_native_window_cancels_submission_retry_and_resumes_with_fresh_backoff() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_native_callbacks();
    schedule.set_native_visible(true);
    schedule.retry_submission(now, true);
    assert!(schedule.is_retrying_submission());
    schedule.set_native_visible(false);
    schedule.retry_submission(now, true);
    assert_eq!(schedule.deadline(), None);
    schedule.set_native_visible(true);
    schedule.retry_submission(now, true);
    assert_eq!(schedule.deadline(), Some(now + Duration::from_millis(1)));
}

#[test]
fn retirement_survives_hidden_window_and_interactive_work_preempts_it() {
    let now = Instant::now();
    let mut schedule = Schedule::default();
    schedule.set_native_callbacks();
    schedule.set_native_visible(true);
    schedule.retry_work(now, false, true, None);
    schedule.set_native_visible(false);
    assert!(schedule.retirement_due(now + Duration::from_millis(4)));
    schedule.set_native_visible(true);
    schedule.retry_work(now, true, true, Some(Duration::from_millis(4)));
    assert_eq!(schedule.deadline(), Some(now + Duration::from_micros(500)));
    assert!(!schedule.retirement_due(now + Duration::from_millis(4)));
}

#[test]
fn native_refresh_caps_interactive_retry_but_not_retirement() {
    let mut now = Instant::now();
    let mut schedule = Schedule::default();
    for micros in [500, 1000, 2000, 2000] {
        schedule.retry_work(now, true, false, Some(Duration::from_millis(4)));
        assert_eq!(schedule.deadline(), Some(now + Duration::from_micros(micros)));
        now += Duration::from_micros(micros);
        schedule.begin_submission_retry(now);
    }
    schedule.reset_submission_retry();
    for millis in [4, 8, 16, 32, 64, 64] {
        schedule.retry_work(now, false, true, Some(Duration::from_millis(4)));
        now += Duration::from_millis(millis);
        assert!(schedule.retirement_due(now));
        schedule.begin_submission_retry(now);
    }
}
