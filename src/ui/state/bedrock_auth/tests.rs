use super::*;
use std::time::Duration;

#[test]
fn phase_change_clears_stale_feedback_and_copy_state() {
    let mut state = BedrockAuthState::default();
    state.feedback = Some("failure".to_owned());
    state.copied = Some("code");
    let mut snapshot = AuthSnapshot::signed_out();
    snapshot.phase = AuthPhase::RequestingCode;
    state.apply_snapshot(snapshot, Instant::now());
    assert!(state.feedback.is_none());
    assert!(state.copied.is_none());
}

fn profile(id: &str) -> XboxProfile {
    XboxProfile {
        xuid: id.to_owned(),
        gamertag: id.to_owned(),
        display_name: id.to_owned(),
        gamerscore: None,
        avatar_url: None,
    }
}

#[test]
fn removal_retains_row_for_exit_and_reinsertion_reverses_it() {
    let now = Instant::now();
    let mut state = BedrockAuthState::default();
    let mut snapshot = AuthSnapshot::signed_out();
    snapshot.accounts.push(profile("first"));
    state.apply_snapshot(snapshot.clone(), now);
    state.account_page_active = true;
    state.apply_snapshot(AuthSnapshot::signed_out(), now);
    assert_eq!(state.rows.len(), 1);
    assert_eq!(state.rows[0].presence.target(), 0.0);
    let interrupted = now + Duration::from_millis(80);
    let before = state.rows[0].presence.value(interrupted);
    state.apply_snapshot(snapshot, interrupted);
    assert_eq!(state.rows.len(), 1);
    assert!((state.rows[0].presence.value(interrupted) - before).abs() < 0.0001);
    assert_eq!(state.rows[0].presence.target(), 1.0);
}

#[test]
fn changing_active_account_does_not_reorder_saved_rows() {
    let now = Instant::now();
    let mut state = BedrockAuthState::default();
    let mut snapshot = AuthSnapshot::signed_out();
    snapshot.accounts = vec![profile("first"), profile("second")];
    snapshot.active_account_id = Some("first".to_owned());
    state.apply_snapshot(snapshot.clone(), now);
    snapshot.active_account_id = Some("second".to_owned());
    state.apply_snapshot(snapshot, now + Duration::from_millis(10));
    assert_eq!(state.rows[0].profile.xuid, "first");
    assert_eq!(state.rows[1].profile.xuid, "second");
    assert_eq!(state.snapshot.active_account_id.as_deref(), Some("second"));
}

#[test]
fn completed_exit_is_pruned_on_the_next_snapshot() {
    let now = Instant::now();
    let mut state = BedrockAuthState::default();
    let mut snapshot = AuthSnapshot::signed_out();
    snapshot.accounts.push(profile("first"));
    state.apply_snapshot(snapshot, now);
    state.apply_snapshot(AuthSnapshot::signed_out(), now);
    state.apply_snapshot(AuthSnapshot::signed_out(), now + Duration::from_secs(2));
    assert!(state.rows.is_empty());
}

#[test]
fn failed_switch_keeps_retry_target_distinct_from_active_account() {
    let now = Instant::now();
    let mut state = BedrockAuthState::default();
    let mut snapshot = AuthSnapshot::signed_out();
    snapshot.accounts = vec![profile("first"), profile("second")];
    snapshot.active_account_id = Some("first".to_owned());
    state.retry_account_id = Some("second".to_owned());
    snapshot.phase = AuthPhase::Error;
    state.apply_snapshot(snapshot.clone(), now);
    assert_eq!(state.snapshot.active_account_id.as_deref(), Some("first"));
    assert_eq!(state.retry_account_id.as_deref(), Some("second"));
    snapshot.active_account_id = Some("second".to_owned());
    snapshot.phase = AuthPhase::SignedIn;
    state.apply_snapshot(snapshot, now);
    assert!(state.retry_account_id.is_none());
}

#[test]
fn account_feedback_does_not_discard_a_moving_tail() {
    let now = Instant::now();
    let mut value = account_motion(0.0, motion::FEEDBACK_RESPONSE);
    value.retarget(1.0, now);
    assert!(!value.sample(now + Duration::from_millis(140)).done);
    assert!(value.sample(now + Duration::from_millis(400)).done);
}
