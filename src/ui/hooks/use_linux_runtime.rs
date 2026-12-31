use crate::core::linux_runtime::{
    check_linux_runtime, start_linux_runtime_install, start_proton_gdk_install_latest,
};
use crate::tasks::task_manager;
use crate::ui::state::linux_runtime::{LinuxRuntimeState, LinuxRuntimeStatus};
use anyhow::Error;
use gpui::{App, AsyncApp, BorrowAppContext as _, Timer};
use std::{sync::Arc, time::Duration};

pub fn start_startup_check(cx: &mut App) {
    let onboarding = cx
        .global::<crate::ui::onboarding::state::OnboardingTourState>()
        .blocks_startup();
    let request_id = cx.update_global(|state: &mut LinuxRuntimeState, _| {
        if state.check_started {
            None
        } else {
            state.hold_for_onboarding(onboarding);
            state.begin_check(false)
        }
    });
    if let Some(request_id) = request_id {
        spawn_check(request_id, cx);
    }
}

pub(crate) fn onboarding_finished(cx: &mut App) {
    cx.update_global(|state: &mut LinuxRuntimeState, _| state.release_onboarding());
}

pub fn recheck(cx: &mut App) {
    let request_id = cx.update_global(|state: &mut LinuxRuntimeState, _| state.begin_check(true));
    if let Some(request_id) = request_id {
        spawn_check(request_id, cx);
    }
}
pub fn dismiss(cx: &mut App) {
    cx.update_global(|state: &mut LinuxRuntimeState, _| state.dismiss());
}
pub fn open_proton_gdk_settings(cx: &mut App) {
    dismiss(cx);
    crate::ui::views::settings::select_page(
        crate::ui::views::settings::state::SettingsTab::ProtonGdk,
        cx,
    );
    crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Settings);
}

pub fn can_authorize_install(state: &LinuxRuntimeState) -> bool {
    matches!(
        state.status,
        LinuxRuntimeStatus::Missing | LinuxRuntimeStatus::Error
    ) && state
        .check
        .as_ref()
        .is_some_and(|check| check.setup.can_install())
}

pub(crate) fn cancel(cx: &mut App) {
    let id = cx.update_global(|state: &mut LinuxRuntimeState, _| {
        if state.status != LinuxRuntimeStatus::Installing {
            return None;
        }
        state.cancel_requested = true;
        state.install_task_id.clone()
    });
    if let Some(id) = id {
        task_manager::cancel_task(&id);
    }
}
pub(crate) fn toggle_assets(cx: &mut App) {
    cx.update_global(|state: &mut LinuxRuntimeState, _| state.expanded = !state.expanded);
}

pub(crate) fn toggle_details(cx: &mut App) {
    cx.update_global(|state: &mut LinuxRuntimeState, _| {
        state.details_expanded = !state.details_expanded
    });
}
async fn wait_for_task(
    request_id: u64,
    id: Arc<str>,
    host: bool,
    cx: &mut AsyncApp,
) -> Result<bool, String> {
    let mut last = None;
    loop {
        let snapshot =
            task_manager::snapshot_arc(&id).ok_or_else(|| "Task no longer available".to_owned())?;
        let mut children = if host {
            Vec::new()
        } else {
            task_manager::snapshot_arcs()
                .into_iter()
                .filter(|child| child.parent_id.as_deref() == Some(id.as_ref()))
                .collect::<Vec<_>>()
        };
        children.sort_by(|a, b| a.title.cmp(&b.title).then(a.id.cmp(&b.id)));
        let signature = (
            snapshot.sequence,
            children
                .iter()
                .map(|child| (child.id.clone(), child.sequence))
                .collect::<Vec<_>>(),
        );
        if last.as_ref() != Some(&signature) {
            cx.update(|cx| {
                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                    state.record_task(request_id, host, snapshot.clone(), children)
                });
            })
            .map_err(|error| error.to_string())?;
            last = Some(signature);
        }
        if task_manager::is_terminal_status(&snapshot.status) {
            return match snapshot.status.as_ref() {
                "completed" => Ok(true),
                "cancelled" => Ok(false),
                _ => Err(snapshot
                    .message
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| t!("LinuxRuntime.install_failed").to_string())),
            };
        }
        Timer::after(Duration::from_millis(125)).await;
    }
}
fn cancelled(request_id: u64, cx: &mut AsyncApp) -> Result<bool, Error> {
    Ok(cx.update(|cx| {
        let state = cx.global::<LinuxRuntimeState>();
        state.request_id != request_id || state.cancel_requested
    })?)
}

