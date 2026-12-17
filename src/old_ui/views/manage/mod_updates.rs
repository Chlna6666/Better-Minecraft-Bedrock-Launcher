use std::path::PathBuf;

use tokio::{sync::watch, task::AbortHandle};

use super::*;
use crate::core::levilamina::{
    LeviLaminaInstallStage, start_mod_update,
    updates::{self, CheckProgress, ModUpdate, UpdateReport},
};
use crate::old_ui::components::tooltip::Tooltip;
mod dialog;

pub(super) use dialog::render;

#[derive(Default)]
pub(super) struct UpdateChecks(HashMap<SharedString, UpdateDialog>);

impl Global for UpdateChecks {}

impl UpdateChecks {
    pub(super) fn get(&self, path: &SharedString) -> Option<&UpdateDialog> {
        self.0.get(path)
    }

    pub(super) fn phase(&self, path: &SharedString) -> Option<CheckPhase> {
        self.get(path).map(|state| match state {
            UpdateDialog::Checking { .. } => CheckPhase::Checking,
            _ => CheckPhase::Result,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckPhase {
    Checking,
    Result,
}

#[derive(Clone)]
pub(super) enum UpdateDialog {
    Checking {
        abort: AbortHandle,
        progress: CheckProgress,
    },
    Ready {
        report: Arc<UpdateReport>,
        selected: Vec<bool>,
    },
    Failed(SharedString),
}

impl ManagePageView {
    fn open_mod_updates(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = self.selected_version(state).filter(|version| {
            state.tab == ManageTab::Mod && !self.mod_update_instances.contains(&version.path)
        }) else {
            return;
        };
        let path = version.path.clone();
        self.mod_updates_dialog = Some(path.clone());
        if cx.global::<UpdateChecks>().get(&path).is_none() {
            start_check(path, cx);
        }
        cx.notify();
    }

    pub(super) fn hide_mod_updates(&mut self) {
        self.mod_updates_dialog = None;
    }

    fn close_mod_updates(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.mod_updates_dialog.take() {
            cx.update_global(|checks: &mut UpdateChecks, _| {
                if let Some(UpdateDialog::Checking { abort, .. }) = checks.0.remove(&path) {
                    abort.abort();
                }
            });
            cx.notify();
        }
    }

    fn retry_mod_updates(&mut self, cx: &mut Context<Self>) {
        self.close_mod_updates(cx);
        self.open_mod_updates(cx);
    }

    fn edit_mod_selection(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut [bool])) {
        if let Some(path) = &self.mod_updates_dialog {
            cx.update_global(|checks: &mut UpdateChecks, _| {
                if let Some(UpdateDialog::Ready { selected, .. }) = checks.0.get_mut(path) {
                    edit(selected);
                }
            });
        }
    }

    fn apply_mod_updates(&mut self, cx: &mut Context<Self>) {
        let Some(path) = &self.mod_updates_dialog else {
            return;
        };
        let Some(UpdateDialog::Ready { report, selected }) = cx.global::<UpdateChecks>().get(path)
        else {
            return;
        };
        let state = cx.global::<ManagePageState>();
        let Some(version) = self.selected_version(state).filter(|version| {
            &version.path == path
                && state.tab == ManageTab::Mod
                && state.selected_instance_revision() == self.last_selected_instance_revision
                && !self.mod_update_instances.contains(path)
        }) else {
            return;
        };
        let path = path.clone();
        let choices = report
            .updates
            .iter()
            .zip(selected)
            .filter(|(_, selected)| **selected)
            .map(|(update, _)| update.clone())
            .collect::<Vec<_>>();
        if choices.is_empty() {
            return;
        }
        let updates = match start_mod_update(
            PathBuf::from(path.as_ref()),
            version.version.to_string(),
            report.loader_version.clone(),
            choices,
        ) {
            Ok(handle) => handle.updates,
            Err(error) => {
                toast::error(cx, SharedString::from(error));
                return;
            }
        };
        self.mod_update_instances.insert(path.clone());
        self.close_mod_updates(cx);
        self.watch_mod_install(path, updates, cx);
    }

    fn watch_mod_install(
        &self,
        path: SharedString,
        mut updates: watch::Receiver<crate::core::levilamina::LeviLaminaInstallSnapshot>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |handle, cx| {
            let result = loop {
                match updates.borrow_and_update().stage.clone() {
                    LeviLaminaInstallStage::Completed { message } => break Some(Ok(message)),
                    LeviLaminaInstallStage::Failed { message } => break Some(Err(message)),
                    _ => {}
                }
                if updates.changed().await.is_err() {
                    break None;
                }
            };
            let _ = handle.update(cx, |this, cx| {
                this.mod_update_instances.remove(&path);
                match result {
                    Some(Ok(message)) => {
                        let key = snapshots::Key::Mods(path);
                        snapshots::invalidate_matching(|candidate| candidate == &key);
                        this.reload_matching(|candidate| candidate == &key, cx);
                        toast::success(cx, SharedString::from(message.to_string()));
                    }
                    Some(Err(message)) => {
                        toast::error(cx, SharedString::from(message.to_string()));
                    }
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn start_check(path: SharedString, cx: &mut App) {
    let directory = PathBuf::from(path.as_ref());
    let (send, mut receive) = watch::channel(CheckProgress::default());
    let task = match crate::tasks::runtime::spawn_io(updates::check(directory, send)) {
        Ok(task) => task,
        Err(error) => {
            cx.update_global(|checks: &mut UpdateChecks, _| {
                checks.0.insert(path, UpdateDialog::Failed(error.into()));
            });
            return;
        }
    };
    let id = task.id();
    cx.update_global(|checks: &mut UpdateChecks, _| {
        checks.0.insert(
            path.clone(),
            UpdateDialog::Checking {
                abort: task.abort_handle(),
                progress: CheckProgress::default(),
            },
        );
    });
    cx.spawn(async move |cx| {
            while receive.changed().await.is_ok() {
                let current = receive.borrow_and_update().clone();
                if cx.update_global(|checks: &mut UpdateChecks, _| {
                    if let Some(UpdateDialog::Checking { abort, progress }) = checks.0.get_mut(&path)
                        && abort.id() == id
                    {
                        *progress = current;
                    }
                }).is_err() {
                    task.abort();
                    return;
                }
            }
            let result = task.await.map_err(|error| error.to_string()).and_then(|result| result);
            let _ = cx.update_global(|checks: &mut UpdateChecks, _| {
                if matches!(checks.get(&path), Some(UpdateDialog::Checking { abort, .. }) if abort.id() == id) {
                    checks.0.insert(path, match result {
                        Ok(report) => UpdateDialog::Ready {
                            selected: vec![true; report.updates.len()], report: Arc::new(report),
                        },
                        Err(error) => UpdateDialog::Failed(error.into()),
                    });
                }
            });
        }).detach();
}

pub(super) fn toolbar_button(
    colors: &ThemeColors,
    path: &SharedString,
    busy: bool,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let (icon, label) = match cx.global::<UpdateChecks>().phase(path) {
        _ if busy => (
            lucide_gpui::icon!(loader_circle),
            t!("LeviLaminaMods.installing"),
        ),
        Some(CheckPhase::Checking) => (
            lucide_gpui::icon!(loader_circle),
            t!("LeviLaminaUpdates.view_progress"),
        ),
        Some(CheckPhase::Result) => (
            lucide_gpui::icon!(list_checks),
            t!("LeviLaminaUpdates.view_result"),
        ),
        None => (
            lucide_gpui::icon!(refresh_cw),
            t!("LeviLaminaUpdates.check"),
        ),
    };
    let button = toolbar_glyph_button("manage-check-mod-updates", icon, colors)
        .flex_none()
        .when(busy, |button| button.opacity(0.55).cursor_default())
        .when(!busy, |button| {
            button.on_click(cx.listener(|this, _, _, cx| this.open_mod_updates(cx)))
        });
    Tooltip::new(label).attach(button).into_any_element()
}
