use crate::core::linux_runtime::{LinuxInstallPlan, LinuxRuntimeCheck, setup::SetupPlan};
use crate::tasks::task_manager::TaskSnapshot;
use gpui::{Global, SharedString};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinuxRuntimeStatus {
    #[default]
    Idle,
    Checking,
    Missing,
    Installing,
    Ready,
    Error,
}

#[derive(Default)]
pub struct LinuxRuntimeState {
    pub visible: bool,
    pub check_started: bool,
    pub request_id: u64,
    pub status: LinuxRuntimeStatus,
    pub error_message: Option<SharedString>,
    pub install_task_id: Option<Arc<str>>,
    pub install_snapshot: Option<Arc<TaskSnapshot>>,
    pub install_logs: Arc<[Arc<str>]>,
    pub install_log_version: u64,
    pub(crate) check: Option<LinuxRuntimeCheck>,
    pub(crate) children: Vec<Arc<TaskSnapshot>>,
    pub(crate) host_snapshot: Option<Arc<TaskSnapshot>>,
    pub(crate) runner_snapshot: Option<Arc<TaskSnapshot>>,
    pub(crate) steps_total: usize,
    pub(crate) steps_done: usize,
    pub(crate) cancel_requested: bool,
    pub(crate) expanded: bool,
    pub(crate) details_expanded: bool,
    held_for_onboarding: bool,
    dismissed: bool,
    explicit_check: bool,
}
impl Global for LinuxRuntimeState {}

