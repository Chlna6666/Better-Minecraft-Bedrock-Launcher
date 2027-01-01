use super::{VersionSettingsModalState, row};
use crate::core::levilamina::{LeviLaminaInstallRequest, LeviLaminaInstallStage};
use crate::ui::components::button::command;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::{dialog, modal, toast};
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::{
    ManagePageView,
    state::{ManagePageState, ManageTab},
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{path::PathBuf, rc::Rc};
use tracing::warn;

pub(super) fn settings_row(
    state: &VersionSettingsModalState,
    c: &ThemeColors,
    view: WeakEntity<ManagePageView>,
) -> Div {
    let installed = state.levilamina_installation.loader_version.as_ref();
    let status = if let Some(version) = installed {
        let loader = SharedString::from(version.clone());
        let preloader = state
            .levilamina_installation
            .preloader_version
            .as_deref()
            .map(SharedString::from)
            .unwrap_or_else(|| t!("ManagePage.levilamina.not_detected"));
        let runtime = if state.levilamina_installation.has_runtime_data {
            t!("ManagePage.levilamina.runtime_ready")
        } else {
            t!("ManagePage.levilamina.runtime_missing")
        };
        t!(
            "ManagePage.levilamina.status",
            loader = loader,
            preloader = preloader,
            runtime = runtime
        )
    } else if state.levilamina_loading {
        t!("ManagePage.levilamina.checking")
    } else if state.levilamina_versions.is_empty() {
        t!("ManagePage.levilamina.unsupported")
    } else {
        t!("ManagePage.levilamina.not_installed")
    };
    let path = state.version.path.clone();
    let control = command(c, "manage-levilamina-open", false)
        .h(px(36.))
        .child(if installed.is_some() {
            t!("InstanceSettings.manage_loader")
        } else {
            t!("InstanceSettings.install_loader")
        })
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.loader_dialog_path = Some(path.clone());
                cx.notify();
            });
        });
    row(c, "LeviLamina".into(), Some(status), control)
}

