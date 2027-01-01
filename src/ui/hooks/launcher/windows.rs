use std::sync::Arc;
use std::time::Duration;

use anyhow::Error;
use gpui::{
    App, AppContext, AsyncApp, BorrowAppContext, ClipboardItem, Context, SharedString, Subscription,
};
use gpui_hooks::hooks::{UseRefHook, UseStateHook};
use tracing::{debug, info, warn};

#[cfg(target_os = "windows")]
use crate::core::minecraft::launcher::preflight::{LaunchPlatform, detect_platform};
use crate::core::minecraft::launcher::preflight::{
    LaunchPrerequisiteCheck, check_prerequisites,
};
use crate::core::minecraft::launcher::LaunchRequest;
use crate::core::minecraft::launcher::task::{reserve_launch_task, run_reserved_launch};
use crate::tasks::task_manager::{self, TaskSnapshot};
use crate::ui::components::toast;
use crate::ui::state::i18n::I18n;
use crate::ui::state::launch_prereq::{
    LaunchPrereqOperation, LaunchPrereqState, PendingLaunchVersion,
};
use crate::ui::state::launcher::LauncherState;
use crate::utils::developer_mode::{self, DeveloperModeError};
use crate::utils::mc_dependency;

#[derive(Clone, Debug, Default)]
pub struct LauncherSnapshot {
    pub show_modal: bool,
    pub modal_visible: bool,
    pub task_id: Option<Arc<str>>,
    pub version_folder: SharedString,
    pub version_name: SharedString,
    pub version: SharedString,
    pub kind: SharedString,
    pub package_path: SharedString,
    pub loader_version: SharedString,
    pub last_snapshot: Option<Arc<TaskSnapshot>>,
    pub logs: Arc<[Arc<str>]>,
    pub log_version: u64,
}

#[derive(Clone, Debug)]
pub struct LaunchVersionDescriptor {
    pub folder: SharedString,
    pub name: SharedString,
    pub version: SharedString,
    pub kind: SharedString,
    pub path: SharedString,
    pub launch_args: Option<SharedString>,
}

#[derive(Clone)]
struct ActiveLaunchPrereq {
    request_id: u64,
    version: PendingLaunchVersion,
    check: Option<LaunchPrerequisiteCheck>,
    busy: bool,
}

pub fn snapshot(cx: &App) -> LauncherSnapshot {
    cx.read_global(|state: &LauncherState, _cx| {
        let logs = state.task_logs.clone();
        let log_version = state.task_log_version;
        LauncherSnapshot {
            show_modal: state.show_modal,
            modal_visible: state.modal_visible,
            task_id: state.task_id.clone(),
            version_folder: state.version_folder.clone(),
            version_name: state.version_name.clone(),
            version: state.version.clone(),
            kind: state.kind.clone(),
            package_path: state.package_path.clone(),
            loader_version: state.loader_version.clone(),
            last_snapshot: state.last_snapshot.clone(),
            logs,
            log_version,
        }
    })
}

pub fn use_snapshot<Hooks, View>(hooks: &Hooks, cx: &mut Context<View>) -> LauncherSnapshot
where
    Hooks: UseStateHook + UseRefHook,
    View: 'static,
{
    let snapshot_state = hooks.use_state(|| snapshot(cx));
    let subscription = hooks.use_ref(|| None::<Subscription>);

    if subscription.borrow().is_none() {
        let snapshot_state = snapshot_state.clone();
        let observer = cx.observe_global::<LauncherState>(move |_, cx| {
            let current = snapshot(cx);
            if snapshot_state.with(|value| snapshot_changed(value, &current)) {
                snapshot_state.set(current);
                cx.notify();
            }
        });
        *subscription.borrow_mut() = Some(observer);
    }

    snapshot_state.with(Clone::clone)
}

pub fn start(version: LaunchVersionDescriptor, cx: &mut App) -> Option<Arc<str>> {
    start_with_account(version, None, cx)
}

pub(crate) fn start_with_account(
    version: LaunchVersionDescriptor,
    account: Option<crate::core::bedrock_auth::world_launch::Account>,
    cx: &mut App,
) -> Option<Arc<str>> {
    if version.path.is_empty() {
        warn!(
            version_name = %version.name,
            version = %version.version,
            kind = %version.kind,
            "启动请求缺少包路径，已忽略"
        );
        return None;
    }

    if launch_flow_is_busy(cx) {
        debug!(
            version_name = %version.name,
            version = %version.version,
            kind = %version.kind,
            package_path = %version.path,
            "启动请求已忽略：当前已有启动流程正在执行"
        );
        return None;
    }

    let mut pending_version = pending_launch_version(&version);
    pending_version.world_account = account;
    #[cfg(target_os = "windows")]
    if detect_platform(version.kind.as_ref()) == LaunchPlatform::Uwp {
        let request_id = crate::ui::onboarding::uwp_safety::request_launch(pending_version, cx);
        info!(
            request_id,
            version_name = %version.name,
            version = %version.version,
            kind = %version.kind,
            package_path = %version.path,
            "收到 UWP 启动请求，先检查当前 Store 注册和数据导出提示"
        );
        return Some(Arc::from(format!("uwp-safety-{request_id}")));
    }

    Some(begin_prerequisite_check(pending_version, cx))
}

