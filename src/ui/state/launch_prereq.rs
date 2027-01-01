use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{Global, SharedString};

use crate::core::minecraft::launcher::preflight::LaunchPrerequisiteCheck;

const MAX_LAUNCH_PREREQ_LOGS: usize = 18;
const BUSY_ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Debug)]
pub struct PendingLaunchVersion {
    pub folder: SharedString,
    pub name: SharedString,
    pub version: SharedString,
    pub kind: SharedString,
    pub path: SharedString,
    pub launch_args: Option<SharedString>,
    pub(crate) world_account: Option<crate::core::bedrock_auth::world_launch::Account>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchPrereqOperation {
    Checking,
    OpeningDeveloperSettings,
    EnablingDeveloperMode,
    InstallingUwpDependencies,
    InstallingGameInput,
    InstallingWindowsAppSdk,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LaunchPrereqMode {
    #[default]
    Launch,
    Onboarding,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OnboardingStep {
    #[default]
    Welcome,
    Environment,
    AcquireGame,
    DataSafety,
}

pub struct LaunchPrereqState {
    pub visible: bool,
    pub mode: LaunchPrereqMode,
    pub request_id: u64,
    pub launch_task: Option<std::sync::Arc<str>>,
    pub version: Option<PendingLaunchVersion>,
    pub check: Option<LaunchPrerequisiteCheck>,
    pub operation: Option<LaunchPrereqOperation>,
    pub progress_percent: Option<u32>,
    pub progress_stage: SharedString,
    pub progress_target: Option<SharedString>,
    pub error_message: Option<SharedString>,
    pub admin_notice: Option<SharedString>,
    pub onboarding_step: OnboardingStep,
    pub onboarding_scanning: bool,
    pub onboarding_environment:
        Option<crate::core::minecraft::uwp_migration::OnboardingEnvironmentSummary>,
    pub onboarding_error: Option<SharedString>,
    logs: VecDeque<SharedString>,
    busy_animation_started_at: Option<Instant>,
}

impl Global for LaunchPrereqState {}

impl Default for LaunchPrereqState {
    fn default() -> Self {
        let onboarding_visible = !crate::config::onboarding::is_complete();
        Self {
            visible: onboarding_visible,
            mode: if onboarding_visible {
                LaunchPrereqMode::Onboarding
            } else {
                LaunchPrereqMode::Launch
            },
            request_id: 0,
            launch_task: None,
            version: None,
            check: None,
            operation: None,
            progress_percent: None,
            progress_stage: SharedString::default(),
            progress_target: None,
            error_message: None,
            admin_notice: None,
            onboarding_step: OnboardingStep::Welcome,
            onboarding_scanning: false,
            onboarding_environment: None,
            onboarding_error: None,
            logs: VecDeque::new(),
            busy_animation_started_at: None,
        }
    }
}

impl LaunchPrereqState {
    pub fn begin(&mut self, version: PendingLaunchVersion) -> u64 {
        let now = Instant::now();
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.visible = true;
        self.mode = LaunchPrereqMode::Launch;
        self.launch_task = None;
        self.version = Some(version);
        self.check = None;
        self.operation = Some(LaunchPrereqOperation::Checking);
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.error_message = None;
        self.admin_notice = None;
        self.logs.clear();
        self.start_busy_animation_at(now);
        self.request_id
    }

    /// A routine check is already represented by the launch task. Only repair or
    /// decision states may claim modal focus, even when the task is backgrounded.
    pub fn needs_attention(&self) -> bool {
        self.has_active_request() && self.operation != Some(LaunchPrereqOperation::Checking)
            && (self.error_message.is_some()
            || self.admin_notice.is_some()
            || self.check.as_ref().is_some_and(LaunchPrerequisiteCheck::has_issues)
            || matches!(self.operation, Some(op) if op != LaunchPrereqOperation::Checking))
    }

    pub fn recheck(&mut self, version: PendingLaunchVersion) -> u64 {
        let task = self.launch_task.take();
        let logs = std::mem::take(&mut self.logs);
        let id = self.begin(version);
        self.launch_task = task;
        self.logs = logs;
        id
    }

    pub fn is_onboarding(&self) -> bool {
        self.visible && self.mode == LaunchPrereqMode::Onboarding
    }

    /// 从设置页重新打开引导，只影响当前运行时状态，不修改已经完成的首次运行标记。
    /// 同时递增 request_id，使之前可能仍在飞行中的启动前置任务结果失效。
    pub fn reopen_onboarding(&mut self) {
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.visible = true;
        self.mode = LaunchPrereqMode::Onboarding;
        if let Some(id) = self.launch_task.take() {
            crate::tasks::task_manager::cancel_task(&id);
        }
        self.version = None;
        self.check = None;
        self.operation = None;
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.error_message = None;
        self.admin_notice = None;
        self.logs.clear();
        self.onboarding_step = OnboardingStep::Welcome;
        self.onboarding_scanning = false;
        self.onboarding_environment = None;
        self.onboarding_error = None;
        self.stop_busy_animation();
    }

    pub fn begin_onboarding_scan(&mut self) {
        self.visible = true;
        self.mode = LaunchPrereqMode::Onboarding;
        self.onboarding_step = OnboardingStep::Environment;
        self.onboarding_scanning = true;
        self.onboarding_error = None;
        self.start_busy_animation();
    }

    pub fn set_onboarding_environment(
        &mut self,
        environment: crate::core::minecraft::uwp_migration::OnboardingEnvironmentSummary,
    ) {
        if !self.is_onboarding() {
            return;
        }
        self.onboarding_environment = Some(environment);
        self.onboarding_scanning = false;
        self.onboarding_error = None;
        self.stop_busy_animation();
    }

    pub fn set_onboarding_error(&mut self, error: impl Into<SharedString>) {
        if !self.is_onboarding() {
            return;
        }
        self.onboarding_scanning = false;
        self.onboarding_error = Some(error.into());
        self.stop_busy_animation();
    }

    pub fn onboarding_next(&mut self) {
        if !self.is_onboarding() {
            return;
        }
        self.onboarding_step = match self.onboarding_step {
            OnboardingStep::Welcome => OnboardingStep::Environment,
            OnboardingStep::Environment => OnboardingStep::AcquireGame,
            OnboardingStep::AcquireGame => OnboardingStep::DataSafety,
            OnboardingStep::DataSafety => OnboardingStep::DataSafety,
        };
    }

    pub fn onboarding_back(&mut self) {
        if !self.is_onboarding() {
            return;
        }
        self.onboarding_step = match self.onboarding_step {
            OnboardingStep::Welcome => OnboardingStep::Welcome,
            OnboardingStep::Environment => OnboardingStep::Welcome,
            OnboardingStep::AcquireGame => OnboardingStep::Environment,
            OnboardingStep::DataSafety => OnboardingStep::AcquireGame,
        };
    }

    pub fn finish_onboarding(&mut self) {
        self.visible = false;
        self.mode = LaunchPrereqMode::Launch;
        self.onboarding_scanning = false;
        self.onboarding_error = None;
        self.stop_busy_animation();
    }

    pub fn request_matches(&self, request_id: u64) -> bool {
        self.visible && self.mode == LaunchPrereqMode::Launch && self.request_id == request_id
    }

    /// Admit only the same, still-running check. A late result after a retry,
    /// a user cancellation (including Tasks), or a previous handoff is ignored.
    pub fn take_ready_task(&mut self, request_id: u64, passed: SharedString) -> Option<std::sync::Arc<str>> {
        if !self.request_matches(request_id) || self.operation != Some(LaunchPrereqOperation::Checking) {
            return None;
        }
        let id = self.launch_task.clone()?;
        let cancelled = !crate::tasks::task_manager::snapshot_arc(&id).is_some_and(|task|
            !task.cancel_requested && matches!(task.status.as_ref(), "running" | "queued"))
            || crate::tasks::task_manager::is_cancelled(&id);
        if !cancelled { self.push_log_if_matches(request_id, passed); }
        self.clear_if_matches(request_id);
        (!cancelled).then_some(id)
    }

    pub fn cancel_active_request(&mut self) -> Option<u64> {
        if !self.visible || self.mode != LaunchPrereqMode::Launch {
            return None;
        }

        let cancelled_request_id = self.request_id;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.dismiss();
        Some(cancelled_request_id)
    }

    pub fn set_check_if_matches(
        &mut self,
        request_id: u64,
        check: LaunchPrerequisiteCheck,
    ) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        self.check = Some(check);
        self.operation = None;
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.error_message = None;
        self.admin_notice = None;
        self.stop_busy_animation();
        true
    }

    pub fn set_operation_if_matches(
        &mut self,
        request_id: u64,
        operation: LaunchPrereqOperation,
    ) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        self.operation = Some(operation);
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.error_message = None;
        self.admin_notice = None;
        self.start_busy_animation();
        true
    }

    pub fn update_progress_if_matches(
        &mut self,
        request_id: u64,
        percent: u32,
        stage: impl Into<SharedString>,
        target: Option<SharedString>,
    ) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        self.progress_percent = Some(percent.min(100));
        self.progress_stage = stage.into();
        self.progress_target = target;
        true
    }