pub(in crate::ui::views::manage) fn render_dialog(
    c: &ThemeColors,
    owner: &Entity<ManagePageView>,
    cx: &App,
) -> Option<AnyElement> {
    let this = owner.read(cx);
    let page = cx.global::<ManagePageState>();
    if page.tab != ManageTab::VersionSettings {
        return None;
    }
    let path = this.loader_dialog_path.as_ref()?;
    let state = this.version_settings_modal.as_ref().filter(|draft| {
        &draft.version.path == path
            && draft.version.is_gdk()
            && page.selected().is_some_and(|entry| &entry.path == path)
    })?;
    let installed = state.levilamina_installation.loader_version.as_ref();
    // Loader installs are separate mutations; never discard unsaved instance settings.
    let dirty = state.config != page.version_config;
    let editable = !state.saving && !dirty;
    let can_install = editable
        && !state.levilamina_busy
        && !state.levilamina_loading
        && !state.levilamina_versions.is_empty()
        && !state.selected_levilamina_version.is_empty();
    let can_pick = editable
        && !state.levilamina_busy
        && !state.levilamina_loading
        && !state.levilamina_versions.is_empty();
    let choice = state
        .levilamina_versions
        .iter()
        .position(|version| version == &state.selected_levilamina_version)
        .unwrap_or(0);
    let select = owner.downgrade();
    let select_path = path.clone();
    let dropdown = Dropdown::new(
        "manage-levilamina-version",
        c,
        px(168.),
        if state.selected_levilamina_version.is_empty() {
            t!("ManagePage.levilamina.no_versions")
        } else {
            state.selected_levilamina_version.clone()
        },
        state
            .levilamina_versions
            .iter()
            .cloned()
            .map(DropdownOption::from)
            .collect(),
        choice,
        can_pick,
        move |index, _, cx| {
            let _ = select.update(cx, |this, cx| {
                if this.loader_dialog_path.as_ref() == Some(&select_path) {
                    this.select_levilamina_version(index, cx);
                }
            });
        },
    )
    .with_height(px(34.));

    let actions = c.system_actions();
    let install = owner.downgrade();
    let uninstall = owner.downgrade();
    let install_path = path.clone();
    let remove_path = path.clone();
    let direct = state.config.loader_mode == crate::core::version::settings::LoaderMode::PreLoader;
    let remove_enabled = editable && !state.levilamina_busy && !direct;
    let remove = div().when(installed.is_some(), |slot| {
        slot.child(
            command(&actions, "manage-levilamina-remove", false)
                .border_color(transparent_black())
                .text_color(c.danger)
                .tab_stop(remove_enabled)
                .opacity(if remove_enabled { 1. } else { 0.5 })
                .child(t!("ManagePage.levilamina.remove"))
                .when(remove_enabled, |button| {
                    button.on_click(move |event, _, cx| {
                        if event.standard_click() { confirm_remove(cx, uninstall.clone(), remove_path.clone()); }
                    })
                }),
        )
    });
    let primary = command(&actions, "manage-levilamina-install", true)
        .tab_stop(can_install)
        .opacity(if can_install { 1. } else { 0.5 })
        .child(if state.levilamina_busy {
            t!("ManagePage.levilamina.busy")
        } else {
            t!("InstanceSettings.install_or_update_loader")
        })
        .when(can_install, |button| {
            button.on_click(move |_, _, cx| {
                let _ = install.update(cx, |this, cx| {
                    if this.loader_dialog_path.as_ref() == Some(&install_path) {
                        this.install_levilamina(cx);
                    }
                });
            })
        });
    let dismiss_owner = owner.downgrade();
    let dismiss: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
        let _ = dismiss_owner.update(cx, |this, cx| {
            this.loader_dialog_path = None;
            cx.notify();
        });
    });
    let close = dismiss.clone();
    let installation = &state.levilamina_installation;
    let preloader = if state.levilamina_loading {
        t!("ManagePage.levilamina.checking")
    } else {
        installation
            .preloader_version
            .as_ref()
            .map(|version| SharedString::from(version.clone()))
            .unwrap_or_else(|| t!("ManagePage.levilamina.not_detected"))
    };
    let runtime = installed.map(|_| {
        if installation.has_runtime_data {
            t!("ManagePage.levilamina.runtime_ready")
        } else {
            t!("ManagePage.levilamina.runtime_missing")
        }
    });
    let note = state.levilamina_error.clone().or_else(|| {
        if dirty {
            return Some(t!("VersionSettingsModal.save_changes"));
        }
        if direct { return Some(t!("LoaderMode.before_remove")); }
        (!state.levilamina_loading && state.levilamina_versions.is_empty())
            .then(|| t!("ManagePage.levilamina.unsupported"))
    });
    let panel = dialog::container(c, px(472.))
        .child(dialog::title_bar(c, "LeviLamina", move |cx| close(cx)))
        .child(
            v_stack()
                .px(px(5.))
                .py(px(4.))
                .child(row(
                    c,
                    t!("InstanceSettings.loader_version"),
                    None,
                    dropdown,
                ))
                .child(div().mx(px(19.)).h(px(1.)).bg(c.border))
                .child(row(
                    c,
                    "PreLoader".into(),
                    runtime,
                    div()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .child(preloader),
                ))
                .when_some(note, |body, note| {
                    body.child(
                        div()
                            .px(px(19.))
                            .py(px(6.))
                            .text_size(px(12.))
                            .text_color(if state.levilamina_error.is_some() {
                                c.danger
                            } else {
                                c.text_secondary
                            })
                            .child(note),
                    )
                }),
        )
        .child(dialog::actions(c, remove, primary));
    Some(modal::dismissible_layer(
        panel,
        c.backdrop,
        dismiss,
        modal::DismissOptions::default(),
    ))
}