#[cfg(target_os = "windows")]
pub(crate) fn resume_after_uwp_check(version: PendingLaunchVersion, cx: &mut App) {
    if launch_flow_is_busy(cx) {
        warn!(
            version_name = %version.name,
            version = %version.version,
            "UWP 数据提示结束后无法继续：已有其他启动流程"
        );
        return;
    }
    let _ = begin_prerequisite_check(version, cx);
}

fn begin_prerequisite_check(pending_version: PendingLaunchVersion, cx: &mut App) -> Arc<str> {
    #[cfg(target_arch = "aarch64")]
    crate::ui::views::tools::emulation::close(crate::ui::views::tools::emulation::LAUNCH_SCOPE, cx);
    let version = launch_version_from_pending(&pending_version);
    let task_id: Arc<str> = reserve_launch_task(&launch_request(&version), crate::tasks::TaskStage::VERIFYING).into();
    let checking = t!("LaunchPrereq.operation.checking");
    let request_id = cx.update_global(|state: &mut LaunchPrereqState, _| {
        let id = state.begin(pending_version.clone());
        state.launch_task = Some(task_id.clone());
        state.push_log_if_matches(id, checking);
        id
    });
    cx.update_global(|state: &mut LauncherState, _| {
        state.begin(
            task_id.clone(), version.folder, version.name, version.version, version.kind,
            version.path, version.launch_args,
            SharedString::default(),
            std::time::Instant::now(),
        );
        state.world_account = pending_version.world_account;
    });
    spawn_launcher_snapshot_pump(task_id.clone(), cx);
    info!(
        request_id,
        version_name = %pending_version.name,
        version = %pending_version.version,
        kind = %pending_version.kind,
        package_path = %pending_version.path,
        "收到启动请求，开始执行启动前检查"
    );
    spawn_prereq_check(pending_version, request_id, cx);
    task_id
}

fn launch_flow_is_busy(cx: &App) -> bool {
    let prereq_busy = cx.read_global(|state: &LaunchPrereqState, _cx| state.has_active_request());
    let launcher_busy = cx.read_global(|state: &LauncherState, _cx| state.launch_in_progress());
    #[cfg(target_os = "windows")]
    let uwp_safety_busy = cx
        .try_global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>()
        .is_some_and(|state| state.has_pending_launch());
    #[cfg(not(target_os = "windows"))]
    let uwp_safety_busy = false;
    prereq_busy || launcher_busy || uwp_safety_busy
}

pub fn close(cx: &mut App) {
    let now = std::time::Instant::now();
    cx.update_global(|state: &mut LauncherState, _cx| {
        state.request_close(now);
    });
}

pub fn minimize(cx: &mut App) {
    cx.update_global(|state: &mut LauncherState, _cx| {
        state.dismiss_modal();
    });
}

pub fn cancel(cx: &mut App) {
    let task_id = cx
        .global::<LauncherState>()
        .task_id
        .as_ref()
        .map(|task_id| task_id.to_string());
    if cx.global::<LaunchPrereqState>().has_active_request() {
        cancel_prerequisites(cx);
        return;
    }
    if let Some(task_id) = task_id {
        info!(task_id, "用户请求取消启动任务");
        task_manager::cancel_task(&task_id);
        let now = std::time::Instant::now();
        cx.update_global(|state: &mut LauncherState, _cx| {
            if state.task_id.as_deref() == Some(task_id.as_str()) {
                state.request_close(now);
            }
        });
    }
}

pub fn retry(cx: &mut App) -> Option<Arc<str>> {
    let descriptor = cx.read_global(|state: &LauncherState, _cx| {
        let is_error = state
            .last_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.status.as_ref() == "error");
        if !is_error || state.package_path.is_empty() {
            return None;
        }

        Some((LaunchVersionDescriptor {
            folder: state.version_folder.clone(),
            name: state.version_name.clone(),
            version: state.version.clone(),
            kind: state.kind.clone(),
            path: state.package_path.clone(),
            launch_args: (!state.launch_args.is_empty()).then(|| state.launch_args.clone()),
        }, state.world_account))
    });

    descriptor.and_then(|(version, account)| start_with_account(version, account, cx))
}