    pub fn push_log_if_matches(&mut self, request_id: u64, line: impl Into<SharedString>) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        if self.logs.len() >= MAX_LAUNCH_PREREQ_LOGS {
            self.logs.pop_front();
        }
        let line = line.into();
        if let Some(id) = &self.launch_task {
            crate::tasks::task_manager::append_task_log(id, line.to_string());
        }
        self.logs.push_back(line);
        true
    }

    pub fn set_error_if_matches(
        &mut self,
        request_id: u64,
        error_message: impl Into<SharedString>,
    ) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        self.error_message = Some(error_message.into());
        self.operation = None;
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.stop_busy_animation();
        true
    }

    pub fn set_admin_notice_if_matches(
        &mut self,
        request_id: u64,
        message: impl Into<SharedString>,
    ) -> bool {
        if !self.request_matches(request_id) {
            return false;
        }

        self.admin_notice = Some(message.into());
        true
    }

    pub fn clear_if_matches(&mut self, request_id: u64) -> bool {
        if self.request_id != request_id || self.mode != LaunchPrereqMode::Launch {
            return false;
        }

        self.dismiss();
        true
    }

    pub fn dismiss(&mut self) {
        self.visible = false;
        self.mode = LaunchPrereqMode::Launch;
        self.launch_task = None;
        self.version = None;
        self.check = None;
        self.operation = None;
        self.progress_percent = None;
        self.progress_stage = SharedString::default();
        self.progress_target = None;
        self.error_message = None;
        self.admin_notice = None;
        self.logs.clear();
        self.stop_busy_animation();
    }

    pub fn log_lines(&self) -> Vec<SharedString> {
        self.logs.iter().cloned().collect()
    }

    pub fn is_busy(&self) -> bool {
        self.operation.is_some() || self.onboarding_scanning
    }

    pub fn has_active_request(&self) -> bool {
        self.visible && self.mode == LaunchPrereqMode::Launch
    }

    fn start_busy_animation(&mut self) {
        self.start_busy_animation_at(Instant::now());
    }

    fn start_busy_animation_at(&mut self, now: Instant) {
        if self.busy_animation_started_at.is_none() {
            self.busy_animation_started_at = Some(now);
        }
    }

    fn stop_busy_animation(&mut self) {
        self.busy_animation_started_at = None;
    }

    pub fn busy_animation_rotation(&self, now: Instant) -> f32 {
        let Some(started_at) = self.busy_animation_started_at else {
            return 0.0;
        };

        let frame = now.saturating_duration_since(started_at).as_millis()
            / BUSY_ANIMATION_FRAME_INTERVAL.as_millis().max(1);
        let cycle_frames = (900 / BUSY_ANIMATION_FRAME_INTERVAL.as_millis().max(1)).max(1);
        ((frame % cycle_frames) as f32 / cycle_frames as f32) * std::f32::consts::TAU
    }

    pub fn next_busy_animation_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.is_busy() {
            return None;
        }

        let started_at = self.busy_animation_started_at?;
        let elapsed = now.saturating_duration_since(started_at);
        let frame_count = elapsed.as_nanos() / BUSY_ANIMATION_FRAME_INTERVAL.as_nanos().max(1);
        Some(started_at + BUSY_ANIMATION_FRAME_INTERVAL * (frame_count as u32 + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::{BUSY_ANIMATION_FRAME_INTERVAL, LaunchPrereqState, PendingLaunchVersion};
    use gpui::SharedString;
    use std::time::Instant;

    fn pending_version() -> PendingLaunchVersion {
        PendingLaunchVersion {
            folder: SharedString::from("folder"),
            name: SharedString::from("Version"),
            version: SharedString::from("1.20.0"),
            kind: SharedString::from("release"),
            path: SharedString::from("C:/Minecraft"),
            launch_args: None,
            world_account: None,
        }
    }

    #[test]
    fn launch_check_preserves_one_task_and_rejects_stale_results() {
        use crate::core::minecraft::launcher::preflight::{LaunchPlatform, LaunchPrerequisiteCheck};
        use crate::tasks::{task_manager as tasks, TaskStage};
        use std::sync::Arc;
        let id: Arc<str> = tasks::create_task(tasks::TaskOptions::new("preflight fixture", TaskStage::VERIFYING)).unwrap().into();
        let mut state = LaunchPrereqState::default();
        let first = state.begin(pending_version());
        state.launch_task = Some(id.clone());
        state.push_log_if_matches(first, "check");
        assert!(!state.needs_attention());
        let issues = LaunchPrerequisiteCheck {
            architecture: Default::default(), platform: LaunchPlatform::Gdk, developer_mode_required: true,
            missing_uwp_dependencies: Vec::new(), game_input_plan: None, windows_app_sdk_plan: None
        };
        assert!(state.set_check_if_matches(first, issues));
        assert!(state.needs_attention());
        assert!(state.take_ready_task(first, "pass".into()).is_none());
        state.push_log_if_matches(first, "missing");
        let second = state.recheck(pending_version());
        assert!(!state.needs_attention());
        assert!(state.take_ready_task(first, "stale".into()).is_none());
        assert_eq!(state.take_ready_task(second, "pass".into()), Some(id.clone()));
        assert!(state.take_ready_task(second, "duplicate".into()).is_none());
        assert_eq!(tasks::task_logs(&id).as_ref(), &[Arc::<str>::from("check"), "missing".into(), "pass".into()]);
        tasks::cancel_task(&id);
        tasks::remove_task(&id);
    }

    #[test]
    fn background_check_cancelled_from_tasks_cannot_handoff() {
        use crate::tasks::{task_manager as tasks, TaskStage};
        let id = tasks::create_task(tasks::TaskOptions::new("cancel fixture", TaskStage::VERIFYING)).unwrap();
        let mut state = LaunchPrereqState::default();
        let generation = state.begin(pending_version());
        state.launch_task = Some(id.as_str().into());
        tasks::cancel_task(&id);
        assert!(state.take_ready_task(generation, "pass".into()).is_none());
        assert!(!state.has_active_request());
        assert!(tasks::task_logs(&id).is_empty());
        tasks::remove_task(&id);
    }

    #[test]
    fn busy_animation_deadline_advances_by_low_fps_interval() {
        let mut state = LaunchPrereqState::default();
        state.finish_onboarding();
        let now = Instant::now();

        state.begin(pending_version());
        let started_at = state
            .busy_animation_started_at
            .expect("busy animation should start");
        let first = state.next_busy_animation_deadline(now);
        let second = state.next_busy_animation_deadline(first.expect("first deadline"));

        assert_eq!(first, Some(started_at + BUSY_ANIMATION_FRAME_INTERVAL));
        assert_eq!(second, Some(started_at + BUSY_ANIMATION_FRAME_INTERVAL * 2));
    }

    #[test]
    fn busy_animation_stops_when_operation_finishes() {
        let mut state = LaunchPrereqState::default();
        state.finish_onboarding();
        let now = Instant::now();

        let request_id = state.begin(pending_version());
        assert!(state.next_busy_animation_deadline(now).is_some());

        let check = crate::core::minecraft::launcher::preflight::LaunchPrerequisiteCheck {
            architecture: Default::default(), platform: crate::core::minecraft::launcher::preflight::LaunchPlatform::Uwp,
            developer_mode_required: false,
            missing_uwp_dependencies: Vec::new(),
            game_input_plan: None,
            windows_app_sdk_plan: None,
        };
        state.set_check_if_matches(request_id, check);

        assert!(state.next_busy_animation_deadline(now).is_none());
    }

    #[test]
    fn active_request_remains_active_after_issues_are_shown() {
        let mut state = LaunchPrereqState::default();
        state.finish_onboarding();
        let request_id = state.begin(pending_version());
        let check = crate::core::minecraft::launcher::preflight::LaunchPrerequisiteCheck {
            architecture: Default::default(), platform: crate::core::minecraft::launcher::preflight::LaunchPlatform::Uwp,
            developer_mode_required: false,
            missing_uwp_dependencies: Vec::new(),
            game_input_plan: None,
            windows_app_sdk_plan: None,
        };

        state.set_check_if_matches(request_id, check);

        assert!(state.has_active_request());
        assert!(!state.is_busy());
    }
}
