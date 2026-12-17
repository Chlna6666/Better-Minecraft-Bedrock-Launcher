use super::{TaskConfirmAction, TaskConfirmDialog, TasksPageView};
use crate::tasks::command::{self, TaskCommand};
use crate::tasks::task_manager::{self, TaskOwner};
use crate::old_ui::components::toast;
use crate::old_ui::state::i18n::I18n;
use gpui::*;
use std::sync::Arc;

impl TasksPageView {
    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }

        self.active = active;
        if active {
            // A resident page may have missed Theme/I18n updates while inactive.
            // Reactivation must refresh its cached visual tree even if tasks are unchanged.
            cx.notify();
            self.apply_render_model(super::build_render_model(), cx);
        }
    }

    pub(crate) fn toggle_pause_task(&mut self, task_id: Arc<str>, cx: &mut Context<Self>) {
        let snapshot = task_manager::snapshot_arc(task_id.as_ref());
        let command = match snapshot.as_ref().map(|snapshot| snapshot.status.as_ref()) {
            Some("paused") => Some(TaskCommand::Resume),
            Some("running") => Some(TaskCommand::Pause),
            // A pause already requested: treat as no-op success so the UI does
            // not flash an error while the worker travels to its checkpoint.
            Some("pausing") => return,
            _ => None,
        };
        let success = command.is_some_and(|command| {
            command::apply(&TaskOwner::Core, task_id.as_ref(), command).is_ok()
        });

        if !success {
            let message = cx
                .global::<I18n>()
                .t_key(crate::i18n_key!("Tasks.pause_unavailable"));
            toast::error(cx, message);
            return;
        }
    }

    pub(crate) fn prompt_cancel_task(&mut self, task_id: Arc<str>, cx: &mut Context<Self>) {
        let subject = task_manager::snapshot_arc(task_id.as_ref())
            .map(|snapshot| super::task_subject(&snapshot))
            .unwrap_or_else(|| {
                cx.global::<I18n>()
                    .t_key(crate::i18n_key!("Tasks.this_task"))
                    .to_string()
            });
        let _i18n = cx.global::<I18n>();
        self.open_confirm(
            task_id,
            t!("Tasks.cancel_title"),
            t!("Tasks.cancel_description", subject = subject),
            TaskConfirmAction::CancelTask,
            cx,
        );
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let task_events = task_manager::task_event_stream();
        let mut this = Self {
            _subscriptions: Vec::new(),
            confirm_dialog: None,
            task_snapshots: task_manager::snapshot_arcs_map(),
            render_model: super::TasksPageRenderModel::loading(),
            card_motions: Default::default(),
            finished_hold_until: Default::default(),
            hidden_finished_ids: Default::default(),
            user_cancelled_ids: Default::default(),
            pending_exit_motions: Default::default(),
            transition_cards: Default::default(),
            motion_sequence: 0,
            active: true,
        };
        this.apply_render_model(super::build_render_model(), cx);

        this._subscriptions
            .push(
                cx.observe_global::<crate::old_ui::state::theme::ThemeState>(|this, cx| {
                    if this.active {
                        cx.notify();
                    }
                }),
            );
        this._subscriptions
            .push(cx.observe_global::<I18n>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }));
        let stream_task = cx.spawn_stream(task_events, |this, delivery, cx| {
            let mut render_model_changed = false;
            match delivery {
                task_manager::TaskEventDelivery::Event(task_manager::TaskEvent::Updated(
                    snapshot,
                )) => {
                    render_model_changed = this.apply_task_snapshot(snapshot);
                }
                task_manager::TaskEventDelivery::Event(task_manager::TaskEvent::Removed(
                    task_id,
                )) => {
                    render_model_changed = this.remove_task_snapshot(task_id.as_ref());
                }
                task_manager::TaskEventDelivery::Batch(events) => {
                    for event in events {
                        match event {
                            task_manager::TaskEvent::Updated(snapshot) => {
                                render_model_changed |= this.apply_task_snapshot(snapshot);
                            }
                            task_manager::TaskEvent::Removed(task_id) => {
                                render_model_changed |= this.remove_task_snapshot(task_id.as_ref());
                            }
                        }
                    }
                }
                task_manager::TaskEventDelivery::ResyncRequired => {
                    this.refresh_task_snapshots();
                    render_model_changed = true;
                }
            }

            if this.active && render_model_changed {
                this.apply_render_model(this.local_render_model(), cx);
            }
        });
        this._subscriptions.push(Subscription::new(move || {
            drop(stream_task);
        }));

        this
    }

    pub(super) fn open_confirm(
        &mut self,
        task_id: Arc<str>,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
        action: TaskConfirmAction,
        cx: &mut Context<Self>,
    ) {
        self.confirm_dialog = Some(TaskConfirmDialog {
            task_id,
            title: title.into(),
            description: description.into(),
            action,
        });
        cx.notify();
    }

    pub(crate) fn close_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirm_dialog = None;
        cx.notify();
    }

    pub(crate) fn open_error_dialog(
        &mut self,
        task_id: Arc<str>,
        _title: SharedString,
        message: SharedString,
        cx: &mut Context<Self>,
    ) {
        // Keep a correlation ID in the shareable report without exposing
        // instance names or unrelated file paths.
        let safe_task_id = if task_id.len() <= 80
            && task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            task_id.as_ref()
        } else {
            "[hidden]"
        };
        let detail = format!("task_id={safe_task_id}\n{message}");
        cx.update_global(
            |state: &mut crate::old_ui::state::diagnostics::DiagnosticsState, _cx| {
                let report_id = state.record_operation_error("task_failure", &detail);
                state.show_operation_report(&report_id);
            },
        );
        cx.notify();
    }

    pub(super) fn perform_confirm_action(
        &mut self,
        task_id: Arc<str>,
        action: TaskConfirmAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            TaskConfirmAction::CancelTask => {
                self.mark_user_cancelled(task_id.clone());
                if let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref()) {
                    let model = super::build_task_card_model(snapshot.as_ref());
                    self.schedule_exit_motion(task_id.clone(), model, cx);
                }
                let _ = command::apply(&TaskOwner::Core, task_id.as_ref(), TaskCommand::Cancel);
                if let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref()) {
                    self.apply_task_snapshot(snapshot);
                }
                self.apply_render_model(self.local_render_model(), cx);
                self.close_confirm(cx);
            }
            TaskConfirmAction::RemoveTask => {
                if let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref()) {
                    let model = super::build_task_card_model(snapshot.as_ref());
                    self.schedule_exit_motion(task_id.clone(), model, cx);
                }
                task_manager::remove_task(task_id.as_ref());
                self.remove_task_snapshot(task_id.as_ref());
                self.apply_render_model(self.local_render_model(), cx);
                self.close_confirm(cx);
            }
            TaskConfirmAction::DeleteDownloadFile => {
                let path = task_manager::snapshot_arc(task_id.as_ref())
                    .and_then(|snapshot| snapshot.message.clone());
                self.close_confirm(cx);

                let Some(path) = path else {
                    return;
                };
                let path = path.to_string();

                cx.spawn(async move |_handle, cx| {
                    match crate::downloads::api::delete_download_path(path).await {
                        Ok(()) => {
                            let message = cx
                                .read_global(|i18n: &I18n, _cx| {
                                    i18n.t_key(crate::i18n_key!("Tasks.download_deleted"))
                                })
                                .unwrap_or_else(|_| SharedString::from("Local download deleted"));
                            toast::async_app::push(cx, toast::ToastKind::Success, message);
                        }
                        Err(error) => {
                            let message = cx
                                .read_global(|_i18n: &I18n, _cx| {
                                    t!("Tasks.download_delete_failed", error = error)
                                })
                                .unwrap_or_else(|_| {
                                    SharedString::from("Failed to delete download")
                                });
                            toast::async_app::push(cx, toast::ToastKind::Error, message);
                            return Err(anyhow::Error::msg(error));
                        }
                    }
                    Ok::<(), anyhow::Error>(())
                })
                .detach_logged(cx);
            }
        }
    }
}