pub fn copy_error(cx: &mut App) -> bool {
    let copy_text = cx.read_global(|state: &LauncherState, _cx| {
        let logs = state
            .task_id
            .as_ref()
            .map(|task_id| task_manager::task_logs(task_id.as_ref()))
            .unwrap_or_else(|| Arc::<[Arc<str>]>::from([]));
        let message = state
            .last_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.message.as_ref())
            .map(ToString::to_string);

        match (message, logs.is_empty()) {
            (Some(message), false) => {
                let joined = logs
                    .iter()
                    .map(|line| line.as_ref().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(format!("{message}\n\n—— 启动日志 ——\n{joined}"))
            }
            (Some(message), true) => Some(message),
            (None, false) => Some(
                logs.iter()
                    .map(|line| line.as_ref().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            (None, true) => None,
        }
    });

    if let Some(text) = copy_text.filter(|text| !text.is_empty()) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        return true;
    }

    false
}

pub fn sync_state(now: std::time::Instant, cx: &mut App) {
    let should_finish_close = {
        let state = cx.global::<LauncherState>();
        state.show_modal && !state.modal_visible && !state.is_modal_animating(now)
    };
    if should_finish_close {
        cx.update_global(|state: &mut LauncherState, _cx| {
            state.finish_close_if_elapsed(now);
        });
    }
}

pub fn dismiss_prerequisites(cx: &mut App) {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::ui::views::tools::emulation;
        if emulation::is_open(emulation::LAUNCH_SCOPE, cx) {
            emulation::back(emulation::LAUNCH_SCOPE, cx);
            return;
        }
    }
    if !cx.global::<LaunchPrereqState>().is_busy() {
        cancel_prerequisites(cx);
    }
}

pub fn cancel_prerequisites(cx: &mut App) {
    #[cfg(target_arch = "aarch64")]
    crate::ui::views::tools::emulation::close(crate::ui::views::tools::emulation::LAUNCH_SCOPE, cx);
    let task = cx.global::<LaunchPrereqState>().launch_task.clone();
    let cancelled = cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        let version = state.version.as_ref().map(|version| version.name.clone());
        (state.cancel_active_request(), version)
    });
    if let Some(id) = task {
        task_manager::cancel_task(&id);
        cx.update_global(|state: &mut LauncherState, _| {
            if state.task_id.as_ref() == Some(&id) { state.finish_close(); }
        });
    }

    if let (Some(request_id), Some(version_name)) = cancelled {
        info!(
            request_id,
            version_name = %version_name,
            "用户取消了启动前检查或依赖安装流程"
        );
    }
}

pub fn recheck_prerequisites(cx: &mut App) {
    #[cfg(target_arch = "aarch64")]
    crate::ui::views::tools::emulation::close(crate::ui::views::tools::emulation::LAUNCH_SCOPE, cx);
    let version = cx.read_global(|state: &LaunchPrereqState, _cx| {
        if state.is_busy() {
            return None;
        }
        state.version.clone()
    });
    let Some(version) = version else {
        return;
    };

    let checking = t!("LaunchPrereq.operation.checking");
    let request_id = cx.update_global(|state: &mut LaunchPrereqState, _| {
        let id = state.recheck(version.clone());
        state.push_log_if_matches(id, checking);
        id
    });
    info!(
        request_id,
        version_name = %version.name,
        version = %version.version,
        kind = %version.kind,
        "用户请求重新执行启动前检查"
    );
    spawn_prereq_check(version, request_id, cx);
}

pub fn open_developer_mode_settings(cx: &mut App) {
    let context = active_prerequisite(cx);
    let Some(context) = context else {
        return;
    };
    if context.busy {
        return;
    }

    info!(
        request_id = context.request_id,
        version_name = %context.version.name,
        "打开开发者模式设置页"
    );
    let start_log = t!("LaunchPrereq.logs.openDeveloperSettings");
    cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if state.set_operation_if_matches(
            context.request_id,
            LaunchPrereqOperation::OpeningDeveloperSettings,
        ) {
            let _ = state.push_log_if_matches(context.request_id, start_log);
        }
    });

    cx.spawn(async move |cx| {
        let result =
            crate::tasks::runtime::blocking::run_io(developer_mode::open_settings).await;
        match result {
            Ok(Ok(())) => {
                info!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    "开发者模式设置页已打开"
                );
                let opened_log = async_i18n_text(cx, "LaunchPrereq.logs.openedDeveloperSettings");
                let waiting_log = async_i18n_text(cx, "LaunchPrereq.logs.waitingUserAction");
                let _ = cx.update_global(|state: &mut LaunchPrereqState, _cx| {
                    if !state.request_matches(context.request_id) {
                        return;
                    }
                    state.operation = None;
                    state.progress_percent = None;
                    state.progress_stage = SharedString::default();
                    state.progress_target = None;
                    state.error_message = None;
                    let _ = state.push_log_if_matches(context.request_id, opened_log);
                    let _ = state.push_log_if_matches(context.request_id, waiting_log);
                });
            }
            Ok(Err(error)) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    error = %error,
                    "打开开发者模式设置页失败"
                );
                apply_prerequisite_failure(
                    context.request_id,
                    "LaunchPrereq.errors.openSettingsFailed",
                    &error.to_string(),
                    cx,
                );
            }
            Err(error) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    error = %error,
                    "开发者模式设置页任务执行失败"
                );
                apply_prerequisite_failure(
                    context.request_id,
                    "LaunchPrereq.errors.openSettingsFailed",
                    &error.to_string(),
                    cx,
                );
            }
        }

        Ok::<(), Error>(())
    })
    .detach();
}

