use crate::core::linux_runtime::check_linux_runtime;
use crate::core::minecraft::launcher::{LaunchRequest, start_launch_task};
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{self, TaskSnapshot};
use crate::ui::state::launcher::LauncherState;
use anyhow::Error;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, ClipboardItem, Context, SharedString,
    Subscription, Timer,
};
use gpui_hooks::hooks::{UseRefHook, UseStateHook};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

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
        let observed_state = snapshot_state.clone();
        let observer = cx.observe_global::<LauncherState>(move |_, cx| {
            let current = snapshot(cx);
            if observed_state.with(|value| snapshot_changed(value, &current)) {
                observed_state.set(current);
                cx.notify();
            }
        });
        *subscription.borrow_mut() = Some(observer);
    }

    let current = snapshot(cx);
    if snapshot_state.with(|value| snapshot_changed(value, &current)) {
        snapshot_state.set(current.clone());
    }
    current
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
        warn!(version_name = %version.name, "Linux launch request has no package path");
        return None;
    }
    if cx.read_global(|state: &LauncherState, _cx| state.launch_in_progress()) {
        debug!(version_name = %version.name, "ignored duplicate Linux launch request");
        return None;
    }

    // The launch task owns preflight on its worker. Keep the caller's task ID
    // immediately available (including import and map-account launch flows).
    Some(begin_launch_task(version, account, cx))
}

pub fn close(cx: &mut App) {
    let now = std::time::Instant::now();
    cx.update_global(|state: &mut LauncherState, _cx| state.request_close(now));
}

pub fn minimize(cx: &mut App) {
    cx.update_global(|state: &mut LauncherState, _cx| state.dismiss_modal());
}

pub fn cancel(cx: &mut App) {
    let task_id = cx
        .global::<LauncherState>()
        .task_id
        .as_ref()
        .map(ToString::to_string);
    if let Some(task_id) = task_id {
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
        let failed = state
            .last_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.status.as_ref() == "error");
        if !failed || state.package_path.is_empty() {
            return None;
        }
        Some((
            LaunchVersionDescriptor {
                folder: state.version_folder.clone(),
                name: state.version_name.clone(),
                version: state.version.clone(),
                kind: state.kind.clone(),
                path: state.package_path.clone(),
                launch_args: (!state.launch_args.is_empty()).then(|| state.launch_args.clone()),
            },
            state.world_account,
        ))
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
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(format!("{message}\n\n—— 启动日志 ——\n{joined}"))
            }
            (Some(message), true) => Some(message),
            (None, false) => Some(
                logs.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            (None, true) => None,
        }
    });
    let has_text = copy_text.as_ref().is_some_and(|text| !text.is_empty());
    debug!(
        has_text,
        text_len = copy_text.as_ref().map(|text| text.len()).unwrap_or(0),
        "copy_error invoked"
    );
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

fn begin_launch_task(
    version: LaunchVersionDescriptor,
    account: Option<crate::core::bedrock_auth::world_launch::Account>,
    cx: &mut App,
) -> Arc<str> {
    let request = LaunchRequest {
        world_account: account,
        launch_args: version
            .launch_args
            .as_ref()
            .map(|value| Arc::from(value.as_ref())),
        ..LaunchRequest::new(
            version.folder.to_string(),
            version.name.to_string(),
            version.version.to_string(),
            version.path.to_string(),
        )
    };
    let task_id: Arc<str> = Arc::from(start_launch_task(request));
    info!(task_id = %task_id, version_name = %version.name, "created Linux Proton launch task");

    cx.update_global(|state: &mut LauncherState, _cx| {
        state.begin(
            task_id.clone(),
            version.folder,
            version.name,
            version.version,
            version.kind,
            version.path,
            version.launch_args,
            SharedString::from("Proton / Wine"),
            std::time::Instant::now(),
        );
        state.world_account = account;
    });
    spawn_launcher_snapshot_pump(task_id.clone(), cx);
    task_id
}