pub fn authorize_and_install(cx: &mut App) {
    let Some((request_id, plan)) =
        cx.update_global(|state: &mut LinuxRuntimeState, _| state.begin_install())
    else {
        return;
    };
    cx.spawn(async move |cx| {
        // Confirm the approved plan is still current before any action. We
        // never add packages that weren't shown or switch to a new runner
        // source just because the environment changed concurrently.
        let mut error = None;
        let initial = crate::tasks::runtime::blocking::run_io(check_linux_runtime).await;
        match initial {
            Ok(check) => {
                let old = plan.host.as_ref().map(|p| p.command_preview());
                let new = check.setup.host.as_ref().map(|p| p.command_preview());
                if !check.is_ready()
                    && (!check.setup.manual.is_empty()
                        || (new.is_some() && old != new)
                        || (check.setup.bundle.is_some() && check.setup.bundle != plan.bundle))
                {
                    error = Some(t!("LinuxRuntime.setup_plan_changed").to_string());
                } else if let Some(host) = check.setup.host.filter(|_| old == new) {
                    if !cancelled(request_id, cx)? {
                        let id: Arc<str> = start_linux_runtime_install(host).into();
                        cx.update_global(|state: &mut LinuxRuntimeState, _| {
                            state.attach_task(request_id, id.clone())
                        })?;
                        match wait_for_task(request_id, id, true, cx).await {
                            Ok(true) => {
                                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                                    state.complete_step(request_id)
                                })?;
                            }
                            Ok(false) => {
                                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                                    state.cancel_requested = true
                                })?;
                            }
                            Err(e) => {
                                error = Some(e);
                            }
                        }
                    }
                } else if plan.host.is_some() {
                    cx.update_global(|state: &mut LinuxRuntimeState, _| {
                        state.complete_step(request_id)
                    })?;
                }
            }
            Err(e) => error = Some(e),
        }

        if error.is_none() && !cancelled(request_id, cx)? {
            match crate::tasks::runtime::blocking::run_io(check_linux_runtime).await {
                Ok(check) if check.is_ready() => {
                    if plan.bundle.is_some() {
                        cx.update_global(|state: &mut LinuxRuntimeState, _| {
                            state.complete_step(request_id)
                        })?;
                    }
                }
                Ok(check)
                    if check.setup.host.is_none()
                        && check.setup.manual.is_empty()
                        && check.setup.bundle == plan.bundle =>
                {
                    if let Some(source) = plan.bundle {
                        if !cancelled(request_id, cx)? {
                            let id: Arc<str> = start_proton_gdk_install_latest(source).into();
                            cx.update_global(|state: &mut LinuxRuntimeState, _| {
                                state.attach_task(request_id, id.clone())
                            })?;
                            match wait_for_task(request_id, id, false, cx).await {
                                Ok(true) => {
                                    cx.update_global(|state: &mut LinuxRuntimeState, _| {
                                        state.complete_step(request_id)
                                    })?;
                                }
                                Ok(false) => {
                                    cx.update_global(|state: &mut LinuxRuntimeState, _| {
                                        state.cancel_requested = true
                                    })?;
                                }
                                Err(e) => {
                                    error = Some(e);
                                }
                            }
                        }
                    }
                }
                Ok(_) => error = Some(t!("LinuxRuntime.setup_plan_changed").to_string()),
                Err(e) => error = Some(e),
            }
        }
        // Re-probe actual contents after every outcome (including cancellation),
        // so retry only downloads/installs what is still missing.
        let check = crate::tasks::runtime::blocking::run_io(check_linux_runtime).await;
        let was_cancelled = cancelled(request_id, cx)?;
        match check {
            Ok(check) => {
                if error.is_none() && !was_cancelled && !check.is_ready() {
                    error = Some(t!("LinuxRuntime.install_ended_missing").to_string());
                }
                if was_cancelled {
                    error = None;
                }
                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                    state.finish(request_id, check, error, was_cancelled)
                })?;
            }
            Err(e) => cx.update_global(|state: &mut LinuxRuntimeState, _| {
                state.set_install_error(request_id, e)
            })?,
        }
        Ok::<(), Error>(())
    })
    .detach();
}

fn spawn_check(request_id: u64, cx: &mut App) {
    cx.spawn(async move |cx| {
        match crate::tasks::runtime::blocking::run_io(check_linux_runtime).await {
            Ok(check) => {
                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                    state.apply_check(request_id, check)
                })?;
            }
            Err(e) => {
                cx.update_global(|state: &mut LinuxRuntimeState, _| {
                    state.set_check_error(request_id, e)
                })?;
            }
        }
        Ok::<(), Error>(())
    })
    .detach();
}