pub fn enable_developer_mode(cx: &mut App) {
    let context = active_prerequisite(cx);
    let Some(context) = context else {
        return;
    };
    if context.busy {
        return;
    }

    let start_log = t!("LaunchPrereq.logs.enableDeveloperMode");
    cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if state.set_operation_if_matches(
            context.request_id,
            LaunchPrereqOperation::EnablingDeveloperMode,
        ) {
            let _ = state.push_log_if_matches(context.request_id, start_log);
        }
    });
    info!(
        request_id = context.request_id,
        version_name = %context.version.name,
        "开始尝试启用开发者模式"
    );

    cx.spawn(async move |cx| {
        let result =
            crate::tasks::runtime::blocking::run_io(developer_mode::try_enable).await;
        match result {
            Ok(Ok(())) => {
                info!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    "开发者模式启用成功，准备重新检查依赖"
                );
                if let Err(error) =
                    schedule_prerequisite_check(context.version, context.request_id, cx)
                {
                    warn!("schedule developer mode recheck failed: {error:?}");
                }
            }
            Ok(Err(DeveloperModeError::AccessDenied)) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    "启用开发者模式需要管理员权限，改为引导用户手动开启"
                );
                let admin_notice = async_i18n_text(cx, "LaunchPrereq.adminRunRequired");
                let manual_toast =
                    async_i18n_text(cx, "LaunchPrereq.issueDeveloperMode.manualToast");
                let _ = cx.update_global(|state: &mut LaunchPrereqState, _cx| {
                    if !state.request_matches(context.request_id) {
                        return;
                    }
                    state.operation = None;
                    state.progress_percent = None;
                    state.progress_stage = SharedString::default();
                    state.progress_target = None;
                    state.error_message = None;
                    state.admin_notice = Some(admin_notice);
                });

                match crate::tasks::runtime::blocking::run_io(
                    developer_mode::open_settings,
                )
                .await
                {
                    Ok(Ok(())) => {
                        info!(
                            request_id = context.request_id,
                            version_name = %context.version.name,
                            "已打开开发者模式设置页"
                        );
                        toast::async_app::push(cx, toast::ToastKind::Info, manual_toast);
                    }
                    Ok(Err(error)) => {
                        apply_prerequisite_failure(
                            context.request_id,
                            "LaunchPrereq.errors.openSettingsFailed",
                            &error.to_string(),
                            cx,
                        );
                    }
                    Err(error) => {
                        apply_prerequisite_failure(
                            context.request_id,
                            "LaunchPrereq.errors.openSettingsFailed",
                            &error.to_string(),
                            cx,
                        );
                    }
                }
            }
            Ok(Err(error)) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    error = %error,
                    "启用开发者模式失败"
                );
                apply_prerequisite_failure(
                    context.request_id,
                    "LaunchPrereq.errors.enableDeveloperModeFailed",
                    &error.to_string(),
                    cx,
                );
            }
            Err(error) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    error = %error,
                    "启用开发者模式任务执行失败"
                );
                apply_prerequisite_failure(
                    context.request_id,
                    "LaunchPrereq.errors.enableDeveloperModeFailed",
                    &error.to_string(),
                    cx,
                );
            }
        }

        Ok::<(), Error>(())
    })
    .detach();
}

pub fn install_uwp_dependencies(cx: &mut App) {
    let Some(context) = active_prerequisite(cx) else {
        return;
    };
    if context.busy {
        return;
    }

    let Some(check) = context.check.clone() else {
        return;
    };
    if check.missing_uwp_dependencies.is_empty() {
        return;
    }

    let start_log = t!("LaunchPrereq.logs.installUwpDependencies");
    cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if state.set_operation_if_matches(
            context.request_id,
            LaunchPrereqOperation::InstallingUwpDependencies,
        ) {
            let _ = state.push_log_if_matches(context.request_id, start_log);
        }
    });

    match mc_dependency::start_missing_uwp_dependencies(check.missing_uwp_dependencies) {
        Ok(task_id) => {
            info!(
                request_id = context.request_id,
                version_name = %context.version.name,
                task_id = %task_id,
                "UWP 依赖安装已注册为 BMCBL 任务"
            );
            watch_prerequisite_task(
                context,
                task_id,
                "LaunchPrereq.errors.installUwpFailed",
                "UWP 依赖",
                cx,
            );
        }
        Err(error) => {
            let request_id = context.request_id;
            cx.spawn(async move |cx| {
                apply_prerequisite_failure(
                    request_id,
                    "LaunchPrereq.errors.installUwpFailed",
                    &error,
                    cx,
                );
            })
            .detach();
        }
    }
}