impl LinuxRuntimeState {
    pub(crate) fn hold_for_onboarding(&mut self, hold: bool) {
        self.held_for_onboarding = hold;
        if hold {
            self.visible = false;
        }
    }
    pub(crate) fn release_onboarding(&mut self) {
        self.held_for_onboarding = false;
        self.visible = !self.dismissed
            && matches!(
                self.status,
                LinuxRuntimeStatus::Missing | LinuxRuntimeStatus::Error
            );
    }
    pub fn begin_check(&mut self, show_while_checking: bool) -> Option<u64> {
        if self.status == LinuxRuntimeStatus::Installing {
            if show_while_checking && !self.held_for_onboarding {
                self.visible = true;
                self.dismissed = false;
            }
            return None;
        }
        self.check_started = true;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.status = LinuxRuntimeStatus::Checking;
        self.error_message = None;
        self.check = None;
        self.clear_progress();
        self.explicit_check = show_while_checking;
        self.dismissed = false;
        self.visible = show_while_checking && !self.held_for_onboarding;
        Some(self.request_id)
    }
    pub(crate) fn begin_legacy_check(&mut self, show: bool) -> Option<u64> {
        let id = self.begin_check(show);
        // The legacy modal has no success surface; retain its existing
        // behaviour of closing as soon as verification is successful.
        if id.is_some() {
            self.explicit_check = false;
        }
        id
    }
    fn clear_progress(&mut self) {
        self.install_task_id = None;
        self.install_snapshot = None;
        self.install_logs = Arc::from([]);
        self.install_log_version = 0;
        self.host_snapshot = None;
        self.runner_snapshot = None;
        self.children.clear();
        self.steps_total = 0;
        self.steps_done = 0;
        self.cancel_requested = false;
        self.expanded = false;
        self.details_expanded = false;
    }
    pub fn apply_check(&mut self, request_id: u64, check: LinuxRuntimeCheck) -> bool {
        if self.request_id != request_id {
            return false;
        }
        let ready = check.is_ready();
        self.status = if ready {
            LinuxRuntimeStatus::Ready
        } else {
            LinuxRuntimeStatus::Missing
        };
        self.visible =
            !self.held_for_onboarding && !self.dismissed && (!ready || self.explicit_check);
        self.error_message = None;
        self.check = Some(check);
        self.clear_progress();
        true
    }
    pub fn set_check_error(&mut self, request_id: u64, error: impl Into<SharedString>) -> bool {
        if self.request_id != request_id {
            return false;
        }
        self.visible = !self.held_for_onboarding && !self.dismissed;
        self.status = LinuxRuntimeStatus::Error;
        self.error_message = Some(error.into());
        true
    }
    // The legacy UI continues to offer its single system-package operation.
    // Both UIs share cancellation and detection state, but it does not
    // silently adopt the new multi-stage workflow.
    pub(crate) fn begin_legacy_install(&mut self) -> Option<(u64, LinuxInstallPlan)> {
        if self.status == LinuxRuntimeStatus::Installing {
            return None;
        }
        let plan = self.check.as_ref()?.install_plan.clone()?;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.status = LinuxRuntimeStatus::Installing;
        self.visible = true;
        self.error_message = None;
        self.dismissed = false;
        self.clear_progress();
        Some((self.request_id, plan))
    }
    pub(crate) fn attach_install_task(&mut self, request_id: u64, id: Arc<str>) -> bool {
        self.attach_task(request_id, id)
    }
    pub(crate) fn apply_install_logs(
        &mut self,
        request_id: u64,
        id: &str,
        logs: Arc<[Arc<str>]>,
        version: u64,
    ) -> bool {
        if self.request_id != request_id
            || self.install_task_id.as_deref() != Some(id)
            || version < self.install_log_version
        {
            return false;
        }
        self.install_logs = logs;
        self.install_log_version = version;
        true
    }
    pub(crate) fn apply_install_snapshot(
        &mut self,
        request_id: u64,
        snapshot: Arc<TaskSnapshot>,
    ) -> bool {
        if self.request_id != request_id
            || self.install_task_id.as_deref() != Some(snapshot.id.as_ref())
            || self
                .install_snapshot
                .as_ref()
                .is_some_and(|current| current.sequence > snapshot.sequence)
        {
            return false;
        }
        self.install_snapshot = Some(snapshot);
        true
    }
    pub(crate) fn begin_install(&mut self) -> Option<(u64, SetupPlan)> {
        if !matches!(
            self.status,
            LinuxRuntimeStatus::Missing | LinuxRuntimeStatus::Error
        ) {
            return None;
        }
        let plan = self.check.as_ref()?.setup.clone();
        if !plan.can_install() {
            return None;
        }
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.visible = true;
        self.dismissed = false;
        self.status = LinuxRuntimeStatus::Installing;
        self.error_message = None;
        self.clear_progress();
        // Include the final independent compatibility check, not merely the
        // downloads. A complete transfer alone never counts as a ready setup.
        self.steps_total =
            usize::from(plan.host.is_some()) + usize::from(plan.bundle.is_some()) + 1;
        Some((self.request_id, plan))
    }
    pub(crate) fn attach_task(&mut self, request_id: u64, id: Arc<str>) -> bool {
        if self.request_id != request_id || self.status != LinuxRuntimeStatus::Installing {
            return false;
        }
        self.install_task_id = Some(id);
        self.install_snapshot = None;
        true
    }
    pub(crate) fn record_task(
        &mut self,
        request_id: u64,
        host: bool,
        snapshot: Arc<TaskSnapshot>,
        children: Vec<Arc<TaskSnapshot>>,
    ) {
        if self.request_id != request_id
            || self.install_task_id.as_deref() != Some(snapshot.id.as_ref())
        {
            return;
        }
        let destination = if host {
            &mut self.host_snapshot
        } else {
            &mut self.runner_snapshot
        };
        *destination = Some(snapshot.clone());
        self.install_snapshot = Some(snapshot);
        if !host {
            self.children = children;
        }
    }
    pub(crate) fn complete_step(&mut self, request_id: u64) {
        if self.request_id == request_id {
            self.steps_done += 1;
            self.install_task_id = None;
            self.install_snapshot = None;
        }
    }
    pub(crate) fn finish(
        &mut self,
        request_id: u64,
        check: LinuxRuntimeCheck,
        error: Option<String>,
        cancelled: bool,
    ) {
        if self.request_id != request_id {
            return;
        }
        let ready = check.is_ready();
        self.check = Some(check);
        self.install_task_id = None;
        self.install_snapshot = None;
        self.status = if cancelled {
            if ready {
                LinuxRuntimeStatus::Ready
            } else {
                LinuxRuntimeStatus::Missing
            }
        } else if error.is_some() || !ready {
            LinuxRuntimeStatus::Error
        } else {
            self.steps_done = self.steps_total;
            LinuxRuntimeStatus::Ready
        };
        self.error_message = error.map(SharedString::from);
        if cancelled {
            self.cancel_requested = false;
        }
    }
    pub(crate) fn set_install_error(&mut self, request_id: u64, error: impl Into<SharedString>) {
        if self.request_id != request_id {
            return;
        }
        self.status = LinuxRuntimeStatus::Error;
        self.install_task_id = None;
        self.error_message = Some(error.into());
    }
    pub fn dismiss(&mut self) {
        self.visible = false;
        self.dismissed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(ready: bool) -> LinuxRuntimeCheck {
        use crate::core::linux_runtime::{Runner, RunnerKind};
        LinuxRuntimeCheck {
            components: vec![],
            setup: SetupPlan::default(),
            runner: ready.then(|| Runner {
                executable: "/fixture/proton".into(),
                kind: RunnerKind::Proton,
                steam_root: None,
            }),
            missing_reason: (!ready).then(|| Arc::from("fixture missing")),
            distribution_name: Arc::from("Fixture Linux"),
            install_plan: None,
            manual_install_hint: Arc::from(""),
        }
    }
    #[test]
    fn missing_detection_waits_for_tour_but_existing_user_is_prompted_immediately() {
        let mut state = LinuxRuntimeState::default();
        state.hold_for_onboarding(true);
        let id = state.begin_check(false).unwrap();
        state.apply_check(id, fixture(false));
        assert!(!state.visible);
        state.release_onboarding();
        assert!(state.visible);
        state.dismiss();
        state.release_onboarding();
        assert!(!state.visible);
        let mut existing = LinuxRuntimeState::default();
        let id = existing.begin_check(false).unwrap();
        existing.apply_check(id, fixture(false));
        assert!(existing.visible);
    }
    #[test]
    fn completion_order_and_manual_reentry_preserve_intent() {
        let mut state = LinuxRuntimeState::default();
        state.hold_for_onboarding(true);
        let id = state.begin_check(false).unwrap();
        state.release_onboarding();
        state.apply_check(id, fixture(true));
        assert!(!state.visible);
        let id = state.begin_check(true).unwrap();
        state.apply_check(id, fixture(true));
        assert!(state.visible);
        state.dismiss();
        assert!(!state.visible);
    }
    #[test]
    fn approval_is_required_and_background_progress_can_be_reopened() {
        let mut state = LinuxRuntimeState::default();
        let id = state.begin_check(false).unwrap();
        let mut check = fixture(false);
        check.setup.bundle = Some(crate::core::linux_runtime::ProtonGdkSource::RoundMcDev);
        state.apply_check(id, check);
        assert!(state.visible);
        assert_eq!(state.status, LinuxRuntimeStatus::Missing);
        assert!(state.install_task_id.is_none());
        let (install, _) = state.begin_install().expect("explicit user approval");
        assert_eq!(state.steps_total, 2);
        assert!(state.begin_install().is_none());
        state.dismiss();
        assert!(!state.visible);
        assert!(state.begin_check(true).is_none());
        assert!(state.visible);
        state.complete_step(install);
        state.finish(install, fixture(true), None, false);
        assert_eq!(state.status, LinuxRuntimeStatus::Ready);
        assert_eq!(state.steps_done, state.steps_total);
    }
}