fn refresh_runtime_after_launch_failure(task_id: Arc<str>, cx: &mut App) {
    use crate::ui::state::linux_runtime::LinuxRuntimeState;
    let previous_request = cx.read_global(|state: &LinuxRuntimeState, _cx| state.request_id);
    cx.spawn(async move |cx| {
        let check = crate::tasks::runtime::blocking::run_io(check_linux_runtime).await;
        cx.update(|cx| {
            let still_current = cx.read_global(|state: &LauncherState, _cx| {
                state.task_id.as_deref() == Some(task_id.as_ref())
            });
            if !still_current {
                return;
            }
            let request_id = cx.update_global(|state: &mut LinuxRuntimeState, _cx| {
                if state.request_id != previous_request {
                    None
                } else {
                    state.begin_check(false)
                }
            });
            let Some(request_id) = request_id else {
                return;
            };
            match check {
                Ok(check) => {
                    let missing = !check.is_ready();
                    let applied = cx.update_global(|state: &mut LinuxRuntimeState, _cx| {
                        state.apply_check(request_id, check)
                    });
                    if applied && missing {
                        // Replace the generic launch dialog with the actual
                        // dependency diagnosis and install/settings actions.
                        cx.update_global(|state: &mut LauncherState, _cx| state.dismiss_modal());
                    }
                }
                Err(error) => {
                    warn!(%error,"Linux runtime failure diagnosis failed");
                    cx.update_global(|state: &mut LinuxRuntimeState, _cx| {
                        state.set_check_error(request_id, error)
                    });
                    cx.update_global(|state: &mut LauncherState, _cx| state.dismiss_modal());
                }
            }
        })?;
        Ok::<(), Error>(())
    })
    .detach();
}

fn spawn_launcher_snapshot_pump(task_id: Arc<str>, cx: &mut App) {
    // Subscribe before reading current state so a fast update cannot be lost.
    let mut updates = task_manager::subscribe_task_updates();
    let mut log_updates = task_manager::subscribe_task_log_updates();
    let initial_snapshot = task_manager::snapshot_arc(task_id.as_ref());
    let initial_logs = task_manager::task_logs_snapshot(task_id.as_ref());
    cx.update_global(|state: &mut LauncherState, _cx| {
        if state.task_id.as_deref() == Some(task_id.as_ref()) {
            if let Some(snapshot) = initial_snapshot.clone() {
                state.apply_snapshot(snapshot);
            }
            state.apply_task_logs(initial_logs.logs, initial_logs.version);
        }
    });
    if initial_snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.status.as_ref() == "error" && snapshot.stage == TaskStage::RESOLVING_RUNNER
    }) {
        refresh_runtime_after_launch_failure(task_id, cx);
        return;
    }

    cx.spawn({
        let task_id = task_id.clone();
        async move |cx| {
            loop {
                let snapshot = tokio::select! {
                    update = updates.recv() => match update {
                        Ok(snapshot) => Some(snapshot),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "Linux launcher snapshot pump lagged; resyncing");
                            task_manager::snapshot_arc(task_id.as_ref())
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            warn!("Linux launcher snapshot pump closed");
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
                                warn!(skipped, "Linux launcher log pump lagged; resyncing");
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
                                warn!("Linux launcher log pump closed");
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
                let snapshot_for_state = snapshot.clone();
                cx.update_global(|state: &mut LauncherState, _cx| {
                    if state.task_id.as_deref() == Some(task_id.as_ref()) {
                        state.apply_snapshot(snapshot_for_state);
                    }
                })?;
                if snapshot.status.as_ref() == "running"
                    && snapshot.stage == TaskStage::RUNNING_GAME
                {
                    Timer::after(Duration::from_millis(900)).await;
                    let now = std::time::Instant::now();
                    cx.update_global(|state: &mut LauncherState, _cx| {
                        if state.task_id.as_deref() == Some(task_id.as_ref()) {
                            state.request_close(now);
                        }
                    })?;
                }
                if terminal {
                    if snapshot.status.as_ref() == "error"
                        && snapshot.stage == TaskStage::RESOLVING_RUNNER
                    {
                        cx.update(|cx| refresh_runtime_after_launch_failure(task_id.clone(), cx))?;
                    }
                    if snapshot.status.as_ref() == "completed" {
                        Timer::after(Duration::from_millis(900)).await;
                        let now = std::time::Instant::now();
                        cx.update_global(|state: &mut LauncherState, _cx| {
                            if state.task_id.as_deref() == Some(task_id.as_ref()) {
                                state.request_close(now);
                            }
                        })?;
                    }
                    break;
                }
            }
            Ok::<(), Error>(())
        }
    })
    .detach();
}

pub(crate) fn snapshot_changed(previous: &LauncherSnapshot, current: &LauncherSnapshot) -> bool {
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