pub fn install_game_input(cx: &mut App) {
    let Some(context) = active_prerequisite(cx) else {
        return;
    };
    if context.busy {
        return;
    }

    let Some(plan) = context
        .check
        .as_ref()
        .and_then(|check| check.game_input_plan.clone())
    else {
        return;
    };

    let start_log = t!("LaunchPrereq.logs.installGameInput");
    cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if state.set_operation_if_matches(
            context.request_id,
            LaunchPrereqOperation::InstallingGameInput,
        ) {
            let _ = state.push_log_if_matches(context.request_id, start_log);
        }
    });

    match mc_dependency::start_game_input_runtime(plan) {
        Ok(task_id) => {
            info!(
                request_id = context.request_id,
                version_name = %context.version.name,
                task_id = %task_id,
                "GameInput Runtime 安装已注册为 BMCBL 任务"
            );
            watch_prerequisite_task(
                context,
                task_id,
                "LaunchPrereq.errors.installGameInputFailed",
                "GameInput Runtime",
                cx,
            );
        }
        Err(error) => {
            let request_id = context.request_id;
            cx.spawn(async move |cx| {
                apply_prerequisite_failure(
                    request_id,
                    "LaunchPrereq.errors.installGameInputFailed",
                    &error,
                    cx,
                );
            })
            .detach();
        }
    }
}

pub fn install_windows_app_sdk(cx: &mut App) {
    let Some(context) = active_prerequisite(cx) else {
        return;
    };
    if context.busy {
        return;
    }

    let Some(plan) = context
        .check
        .as_ref()
        .and_then(|check| check.windows_app_sdk_plan.clone())
    else {
        return;
    };

    let start_log = t!("LaunchPrereq.logs.installWindowsAppSdk");
    cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if state.set_operation_if_matches(
            context.request_id,
            LaunchPrereqOperation::InstallingWindowsAppSdk,
        ) {
            let _ = state.push_log_if_matches(context.request_id, start_log);
        }
    });

    match mc_dependency::windows_app_sdk::start(plan) {
        Ok(task_id) => {
            info!(
                request_id = context.request_id,
                version_name = %context.version.name,
                task_id = %task_id,
                "Windows App SDK Runtime 安装已注册为 BMCBL 任务"
            );
            watch_prerequisite_task(
                context,
                task_id,
                "LaunchPrereq.errors.installWindowsAppSdkFailed",
                "Windows App SDK Runtime",
                cx,
            );
        }
        Err(error) => {
            let request_id = context.request_id;
            cx.spawn(async move |cx| {
                apply_prerequisite_failure(
                    request_id,
                    "LaunchPrereq.errors.installWindowsAppSdkFailed",
                    &error,
                    cx,
                );
            })
            .detach();
        }
    }
}
fn launch_request(version: &LaunchVersionDescriptor) -> LaunchRequest {
    let request = LaunchRequest::new(
        version.folder.to_string(),
        version.name.to_string(),
        version.version.to_string(),
        version.path.to_string(),
    );
    LaunchRequest {
        launch_args: version
            .launch_args
            .as_ref()
            .map(|value| Arc::from(value.as_ref())),
        ..request
    }
}

fn pending_launch_version(version: &LaunchVersionDescriptor) -> PendingLaunchVersion {
    PendingLaunchVersion {
        folder: version.folder.clone(),
        name: version.name.clone(),
        version: version.version.clone(),
        kind: version.kind.clone(),
        path: version.path.clone(),
        launch_args: version.launch_args.clone(),
        world_account: None,
    }
}

fn launch_version_from_pending(version: &PendingLaunchVersion) -> LaunchVersionDescriptor {
    LaunchVersionDescriptor {
        folder: version.folder.clone(),
        name: version.name.clone(),
        version: version.version.clone(),
        kind: version.kind.clone(),
        path: version.path.clone(),
        launch_args: version.launch_args.clone(),
    }
}

fn active_prerequisite(cx: &App) -> Option<ActiveLaunchPrereq> {
    cx.read_global(|state: &LaunchPrereqState, _cx| {
        Some(ActiveLaunchPrereq {
            request_id: state.request_id,
            version: state.version.clone()?,
            check: state.check.clone(),
            busy: state.is_busy(),
        })
    })
}

fn spawn_prereq_check(
    version: PendingLaunchVersion,
    request_id: u64,
    cx: &mut App,
) {
    let kind = version.kind.to_string();
    let package_path = version.path.to_string();
    debug!(
        request_id,
        version_name = %version.name,
        version = %version.version,
        kind = %version.kind,
        package_path = %version.path,
        "启动前检查任务已提交"
    );

    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            check_prerequisites(&kind, &package_path)
        })
        .await;

        match result {
            Ok(check) if check.has_issues() => {
                info!(
                    request_id,
                    version_name = %version.name,
                    version = %version.version,
                    platform = ?check.platform,
                    developer_mode_required = check.developer_mode_required,
                    missing_uwp_dependencies = check.missing_uwp_dependencies.len(),
                    game_input_required = check.game_input_plan.is_some(),
                    windows_app_sdk_required = check.windows_app_sdk_plan.is_some(),
                    "启动前检查发现缺失依赖或环境项"
                );
                let issue_logs = build_issue_logs(&check, cx);
                let _ = cx.update_global(|state: &mut LaunchPrereqState, _cx| {
                    if state.set_check_if_matches(request_id, check) {
                        for line in issue_logs {
                            let _ = state.push_log_if_matches(request_id, line);
                        }
                    }
                });
            }
            Ok(check) => {
                info!(
                    request_id,
                    version_name = %version.name,
                    version = %version.version,
                    platform = ?check.platform,
                    "启动前检查通过，进入正式启动"
                );
                if let Err(error) = start_launch_after_prerequisites(version, request_id, cx) {
                    warn!("finish launch prereq failed: {error:?}");
                }
            }
            Err(error) => {
                warn!(
                    request_id,
                    version_name = %version.name,
                    version = %version.version,
                    error = %error,
                    "启动前检查任务执行失败"
                );
                apply_prerequisite_failure(
                    request_id,
                    "LaunchPrereq.errors.checkFailed",
                    &error.to_string(),
                    cx,
                );
            }
        }

        Ok::<(), Error>(())
    })
    .detach();
}