fn confirm_remove(cx: &mut App, view: WeakEntity<ManagePageView>, instance: SharedString) {
    use crate::ui::views::manage::dialogs::{ConfirmAction, ConfirmDialogState};
    let _ = view.update(cx, |this, cx| {
        let state = cx.global::<ManagePageState>();
        let Some(draft) = this.version_settings_modal.as_ref().filter(|draft| {
            draft.version.path == instance && !draft.saving && draft.config == state.version_config
        }) else { return; };
        this.confirm_dialog = Some(ConfirmDialogState {
            title: t!("InstanceSettings.remove_loader_confirm"),
            description: draft.version.display_name(),
            confirm_label: t!("ManagePage.levilamina.remove"),
            danger: true,
            pending: false,
            action: ConfirmAction::RemoveLeviLamina { instance },
        });
        cx.notify();
    });
}

impl ManagePageView {
    pub(in crate::ui::views::manage) fn load_levilamina_settings(
        &mut self,
        version: crate::ui::views::manage::state::ManagedVersionEntry,
        cx: &mut Context<Self>,
    ) {
        let target = version.path.clone();
        let game_directory = PathBuf::from(target.as_ref());
        let game_version = version.version.to_string();
        cx.spawn(async move |handle, cx| {
            let local = gpui_tokio::Tokio::spawn_result(cx, async move {
                crate::core::levilamina::inspect_installation(game_directory)
                    .await.map_err(anyhow::Error::msg)
            });
            let catalog = gpui_tokio::Tokio::spawn_result(cx, async move {
                crate::core::levilamina::support::database()
                    .await.map(|database| database.loader_versions(&game_version))
                    .map_err(anyhow::Error::msg)
            });
            // Installed metadata is local. Publish it before awaiting the remote
            // compatibility catalog so even an unreachable proxy does not
            // suppress the installed-state controls.
            let local_error = match local.await {
                Ok(installation) => {
                    let _ = handle.update(cx, |this, cx| {
                        if let Some(state) = this.version_settings_modal.as_mut()
                            .filter(|state| state.version.path == target && !state.levilamina_busy)
                        {
                            state.levilamina_installation = installation;
                            cx.notify();
                        }
                    });
                    None
                }
                Err(error) => Some(error.to_string()),
            };
            let remote = catalog.await;
            if let Err(error) = handle.update(cx, |this, cx| {
                if let Some(state) = this.version_settings_modal.as_mut()
                    .filter(|state| state.version.path == target)
                {
                    state.levilamina_loading = false;
                    match remote {
                        Ok(versions) => {
                            state.levilamina_versions =
                                versions.into_iter().map(SharedString::from).collect();
                            let installed_version = state.levilamina_installation.loader_version.as_deref();
                            state.selected_levilamina_version = state.levilamina_versions.iter()
                                .find(|version| installed_version == Some(version.as_ref()))
                                .cloned().or_else(|| state.levilamina_versions.first().cloned())
                                .unwrap_or_default();
                            state.levilamina_error = local_error.map(SharedString::from);
                        }
                        Err(error) => {
                            state.levilamina_versions.clear();
                            state.selected_levilamina_version = SharedString::default();
                            state.levilamina_error = Some(SharedString::from(local_error.unwrap_or_else(|| error.to_string())));
                        }
                    }
                    cx.notify();
                }
            }) {
                warn!(%error, "LeviLamina 状态加载目标已释放");
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn select_levilamina_version(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.version_settings_modal.as_mut()
            && let Some(version) = state.levilamina_versions.get(index)
        {
            state.selected_levilamina_version = version.clone();
            state.levilamina_error = None;
            cx.notify();
        }
    }

    pub(super) fn install_levilamina(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.version_settings_modal.as_mut() else {
            return;
        };
        if state.levilamina_busy
            || state.levilamina_loading
            || state.selected_levilamina_version.is_empty()
        {
            return;
        }
        state.levilamina_busy = true;
        state.levilamina_error = None;
        let instance = PathBuf::from(state.version.path.as_ref());
        let request = LeviLaminaInstallRequest::Loader {
            game_directory: instance.clone(),
            game_version: state.version.version.to_string(),
            loader_version: state.selected_levilamina_version.to_string(),
        };
        match crate::core::levilamina::start_install(request) {
            Ok(handle) => {
                let task_id = handle.task_id.to_string();
                self.loader_dialog_path = None;
                self.version_settings_modal = None;
                super::super::watch_levilamina_install_task(task_id, instance, cx);
                cx.notify();
            }
            Err(error) => {
                if let Some(state) = self.version_settings_modal.as_mut() {
                    state.levilamina_busy = false;
                    state.levilamina_error = Some(SharedString::from(error));
                }
                cx.notify();
            }
        }
    }

    pub(in crate::ui::views::manage) fn uninstall_levilamina(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.version_settings_modal.as_mut() else {
            return;
        };
        if state.config.loader_mode == crate::core::version::settings::LoaderMode::PreLoader
            || state.levilamina_busy || state.levilamina_installation.loader_version.is_none() {
            return;
        }
        state.levilamina_busy = true;
        state.levilamina_error = None;
        let game_directory = PathBuf::from(state.version.path.as_ref());
        let handle = crate::core::levilamina::start_uninstall(game_directory);
        self.consume_levilamina_operation(handle, cx);
    }

    fn consume_levilamina_operation(
        &mut self,
        handle: Result<crate::core::levilamina::LeviLaminaInstallHandle, String>,
        cx: &mut Context<Self>,
    ) {
        let mut updates = match handle {
            Ok(handle) => handle.updates,
            Err(error) => {
                if let Some(state) = self.version_settings_modal.as_mut() {
                    state.levilamina_busy = false;
                    state.levilamina_error = Some(SharedString::from(error));
                }
                cx.notify();
                return;
            }
        };
        let instance = self
            .version_settings_modal
            .as_ref()
            .map(|state| state.version.path.clone());
        cx.spawn(async move |handle, cx| {
            loop {
                let stage = updates.borrow_and_update().stage.clone();
                match stage {
                    LeviLaminaInstallStage::Completed { message } => {
                        if let Err(error) = handle.update(cx, |this, cx| {
                            let version = this
                                .version_settings_modal
                                .as_ref()
                                .filter(|state| instance.as_ref() == Some(&state.version.path))
                                .map(|state| state.version.clone());
                            if let Some(state) = this
                                .version_settings_modal
                                .as_mut()
                                .filter(|state| instance.as_ref() == Some(&state.version.path))
                            {
                                state.levilamina_busy = false;
                            }
                            if let Some(path) = instance.as_ref() {
                                let key =
                                    crate::ui::views::manage::snapshots::Key::Mods(path.clone());
                                let matches = |candidate: &_| candidate == &key;
                                crate::ui::views::manage::snapshots::invalidate_matching(matches);
                                this.reload_matching(matches, cx);
                            }
                            if let Some(path) = instance.as_ref() {
                                crate::core::version::catalog_events::notify_local_versions_changed(
                                    [PathBuf::from(path.as_ref())],
                                );
                            }
                            toast::success(cx, SharedString::from(message.to_string()));
                            if let Some(version) = version {
                                if let Some(state) = this.version_settings_modal.as_mut() {
                                    state.levilamina_loading = true;
                                }
                                this.load_levilamina_settings(version, cx);
                            }
                            cx.notify();
                        }) {
                            warn!(%error, "LeviLamina 完成状态目标已释放");
                        }
                        return Ok::<(), anyhow::Error>(());
                    }
                    LeviLaminaInstallStage::Failed { message } => {
                        if let Err(error) = handle.update(cx, |this, cx| {
                            if let Some(state) = this
                                .version_settings_modal
                                .as_mut()
                                .filter(|state| instance.as_ref() == Some(&state.version.path))
                            {
                                state.levilamina_busy = false;
                                state.levilamina_error =
                                    Some(SharedString::from(message.to_string()));
                            }
                            cx.notify();
                        }) {
                            warn!(%error, "LeviLamina 失败状态目标已释放");
                        }
                        return Ok(());
                    }
                    _ => {}
                }
                if updates.changed().await.is_err() {
                    return Ok(());
                }
            }
        })
        .detach();
    }
}