fn start_launch_after_prerequisites(
    version: PendingLaunchVersion,
    request_id: u64,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    cx.update(|cx| {
        let should_start =
            cx.read_global(|state: &LaunchPrereqState, _cx| state.request_matches(request_id));
        if !should_start {
            debug!(
                request_id,
                version_name = %version.name,
                "启动前检查结果已过期，本次不会继续启动"
            );
            return;
        }

        info!(
            request_id,
            version_name = %version.name,
            version = %version.version,
            kind = %version.kind,
            "清理启动前检查覆盖层并进入正式启动任务"
        );
        let passed = t!("LaunchPrereq.logs.passed");
        let task_id = cx.update_global(|state: &mut LaunchPrereqState, _| {
            state.take_ready_task(request_id, passed)
        });
        if let Some(id) = task_id {
            let mut request = launch_request(&launch_version_from_pending(&version));
            request.world_account = version.world_account;
            run_reserved_launch(request, id.to_string());
        }
    })?;
    Ok(())
}

fn schedule_prerequisite_check(
    version: PendingLaunchVersion,
    request_id: u64,
    cx: &mut AsyncApp,
) -> anyhow::Result<()> {
    cx.update(|cx| {
        debug!(
            request_id,
            version_name = %version.name,
            version = %version.version,
            "准备重新执行启动前检查"
        );
        cx.update_global(|state: &mut LaunchPrereqState, _cx| {
            let _ = state.set_operation_if_matches(request_id, LaunchPrereqOperation::Checking);
        });
        spawn_prereq_check(version, request_id, cx);
    })?;
    Ok(())
}

fn watch_prerequisite_task(
    context: ActiveLaunchPrereq,
    task_id: String,
    error_key: &'static str,
    label: &'static str,
    cx: &mut App,
) {
    let wait_task_id = task_id.clone();
    let terminal = gpui_tokio::Tokio::spawn_result(cx, async move {
        task_manager::wait_for_task(&wait_task_id)
            .await
            .map_err(anyhow::Error::msg)
    });

    cx.spawn(async move |cx| {
        match terminal.await {
            Ok(snapshot) if snapshot.status.as_ref() == "completed" => {
                info!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    task_id = %task_id,
                    dependency = label,
                    "启动依赖安装完成，准备重新检查"
                );
                if let Err(error) =
                    schedule_prerequisite_check(context.version, context.request_id, cx)
                {
                    warn!("schedule dependency recheck failed: {error:?}");
                }
            }
            Ok(snapshot) => {
                let message = snapshot
                    .message
                    .as_deref()
                    .unwrap_or(snapshot.status.as_ref())
                    .to_string();
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    task_id = %task_id,
                    dependency = label,
                    error = %message,
                    "启动依赖 BMCBL 任务未成功完成"
                );
                apply_prerequisite_failure(context.request_id, error_key, &message, cx);
            }
            Err(error) => {
                warn!(
                    request_id = context.request_id,
                    version_name = %context.version.name,
                    task_id = %task_id,
                    dependency = label,
                    error = %error,
                    "等待启动依赖 BMCBL 任务终态失败"
                );
                apply_prerequisite_failure(context.request_id, error_key, &error.to_string(), cx);
            }
        }
        Ok::<(), Error>(())
    })
    .detach();
}

fn apply_prerequisite_failure(request_id: u64, key: &str, message: &str, cx: &mut AsyncApp) {
    warn!(
        request_id,
        error_key = key,
        error_message = message,
        "启动前检查流程失败"
    );
    let localized_message = async_i18n_text_args(cx, key, message);
    let admin_notice = async_i18n_text(cx, "LaunchPrereq.adminRunRequired");
    let requires_admin = requires_admin_notice(message);

    if let Err(error) = cx.update_global(|state: &mut LaunchPrereqState, _cx| {
        if requires_admin {
            let _ = state.set_admin_notice_if_matches(request_id, admin_notice);
        }
        state.push_log_if_matches(request_id, localized_message.clone());
        let _ = state.set_error_if_matches(request_id, localized_message);
    }) {
        warn!("launch prereq failure update failed: {error:?}");
    }
}

fn async_i18n_text(cx: &mut AsyncApp, key: &str) -> SharedString {
    let key_string = key.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        move |i18n: &I18n, _cx| i18n.lookup(&key_string)
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(key_string))
}

fn async_i18n_text_items(cx: &mut AsyncApp, key: &str, items: &str) -> SharedString {
    let key_string = key.to_string();
    let items_string = items.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let items_string = items_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(&key_string, crate::i18n_args![("items", &items_string)])
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(format!("{key_string}: {items_string}")))
}

fn async_i18n_text_required(cx: &mut AsyncApp, key: &str, required: &str) -> SharedString {
    let key_string = key.to_string();
    let required_string = required.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let required_string = required_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(
                &key_string,
                crate::i18n_args![("required", &required_string)],
            )
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(format!("{key_string}: {required_string}")))
}

fn async_i18n_text_current_required(
    cx: &mut AsyncApp,
    key: &str,
    current: &str,
    required: &str,
) -> SharedString {
    let key_string = key.to_string();
    let current_string = current.to_string();
    let required_string = required.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let current_string = current_string.clone();
        let required_string = required_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(
                &key_string,
                crate::i18n_args![("current", &current_string), ("required", &required_string)],
            )
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| {
        SharedString::from(format!(
            "{key_string}: current={current_string}, required={required_string}"
        ))
    })
}

fn async_i18n_text_path(cx: &mut AsyncApp, key: &str, path: &str) -> SharedString {
    let key_string = key.to_string();
    let path_string = path.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let path_string = path_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(&key_string, crate::i18n_args![("path", &path_string)])
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(format!("{key_string}: {path_string}")))
}

fn async_i18n_text_url(cx: &mut AsyncApp, key: &str, url: &str) -> SharedString {
    let key_string = key.to_string();
    let url_string = url.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let url_string = url_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(&key_string, crate::i18n_args![("url", &url_string)])
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(format!("{key_string}: {url_string}")))
}

fn async_i18n_text_args(cx: &mut AsyncApp, key: &str, message: &str) -> SharedString {
    let key_string = key.to_string();
    let message_string = message.to_string();
    cx.read_global({
        let key_string = key_string.clone();
        let message_string = message_string.clone();
        move |i18n: &I18n, _cx| {
            i18n.lookup_args(&key_string, crate::i18n_args![("message", &message_string)])
        }
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| SharedString::from(format!("{key_string}: {message_string}")))
}

fn build_issue_logs(check: &LaunchPrerequisiteCheck, cx: &mut AsyncApp) -> Vec<SharedString> {
    let mut logs = Vec::new();

    if check.developer_mode_required {
        logs.push(async_i18n_text(
            cx,
            "LaunchPrereq.logs.developerModeRequired",
        ));
    }

    if !check.missing_uwp_dependencies.is_empty() {
        let issue_items = format_uwp_dependency_issue_list(check, cx);
        logs.push(async_i18n_text_items(
            cx,
            "LaunchPrereq.logs.missingUwpDependencies",
            &issue_items,
        ));
    }

    if let Some(plan) = check.game_input_plan.as_ref() {
        match plan.source {
            mc_dependency::GameInputInstallerSource::Local => {
                logs.push(async_i18n_text_path(
                    cx,
                    "LaunchPrereq.logs.missingGameInputLocal",
                    &plan.installer_path.display().to_string(),
                ));
            }
            mc_dependency::GameInputInstallerSource::Download => {
                logs.push(async_i18n_text_url(
                    cx,
                    "LaunchPrereq.logs.missingGameInputDownload",
                    mc_dependency::GAMEINPUT_RELEASES_URL,
                ));
            }
        }
    }

    if let Some(plan) = check.windows_app_sdk_plan.as_ref() {
        match plan.source {
            mc_dependency::windows_app_sdk::InstallerSource::Local => {
                logs.push(async_i18n_text_path(
                    cx,
                    "LaunchPrereq.logs.missingWindowsAppSdkLocal",
                    &plan.installer_path.display().to_string(),
                ));
            }
            mc_dependency::windows_app_sdk::InstallerSource::Download => {
                logs.push(async_i18n_text_url(
                    cx,
                    "LaunchPrereq.logs.missingWindowsAppSdkDownload",
                    mc_dependency::windows_app_sdk::RELEASES_URL,
                ));
            }
        }
    }

    logs.push(async_i18n_text(cx, "LaunchPrereq.logs.waitingUserAction"));
    logs
}

fn format_uwp_dependency_issue_list(check: &LaunchPrerequisiteCheck, cx: &mut AsyncApp) -> String {
    check
        .missing_uwp_dependencies
        .iter()
        .map(|dependency| format_uwp_dependency_issue_label(dependency, cx))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_uwp_dependency_issue_label(
    dependency: &mc_dependency::MissingUwpDependency,
    cx: &mut AsyncApp,
) -> String {
    let reason = match &dependency.issue_kind {
        mc_dependency::UwpDependencyIssueKind::Missing => {
            async_i18n_text(cx, "LaunchPrereq.issueUwpDependencies.reasonMissing")
        }
        mc_dependency::UwpDependencyIssueKind::VersionMismatch {
            installed_version: Some(installed_version),
            required_version,
        } => async_i18n_text_current_required(
            cx,
            "LaunchPrereq.issueUwpDependencies.reasonVersionMismatch",
            installed_version,
            required_version,
        ),
        mc_dependency::UwpDependencyIssueKind::VersionMismatch {
            installed_version: None,
            required_version,
        } => async_i18n_text_required(
            cx,
            "LaunchPrereq.issueUwpDependencies.reasonVersionUnknown",
            required_version,
        ),
    };

    format!("{} ({reason})", dependency.name)
}

fn requires_admin_notice(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("access denied")
        || lower.contains("requires administrator")
        || lower.contains("permission denied")
        || lower.contains("0x80070005")
        || message.contains("权限")
        || message.contains("拒绝")
        || message.contains("管理员")
}

fn spawn_launcher_snapshot_pump(task_id: Arc<str>, cx: &mut App) {
    let mut updates = task_manager::subscribe_task_updates();
    let mut log_updates = task_manager::subscribe_task_log_updates();
    let initial_snapshot = task_manager::snapshot_arc(task_id.as_ref());
    let initial_logs = task_manager::task_logs_snapshot(task_id.as_ref());
    cx.update_global(|state: &mut LauncherState, _cx| {
        if state.task_id.as_deref() == Some(task_id.as_ref()) {
            if let Some(snapshot) = initial_snapshot {
                state.apply_snapshot(snapshot);
            }
            state.apply_task_logs(initial_logs.logs, initial_logs.version);
        }
    });

    cx.spawn({
        let task_id = task_id.clone();
        async move |cx| {
            loop {
                let snapshot = tokio::select! {
                    update = updates.recv() => match update {
                        Ok(snapshot) => Some(snapshot),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "launcher snapshot pump lagged; resyncing");
                            task_manager::snapshot_arc(task_id.as_ref())
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            warn!("launcher snapshot pump closed");
                            break;
                        }
                    },
                    log_update = log_updates.recv() => {
                        match log_update {
                            Ok(log_task_id) => {
                                if log_task_id.as_ref() == task_id.as_ref() {
                                    let log_snapshot =
                                        task_manager::task_logs_snapshot(task_id.as_ref());
                                    cx.update_global(|state: &mut LauncherState, _cx| {
                                        if state.task_id.as_deref() == Some(task_id.as_ref()) {
                                            state.apply_task_logs(
                                                log_snapshot.logs,
                                                log_snapshot.version,
                                            );
                                        }
                                    })?;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(skipped, "launcher log pump lagged; resyncing");
                                let log_snapshot =
                                    task_manager::task_logs_snapshot(task_id.as_ref());
                                cx.update_global(|state: &mut LauncherState, _cx| {
                                    if state.task_id.as_deref() == Some(task_id.as_ref()) {
                                        state.apply_task_logs(
                                            log_snapshot.logs,
                                            log_snapshot.version,
                                        );
                                    }
                                })?;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                warn!("launcher log pump closed");
                                break;
                            }
                        }
                        None
                    }
                };
                let Some(snapshot) = snapshot else {
                    continue;
                };
                if snapshot.id.as_ref() != task_id.as_ref() {
                    continue;
                }

                let terminal = matches!(
                    snapshot.status.as_ref(),
                    "completed" | "cancelled" | "error"
                );
                let snapshot_clone = snapshot.clone();
                if let Err(error) = cx.update_global(|state: &mut LauncherState, _cx| {
                    if state.task_id.as_deref() == Some(task_id.as_ref()) {
                        state.apply_snapshot(snapshot_clone);
                    }
                }) {
                    warn!("launcher snapshot update failed: {error:?}");
                    break;
                }

                if terminal {
                    // A cancel from Tasks (rather than this dialog) also retires
                    // the outstanding check, so its late success cannot launch.
                    if snapshot.status.as_ref() == "cancelled" {
                        cx.update_global(|state: &mut LaunchPrereqState, _| {
                            if state.launch_task.as_ref() == Some(&task_id) {
                                state.cancel_active_request();
                            }
                        })?;
                    }
                    if snapshot.status.as_ref() == "completed" {
                        cx.background_executor()
                            .timer(Duration::from_millis(900))
                            .await;
                        let now = std::time::Instant::now();
                        let _ = cx.update_global(|state: &mut LauncherState, _cx| {
                            if state.task_id.as_deref() == Some(task_id.as_ref()) {
                                state.request_close(now);
                            }
                        });
                    }
                    break;
                }
            }
            Ok::<(), Error>(())
        }
    })
    .detach();
}

pub(crate) fn snapshot_changed(
    previous: &LauncherSnapshot,
    current: &LauncherSnapshot,
) -> bool {
    previous.show_modal != current.show_modal
        || previous.modal_visible != current.modal_visible
        || previous.task_id != current.task_id
        || previous.version_folder != current.version_folder
        || previous.version_name != current.version_name
        || previous.version != current.version
        || previous.kind != current.kind
        || previous.package_path != current.package_path
        || previous.loader_version != current.loader_version
        || previous
            .last_snapshot
            .as_ref()
            .map(|snapshot| snapshot.sequence)
            != current
                .last_snapshot
                .as_ref()
                .map(|snapshot| snapshot.sequence)
        || previous.log_version != current.log_version
}
