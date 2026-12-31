use super::*;
use crate::ui::components::{dialog, scroll::ScrollableElement};
use std::path::PathBuf;

#[derive(Clone)]
pub(super) enum ConfirmAction {
    DeleteVersion {
        version: ManagedVersionEntry,
    },
    DeleteAssets {
        version: ManagedVersionEntry,
        config: ManageVersionConfig,
        tab: ManageTab,
        pack_subtype: ManagePackSubtype,
        selected_gdk_user: Option<SharedString>,
        folder_names: Vec<String>,
        exact_paths: Vec<PathBuf>,
    },
    DeleteScreenshot {
        entry: ManageScreenshotEntry,
    },
    DeleteScreenshots {
        instance: SharedString,
        user: Option<SharedString>,
        entries: Vec<ManageScreenshotEntry>,
    },
    DeleteServer {
        version: ManagedVersionEntry,
        config: ManageVersionConfig,
        selected_gdk_user: Option<SharedString>,
        entry: ManageServerEntry,
    },
    RemoveLeviLamina {
        instance: SharedString,
    },
}

#[derive(Clone)]
pub(super) struct ConfirmDialogState {
    pub(super) title: SharedString,
    pub(super) description: SharedString,
    pub(super) confirm_label: SharedString,
    pub(super) danger: bool,
    pub(super) pending: bool,
    pub(super) action: ConfirmAction,
}

#[derive(Clone)]
pub(super) enum ValuePromptTarget {
    VersionReducePixels,
    RenameVersion {
        version: ManagedVersionEntry,
    },
    ModInjectDelay {
        version: ManagedVersionEntry,
        asset: ManageAssetEntry,
    },
    LevelDat(level_dat_editor::ValueFieldSpec),
}

#[derive(Clone)]
pub(super) struct ValuePromptDialogState {
    pub(super) title: SharedString,
    pub(super) description: SharedString,
    pub(super) confirm_label: SharedString,
    pub(super) input: Entity<InputState>,
    pub(super) target: ValuePromptTarget,
    pub(super) pending: bool,
}

#[derive(Clone)]
pub(super) enum ModTypeDialogTarget {
    ExistingAsset {
        asset: ManageAssetEntry,
    },
    ImportFile {
        path: PathBuf,
        display_name: SharedString,
        current: usize,
        total: usize,
    },
}

#[derive(Clone)]
pub(super) struct ModTypeDialogState {
    pub(super) version: ManagedVersionEntry,
    pub(super) target: ModTypeDialogTarget,
    pub(super) selected_mod_type: SharedString,
    pub(super) delay_input: Entity<InputState>,
    pub(super) pending: bool,
}

impl ManagePageView {
    pub(super) fn confirm_dialog_close(&mut self, cx: &mut Context<Self>) {
        self.confirm_dialog = None;
        cx.notify();
    }

    pub(super) fn save_confirm_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.confirm_dialog.as_mut() else {
            return;
        };
        if dialog.pending {
            return;
        }
        dialog.pending = true;
        let action = dialog.action.clone();

        match action {
            ConfirmAction::DeleteVersion { version } => {
                let folder = version.folder.to_string();
                let view_handle = cx.entity().downgrade();
                match start_delete_version_task(folder.clone()) {
                    Ok(task_id) => {
                        self.confirm_dialog = None;
                        let _i18n = cx.global::<I18n>().clone();
                        toast::push(cx, t!("ManagePage.deleting_version"));
                        watch_version_mutation_task(
                            task_id,
                            VersionMutationUiCompletion::Deleted,
                            version.path.clone(),
                            t!("ManagePage.version_deleted"),
                            view_handle,
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(dialog) = self.confirm_dialog.as_mut() {
                            dialog.pending = false;
                        }
                        toast::error(cx, SharedString::from(error));
                    }
                }
                cx.notify();
            }
            ConfirmAction::DeleteAssets {
                version,
                config,
                tab,
                pack_subtype,
                selected_gdk_user,
                folder_names,
                exact_paths,
            } => {
                let kind = snapshots::Kind::for_tab(tab, pack_subtype);
                let snapshot_key = if tab == ManageTab::Mod {
                    Some(snapshots::Key::Mods(version.path.clone()))
                } else {
                    self.last_assets_signature.clone().filter(|key| {
                        Some(key.kind()) == kind
                            || (kind == Some(snapshots::Kind::World)
                                && key.kind() == snapshots::Kind::WorldSizes)
                    })
                };
                match data::start_delete_assets_task(
                    &version,
                    &config,
                    tab,
                    pack_subtype,
                    selected_gdk_user.as_ref().map(SharedString::as_ref),
                    folder_names.clone(),
                    exact_paths,
                ) {
                    Ok((task_id, paths)) => {
                        self.confirm_dialog = None;
                        let _i18n = cx.global::<I18n>().clone();
                        watch_resource_mutation(
                            task_id,
                            t!("ManagePage.asset_deleted"),
                            ResourceChange::DeleteAssets {
                                kind,
                                key: snapshot_key,
                                folders: folder_names,
                                paths,
                            },
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(dialog) = self.confirm_dialog.as_mut() {
                            dialog.pending = false;
                        }
                        toast::error(cx, SharedString::from(error));
                    }
                }
                cx.notify();
            }
            ConfirmAction::DeleteScreenshot { entry } => {
                match data::start_delete_screenshot_task(&entry) {
                    Ok(task_id) => {
                        self.confirm_dialog = None;
                        let _i18n = cx.global::<I18n>().clone();
                        watch_resource_mutation(
                            task_id,
                            t!("ManagePage.screenshot_deleted"),
                            ResourceChange::DeleteScreenshot(entry.image_path),
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(dialog) = self.confirm_dialog.as_mut() {
                            dialog.pending = false;
                        }
                        toast::error(cx, SharedString::from(error));
                    }
                }
                cx.notify();
            }
            ConfirmAction::DeleteScreenshots {
                instance,
                user,
                entries,
            } => {
                let state = cx.global::<ManagePageState>();
                let same_scope = state.tab == ManageTab::Screenshot
                    && state.selected().is_some_and(|entry| entry.path == instance)
                    && state.selected_gdk_user == user;
                self.confirm_dialog = None;
                if same_scope {
                    cx.update_global(|state: &mut ManagePageState, _| {
                        state.selected_asset_keys.clear();
                        state.asset_selection_mode = false;
                    });
                    for entry in entries {
                        match data::start_delete_screenshot_task(&entry) {
                            Ok(task) => watch_resource_mutation(
                                task,
                                t!("ManagePage.screenshot_deleted"),
                                ResourceChange::DeleteScreenshot(entry.image_path),
                                cx,
                            ),
                            Err(error) => {
                                toast::error(cx, SharedString::from(error));
                            }
                        }
                    }
                }
                cx.notify();
            }
            ConfirmAction::DeleteServer {
                version,
                config,
                selected_gdk_user,
                entry,
            } => {
                let key = self.last_servers_signature.clone();
                match data::start_delete_server(
                    &version,
                    &config,
                    selected_gdk_user.as_ref().map(SharedString::as_ref),
                    &entry,
                ) {
                    Ok((task_id, path)) => {
                        self.confirm_dialog = None;
                        let _i18n = cx.global::<I18n>().clone();
                        watch_resource_mutation(
                            task_id,
                            t!("ManagePage.server_deleted"),
                            ResourceChange::Server { key, path },
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(dialog) = self.confirm_dialog.as_mut() {
                            dialog.pending = false;
                        }
                        toast::error(cx, SharedString::from(error));
                    }
                }
                cx.notify();
            }
            ConfirmAction::RemoveLeviLamina { instance } => {
                self.confirm_dialog = None;
                if self.version_settings_modal.as_ref().is_some_and(|draft| {
                    draft.version.path == instance
                        && !draft.saving
                        && draft.config == cx.global::<ManagePageState>().version_config
                }) {
                    self.uninstall_levilamina(cx);
                }
                cx.notify();
            }
        }
    }

    pub(super) fn open_rename_version_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        self.open_rename_for(version, window, cx);
    }

    fn open_rename_for(
        &mut self,
        version: ManagedVersionEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut input_state = InputState::new(window, cx);
            input_state.set_value(version.folder.clone(), window, cx);
            input_state
        });
        let _i18n = cx.global::<I18n>();
        self.value_prompt = Some(ValuePromptDialogState {
            title: t!("ManagePage.rename_title"),
            description: t!("ManagePage.rename_desc"),
            confirm_label: t!("common.confirm"),
            input,
            target: ValuePromptTarget::RenameVersion { version },
            pending: false,
        });
        cx.notify();
    }

    pub(super) fn close_value_prompt(&mut self, cx: &mut Context<Self>) {
        self.value_prompt = None;
        cx.notify();
    }

    pub(super) fn save_value_prompt(&mut self, cx: &mut Context<Self>) {
        let _i18n = cx.global::<I18n>().clone();
        let Some(prompt) = self.value_prompt.as_mut() else {
            return;
        };
        if prompt.pending {
            return;
        }
        let value = prompt.input.read(cx).value().to_string();

        match &prompt.target {
            ValuePromptTarget::VersionReducePixels => {
                let parsed = match value.trim().parse::<i32>() {
                    Ok(value) => value.max(0),
                    Err(error) => {
                        toast::error(
                            cx,
                            t!("ManagePage.invalid_input", message = &error.to_string()),
                        );
                        return;
                    }
                };
                if let Some(modal) = self.version_settings_modal.as_mut() {
                    modal.config.reduce_pixels = parsed;
                }
                self.value_prompt = None;
                cx.notify();
            }
            ValuePromptTarget::RenameVersion { version } => {
                let new_name = value.trim().to_string();
                let old_name = version.folder.to_string();
                if new_name == old_name {
                    self.value_prompt = None;
                    cx.notify();
                    return;
                }

                let view_handle = cx.entity().downgrade();
                match start_rename_version_task(old_name, new_name.clone()) {
                    Ok(task_id) => {
                        let instance = version.path.clone();
                        self.value_prompt = None;
                        watch_version_mutation_task(
                            task_id,
                            VersionMutationUiCompletion::Renamed {
                                new_name: new_name.clone(),
                            },
                            instance,
                            t!("ManagePage.rename_success"),
                            view_handle,
                            cx,
                        );
                    }
                    Err(error) => {
                        let msg = t!("ManagePage.rename_failed", message = &error);
                        toast::error(cx, msg);
                    }
                }
                cx.notify();
            }
            ValuePromptTarget::LevelDat(field) => {
                let Some(editor) = self.level_dat_editor.as_mut() else {
                    return;
                };
                match level_dat_editor::apply_value_text(&mut editor.document, *field, &value) {
                    Ok(()) => {
                        if let Err(error) = self.sync_level_dat_json_from_document(cx) {
                            toast::error(cx, SharedString::from(error));
                            return;
                        }
                        self.value_prompt = None;
                        cx.notify();
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error));
                    }
                }
            }
            ValuePromptTarget::ModInjectDelay { version, asset } => {
                let delay = match value.trim().parse::<u64>() {
                    Ok(value) => value,
                    Err(error) => {
                        toast::error(
                            cx,
                            t!("ManagePage.invalid_input", message = &error.to_string()),
                        );
                        return;
                    }
                };
                match crate::tasks::manage_service::start_set_mod_inject_delay(
                    version.folder.to_string(),
                    asset.folder_name.to_string(),
                    delay,
                ) {
                    Ok(task_id) => {
                        let change = ResourceChange::Mod {
                            key: snapshots::Key::Mods(version.path.clone()),
                            path: asset.open_path.clone(),
                        };
                        self.value_prompt = None;
                        watch_resource_mutation(
                            task_id,
                            t!("ManagePage.inject_delay_updated"),
                            change,
                            cx,
                        );
                        cx.notify();
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error));
                    }
                }
            }
        }
    }

    pub(super) fn close_mod_type_dialog(&mut self, cx: &mut Context<Self>) {
        let importing = self
            .mod_type_dialog
            .as_ref()
            .is_some_and(|dialog| matches!(&dialog.target, ModTypeDialogTarget::ImportFile { .. }));
        self.mod_type_dialog = None;
        if importing {
            self.pending_mod_import_dialogs.clear();
            self.pending_mod_import_items.clear();
        }
        cx.notify();
    }

    pub(super) fn save_mod_type_dialog(&mut self, cx: &mut Context<Self>) {
        let _i18n = cx.global::<I18n>().clone();
        let Some(dialog) = self.mod_type_dialog.as_ref() else {
            return;
        };
        if dialog.pending {
            return;
        }

        let version = dialog.version.clone();
        let target = dialog.target.clone();
        let mod_type = dialog.selected_mod_type.to_string();
        let is_hot_inject = mod_type == "hot-inject";
        let inject_delay_ms = if is_hot_inject {
            match dialog.delay_input.read(cx).value().trim().parse::<u64>() {
                Ok(value) => value,
                Err(error) => {
                    toast::error(
                        cx,
                        t!("ManagePage.invalid_input", message = &error.to_string()),
                    );
                    return;
                }
            }
        } else {
            0
        };

        match target {
            ModTypeDialogTarget::ExistingAsset { asset } => {
                match crate::tasks::manage_service::start_update_mod_settings(
                    version.folder.to_string(),
                    asset.folder_name.to_string(),
                    mod_type,
                    is_hot_inject.then_some(inject_delay_ms),
                ) {
                    Ok(task_id) => {
                        self.mod_type_dialog = None;
                        watch_resource_mutation(
                            task_id,
                            t!("ManagePage.mod_type_updated"),
                            ResourceChange::Mod {
                                key: snapshots::Key::Mods(version.path.clone()),
                                path: asset.open_path.clone(),
                            },
                            cx,
                        );
                        cx.notify();
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error));
                    }
                }
            }
            ModTypeDialogTarget::ImportFile { path, .. } => {
                self.pending_mod_import_items
                    .push(crate::core::native_mods::NativeModImportItem {
                        path,
                        mod_type,
                        inject_delay_ms,
                    });

                if let Some(next) = self.pending_mod_import_dialogs.pop_front() {
                    self.mod_type_dialog = Some(next);
                    cx.notify();
                    return;
                }

                self.mod_type_dialog = None;
                let items = std::mem::take(&mut self.pending_mod_import_items);
                start_mod_import(version, items, cx);
                cx.notify();
            }
        }
    }
}

pub(super) fn render_confirm_dialog(
    dialog: &ConfirmDialogState,
    colors: &ThemeColors,
    i18n: &I18n,
    view_handle: WeakEntity<ManagePageView>,
) -> AnyElement {
    let modal_dismiss_handle = modal::DismissHandle::new();
    let dismiss_handle = view_handle.clone();
    let dismiss = Rc::new(move |cx: &mut App| {
        let _ = dismiss_handle.update(cx, |this, cx| {
            if this
                .confirm_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.pending)
            {
                return;
            }
            this.confirm_dialog_close(cx);
        });
    });

    let confirm_view_handle = view_handle.clone();
    dialog::confirm_dialog(
        i18n,
        colors,
        dialog.title.clone(),
        dialog.description.clone(),
        dialog.confirm_label.clone(),
        dialog.danger,
        dialog.pending,
        modal_dismiss_handle,
        dismiss,
        move |_, _, cx| {
            let _ = confirm_view_handle.update(cx, |this, cx| {
                this.save_confirm_dialog(cx);
            });
        },
    )
}

fn mod_settings_row(
    colors: &ThemeColors,
    label: SharedString,
    control: impl IntoElement,
    separated: bool,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(12.))
        .min_h(px(if separated { 59. } else { 58. }))
        .when(separated, |row| {
            row.border_t_1().border_color(colors.border)
        })
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).child(label))
        .child(control)
}

fn fixed_mod_loading_label(asset: &ManageAssetEntry) -> SharedString {
    if asset.folder_name.starts_with("levilamina:") {
        SharedString::from("LeviLamina")
    } else {
        match asset.mod_type.as_deref() {
            Some("mod-preload") => t!("AssetManager.mod_type_mod_preload"),
            Some("hot-native") => t!("AssetManager.mod_type_hot_native"),
            Some("hot-inject") => t!("AssetManager.mod_type_hot_inject"),
            _ => t!("AssetManager.mod_type_mod_native"),
        }
    }
}

pub(super) fn render_value_prompt(
    dialog: &ValuePromptDialogState,
    colors: &ThemeColors,
    i18n: &I18n,
    view_handle: WeakEntity<ManagePageView>,
    body_inset: Pixels,
) -> AnyElement {
    let modal_dismiss_handle = modal::DismissHandle::new();
    let dismiss_handle = view_handle.clone();
    let dismiss = Rc::new(move |cx: &mut App| {
        let _ = dismiss_handle.update(cx, |this, cx| {
            if this
                .value_prompt
                .as_ref()
                .is_some_and(|dialog| dialog.pending)
            {
                return;
            }
            this.close_value_prompt(cx);
        });
    });

    if matches!(dialog.target, ValuePromptTarget::RenameVersion { .. }) {
        let colors = &colors.system_actions();
        let close = modal_dismiss_handle.clone();
        let pending = dialog.pending;
        let panel = dialog::container(colors, px(472.))
            .child(dialog::title_bar(colors, dialog.title.clone(), move |cx| {
                if !pending {
                    close.dismiss(cx);
                }
            }))
            .child(
                div()
                    .px(body_inset)
                    .pt(px(4.))
                    .pb(px(17.))
                    .child(Input::new(&dialog.input).neutral_shell().w_full()),
            )
            .child(dialog::actions(
                colors,
                Empty,
                primary_button(
                    colors,
                    "rename-instance-save",
                    if pending {
                        t!("common.saving")
                    } else {
                        t!("common.save")
                    },
                )
                .min_w(px(76.))
                .h(px(34.))
                .tab_stop(!pending)
                .opacity(if pending { 0.55 } else { 1. })
                .on_click(move |_, _, cx| {
                    if !pending {
                        let _ = view_handle.update(cx, |this, cx| this.save_value_prompt(cx));
                    }
                }),
            ));
        return modal::dismissible_layer(
            panel,
            colors.backdrop,
            dismiss,
            modal::DismissOptions::default().with_handle(modal_dismiss_handle),
        );
    }

    if let ValuePromptTarget::ModInjectDelay { asset, .. } = &dialog.target {
        let close = modal_dismiss_handle.clone();
        let save = view_handle.clone();
        let pending = dialog.pending;
        let compact = body_inset == px(16.);
        let actions = colors.system_actions();
        let delay = Input::new(&dialog.input)
            .neutral_shell()
            .w(px(210.))
            .max_w(relative(0.56));
        let footer = dialog::actions(
            colors,
            Empty,
            primary_button(
                &actions,
                "mod-delay-save",
                if pending {
                    t!("common.saving")
                } else {
                    t!("Import.done")
                },
            )
            .min_w(px(76.))
            .h(px(34.))
            .tab_stop(!pending)
            .opacity(if pending { 0.65 } else { 1. })
            .when(!pending, |button| {
                button.on_click(move |_, _, cx| {
                    let _ = save.update(cx, |this, cx| this.save_value_prompt(cx));
                })
            }),
        )
        .when(compact, |row| row.py(px(12.)).min_h(px(59.)));
        let content = dialog::container(colors, px(472.))
            .child(
                dialog::title_bar(colors, asset.display_name.clone(), move |cx| {
                    close.dismiss(cx)
                })
                .when(compact, |head| head.h(px(61.))),
            )
            .child(
                v_stack()
                    .px(body_inset)
                    .pt(px(6.))
                    .pb(px(18.))
                    .child(mod_settings_row(
                        colors,
                        t!("ManagePage.mod_loading_method"),
                        div()
                            .max_w(relative(0.56))
                            .text_size(px(13.))
                            .text_color(colors.text_secondary)
                            .truncate()
                            .child(fixed_mod_loading_label(asset)),
                        false,
                    ))
                    .child(mod_settings_row(
                        colors,
                        format!("{} (ms)", t!("ManagePage.inject_delay")).into(),
                        delay,
                        true,
                    )),
            )
            .child(footer);
        return modal::dismissible_layer(
            content,
            colors.backdrop,
            dismiss,
            modal::DismissOptions::default().with_handle(modal_dismiss_handle),
        )
        .into_any_element();
    }

    let save_view_handle = view_handle.clone();
    dialog::prompt_dialog(
        i18n,
        colors,
        dialog.title.clone(),
        dialog.description.clone(),
        Input::new(&dialog.input)
            .with_size(InputSize::Medium)
            .w_full(),
        dialog.confirm_label.clone(),
        dialog.pending,
        modal_dismiss_handle,
        dismiss,
        move |_, _, cx| {
            let _ = save_view_handle.update(cx, |this, cx| {
                this.save_value_prompt(cx);
            });
        },
    )
}
pub(super) fn render_mod_type_dialog(
    dialog: &ModTypeDialogState,
    colors: &ThemeColors,
    _i18n: &I18n,
    view_handle: WeakEntity<ManagePageView>,
    body_inset: Pixels,
) -> AnyElement {
    let (title, display_name, progress, import_mode) = match &dialog.target {
        ModTypeDialogTarget::ExistingAsset { asset } => (
            t!("ManagePage.mod_settings"),
            asset.display_name.clone(),
            None,
            false,
        ),
        ModTypeDialogTarget::ImportFile {
            display_name,
            current,
            total,
            ..
        } => (
            t!("Manage.mod_import_settings_title"),
            display_name.clone(),
            Some(t!(
                "Manage.mod_import_progress",
                current = &current.to_string(),
                total = &total.to_string()
            )),
            true,
        ),
    };
    let confirm_label = match &dialog.target {
        ModTypeDialogTarget::ImportFile { current, total, .. } if current < total => {
            t!("Manage.mod_import_continue")
        }
        ModTypeDialogTarget::ImportFile { .. } => t!("Manage.mod_import_start"),
        ModTypeDialogTarget::ExistingAsset { .. } => t!("ManagePage.save_mod_settings"),
    };

    let options = vec![
        (
            SharedString::from("mod-native"),
            DropdownOption::from(t!("AssetManager.mod_type_mod_native")),
        ),
        (
            SharedString::from("mod-preload"),
            DropdownOption::from(t!("AssetManager.mod_type_mod_preload")),
        ),
        (
            SharedString::from("hot-native"),
            DropdownOption::from(t!("AssetManager.mod_type_hot_native")),
        ),
        (
            SharedString::from("hot-inject"),
            DropdownOption::from(t!("AssetManager.mod_type_hot_inject")),
        ),
    ];
    let selected_index = options
        .iter()
        .position(|(value, _)| *value == dialog.selected_mod_type)
        .unwrap_or(0);
    let label = options
        .get(selected_index)
        .map(|(_, option)| option.label.clone())
        .unwrap_or_else(|| t!("AssetManager.mod_type_mod_native"));

    let dropdown = Dropdown::new(
        SharedString::from("manage-mod-type-dropdown"),
        colors,
        px(240.),
        label,
        options
            .iter()
            .map(|(_, option)| option.clone())
            .collect::<Vec<_>>(),
        selected_index,
        !dialog.pending,
        {
            let values = options
                .iter()
                .map(|(value, _)| value.clone())
                .collect::<Vec<_>>();
            let view_handle = view_handle.clone();
            move |index, _window, cx| {
                let selected = values
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| SharedString::from("mod-native"));
                let _ = view_handle.update(cx, |this, cx| {
                    this.set_mod_type_selection(selected, cx);
                });
            }
        },
    );

    let modal_dismiss_handle = modal::DismissHandle::new();
    let dismiss_handle = view_handle.clone();
    let dismiss = Rc::new(move |cx: &mut App| {
        let _ = dismiss_handle.update(cx, |this, cx| {
            if this
                .mod_type_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.pending)
            {
                return;
            }
            this.close_mod_type_dialog(cx);
        });
    });

    let cancel_dismiss = modal_dismiss_handle.clone();
    let save_view_handle = view_handle.clone();

    if !import_mode {
        let close = modal_dismiss_handle.clone();
        let actions = colors.system_actions();
        let compact = body_inset == px(16.);
        let delay = if dialog.selected_mod_type.as_ref() == "hot-inject" {
            Input::new(&dialog.delay_input)
                .neutral_shell()
                .w(px(210.))
                .max_w(relative(0.56))
                .into_any_element()
        } else {
            div()
                .w(px(210.))
                .max_w(relative(0.56))
                .h(px(38.))
                .rounded(px(10.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.canvas_field)
                .px(px(11.))
                .flex()
                .items_center()
                .text_color(colors.text_muted)
                .child("—")
                .into_any_element()
        };
        let footer = dialog::actions(
            colors,
            Empty,
            primary_button(
                &actions,
                "manage-mod-type-save",
                if dialog.pending {
                    t!("common.saving")
                } else {
                    t!("Import.done")
                },
            )
            .min_w(px(76.))
            .h(px(34.))
            .tab_stop(!dialog.pending)
            .when(!dialog.pending, |button| {
                button.on_click(move |_, _, cx| {
                    let _ = save_view_handle.update(cx, |this, cx| this.save_mod_type_dialog(cx));
                })
            }),
        )
        .when(compact, |footer| footer.py(px(12.)).min_h(px(59.)));
        let content = dialog::container(colors, px(472.))
            .child(
                dialog::title_bar(colors, display_name, move |cx| close.dismiss(cx))
                    .when(compact, |head| head.h(px(61.))),
            )
            .child(
                v_stack()
                    .px(body_inset)
                    .pt(px(6.))
                    .pb(px(18.))
                    .child(mod_settings_row(
                        colors,
                        t!("ManagePage.mod_loading_method"),
                        dropdown.fit_trigger_label().with_height(px(38.)),
                        false,
                    ))
                    .child(mod_settings_row(
                        colors,
                        format!("{} (ms)", t!("ManagePage.inject_delay")).into(),
                        delay,
                        true,
                    )),
            )
            .child(footer);
        return modal::dismissible_layer(
            content,
            colors.backdrop,
            dismiss,
            modal::DismissOptions::default().with_handle(modal_dismiss_handle),
        )
        .into_any_element();
    }

    let field_label = |label: SharedString| {
        div()
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_primary)
            .child(label)
    };
    let content =
        dialog::container(colors, px(488.))
            .child(dialog::header(colors, title, None::<SharedString>).pb(px(12.)))
            .child(
                v_stack()
                    .id("manage-mod-settings-body")
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .px(px(22.))
                    .pb(px(20.))
                    .gap(px(14.))
                    .child(
                        h_stack()
                            .min_w(px(0.))
                            .items_center()
                            .gap(px(9.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(colors.surface)
                            .child(div().flex_none().child(
                                crate::ui::components::icon::themed_icon(
                                    lucide_gpui::icon!(layers),
                                    16.,
                                    colors.text_secondary,
                                ),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(display_name),
                            )
                            .when_some(progress, |row, step| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(colors.text_secondary)
                                        .child(step),
                                )
                            }),
                    )
                    .child(
                        v_stack()
                            .gap(px(6.))
                            .child(field_label(t!("ManagePage.injection_method")))
                            .child(dropdown),
                    )
                    .when(dialog.selected_mod_type.as_ref() == "hot-inject", |body| {
                        body.child(
                            v_stack()
                                .gap(px(6.))
                                .child(field_label(t!("ManagePage.inject_delay")))
                                .child(
                                    Input::new(&dialog.delay_input)
                                        .with_size(InputSize::Medium)
                                        .w_full(),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(colors.text_muted)
                                        .child(t!("ManagePage.inject_delay_hint")),
                                ),
                        )
                    })
                    .when(import_mode, |body| {
                        body.child(
                            div()
                                .text_size(px(12.))
                                .text_color(colors.text_secondary)
                                .child(t!("Manage.mod_import_batch_hint")),
                        )
                    }),
            )
            .child(dialog::actions(
                colors,
                ghost_button(colors, "manage-mod-type-cancel", t!("common.cancel")).on_click(
                    move |_, _, cx| {
                        cancel_dismiss.dismiss(cx);
                    },
                ),
                primary_button(
                    colors,
                    "manage-mod-type-save",
                    if dialog.pending {
                        t!("common.saving")
                    } else {
                        confirm_label
                    },
                )
                .opacity(if dialog.pending { 0.72 } else { 1.0 })
                .on_click(move |_, _, cx| {
                    let _ = save_view_handle.update(cx, |this, cx| {
                        this.save_mod_type_dialog(cx);
                    });
                }),
            ));

    modal::dismissible_layer(
        content,
        colors.backdrop,
        dismiss,
        modal::DismissOptions::default().with_handle(modal_dismiss_handle),
    )
    .into_any_element()
}

#[derive(Clone)]
pub(super) enum InstanceMenu {
    Actions(SharedString),
    Locations(locations::Sheet),
    Add,
}

fn instance_locations(
    sheet: &locations::Sheet,
    c: &ThemeColors,
    view: &Entity<ManagePageView>,
    cx: &App,
) -> AnyElement {
    use crate::ui::components::{
        button::{secondary_button, selectable},
        icon::themed_icon,
    };

    let handle = modal::DismissHandle::new();
    let close = handle.clone();
    let weak = view.downgrade();
    let path = &sheet.path;
    let title = cx
        .global::<ManagePageState>()
        .versions
        .iter()
        .find(|entry| entry.path == *path)
        .map(ManagedVersionEntry::display_name)
        .unwrap_or_else(|| t!("Library.path"));
    let path_label = if path.chars().count() > 49 {
        let mut parts = path.rsplitn(3, ['/', '\\']);
        match (parts.next(), parts.next(), parts.next()) {
            (Some(leaf), Some(parent), Some(_)) => {
                let sep = if path.contains('\\') { '\\' } else { '/' };
                SharedString::from(format!("…{sep}{parent}{sep}{leaf}"))
            }
            _ => path.clone(),
        }
    } else {
        path.clone()
    };
    let reveal_path = path.clone();
    let reveal_owner = weak.clone();
    let summary = h_stack()
        .flex_none()
        .px(px(24.))
        .pb(px(14.))
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_none()
                .size(px(40.))
                .rounded(px(10.))
                .bg(c.accent_wash)
                .flex()
                .items_center()
                .justify_center()
                .child(themed_icon(lucide_gpui::icon!(folder), 19., c.accent_text)),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(path_label),
                ),
        )
        .child(
            secondary_button(c, "instance-location-reveal", t!("Library.open"))
                .flex_none()
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        cx.stop_propagation();
                        let _ = reveal_owner.update(cx, |view, cx| {
                            if let Some(entry) = cx
                                .global::<ManagePageState>()
                                .versions
                                .iter()
                                .find(|entry| entry.path == reveal_path)
                            {
                                view.open_location(
                                    std::path::Path::new(entry.path.as_ref()).to_owned(),
                                    cx,
                                );
                            }
                            view.instance_menu = None;
                            cx.notify();
                        });
                    }
                }),
        );

    let mut list = v_stack()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(c.border)
        .overflow_hidden();
    for row in sheet.rows() {
        let enabled = row.path.is_some();
        let id = SharedString::from(format!("instance-location-{}-{}", row.key, row.index));
        let base = if enabled {
            selectable(c, id.clone())
        } else {
            div().id(id.clone())
        };
        let row_view = base
            .debug_selector(|| id.to_string())
            .w_full()
            .h(px(43.))
            .flex_none()
            .px(px(12.))
            .when(!row.first, |row| row.border_t_1().border_color(c.border))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(themed_icon(row.glyph, 16., c.text_secondary).flex_none())
            .child(
                v_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .child(row.label),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(c.text_secondary)
                            .child(row.detail),
                    ),
            )
            .tab_stop(enabled)
            .when(!enabled, |row| row.opacity(0.60))
            .when_some(row.path, |row, path| {
                let owner = weak.clone();
                row.child(
                    themed_icon(lucide_gpui::icon!(chevron_right), 14., c.text_muted).flex_none(),
                )
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        cx.stop_propagation();
                        let _ = owner.update(cx, |this, cx| this.open_location(path.clone(), cx));
                    }
                })
            });
        list =
            list.child(crate::ui::components::tooltip::Tooltip::new(row.tooltip).attach(row_view));
    }
    let copy_path = path.to_string();
    let panel = dialog::container(c, px(488.))
        .child(dialog::title_bar(
            c,
            t!("Library.file_locations"),
            move |cx| close.dismiss(cx),
        ))
        .child(summary)
        .child(
            div()
                .id("instance-location-scroll")
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .child(
                    v_stack().px(px(24.)).pb(px(18.)).child(
                        v_stack()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c.text_secondary)
                                    .child(t!("Library.open_in_file_manager")),
                            )
                            .child(list),
                    ),
                ),
        )
        .child(
            h_stack()
                .px(px(22.))
                .py(px(15.))
                .min_h(px(64.))
                .flex_none()
                .items_center()
                .justify_end()
                .border_t_1()
                .border_color(c.border)
                .child(
                    secondary_button(
                        c,
                        "instance-location-copy",
                        t!("Library.location_copy_path"),
                    )
                    .on_click(move |event, _, cx| {
                        if event.standard_click() {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                            crate::ui::components::toast::success(
                                cx,
                                t!("Library.location_copied"),
                            );
                        }
                    }),
                ),
        );
    modal::dismissible_layer(
        panel,
        c.bg,
        Rc::new(move |cx| {
            let _ = weak.update(cx, |view, cx| {
                view.instance_menu = None;
                cx.notify();
            });
        }),
        modal::DismissOptions::default().with_handle(handle),
    )
}

fn instance_menu(
    menu: InstanceMenu,
    c: &ThemeColors,
    view: &Entity<ManagePageView>,
    cx: &App,
) -> AnyElement {
    use crate::ui::components::{button::selectable, icon::themed_icon};
    let handle = modal::DismissHandle::new();
    let dismiss = handle.clone();
    let weak = view.downgrade();
    let path = match &menu {
        InstanceMenu::Actions(path) => Some(path.clone()),
        InstanceMenu::Locations(sheet) => Some(sheet.path.clone()),
        InstanceMenu::Add => None,
    };
    let item = |id: &'static str,
                label: SharedString,
                glyph: &'static str,
                danger: bool,
                run: fn(
        &mut ManagePageView,
        Option<ManagedVersionEntry>,
        &mut Window,
        &mut Context<ManagePageView>,
    )| {
        let view = weak.clone();
        let path = path.clone();
        let ink = if danger { c.danger } else { c.text_primary };
        selectable(c, id)
            .w_full()
            .h(px(42.))
            .flex_none()
            .rounded(px(9.))
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(11.))
            .text_size(px(13.))
            .text_color(ink)
            .child(themed_icon(glyph, 17., ink))
            .child(label)
            .on_click(move |event, window, cx| {
                if event.standard_click() {
                    cx.stop_propagation();
                    let _ = view.update(cx, |this, cx| {
                        this.instance_menu = None;
                        let target = path.as_ref().and_then(|path| {
                            cx.global::<ManagePageState>()
                                .versions
                                .iter()
                                .find(|instance| instance.path == *path)
                                .cloned()
                        });
                        if path.is_none() || target.is_some() {
                            run(this, target, window, cx);
                        }
                        cx.notify();
                    });
                }
            })
    };
    let mut rows = v_stack().gap(px(1.)).px(px(24.)).pb(px(20.));
    let title = match menu {
        InstanceMenu::Locations(sheet) => return instance_locations(&sheet, c, view, cx),
        InstanceMenu::Add => {
            rows = rows
                .child(item(
                    "instance-menu-install",
                    t!("Library.install"),
                    lucide_gpui::icon!(plus),
                    false,
                    |_, _, w, cx| {
                        crate::ui::navigation::set_route(cx, AppRoute::Download);
                        crate::ui::views::download::select_tab(
                            crate::ui::views::download::state::DownloadTab::Game,
                            w,
                            cx,
                        );
                    },
                ))
                .child(item(
                    "instance-menu-import",
                    t!("Library.import"),
                    lucide_gpui::icon!(upload),
                    false,
                    |v, _, w, cx| v.import_version_package(w, cx),
                ))
                .child(item(
                    "instance-menu-refresh",
                    t!("common.refresh"),
                    lucide_gpui::icon!(refresh_cw),
                    false,
                    |v, _, _, cx| v.refresh_versions(cx),
                ));
            t!("Dock.add")
        }
        InstanceMenu::Actions(path) => {
            rows = rows
                .child(item(
                    "instance-menu-rename",
                    t!("Library.rename"),
                    lucide_gpui::icon!(pencil),
                    false,
                    |v, target, w, cx| {
                        if let Some(entry) = target {
                            v.open_rename_for(entry, w, cx);
                        }
                    },
                ))
                .child(item(
                    "instance-menu-image",
                    t!("TopNav.edit_icon"),
                    lucide_gpui::icon!(image),
                    false,
                    |_, target, _, cx| {
                        if let Some(entry) = target {
                            crate::ui::main_window::show_instance_icon_for(entry.path, cx);
                        }
                    },
                ))
                .child(item(
                    "instance-menu-cover",
                    t!("Library.cover_choose"),
                    lucide_gpui::icon!(image),
                    false,
                    |_, target, _, cx| {
                        if let Some(entry) = target {
                            crate::ui::main_window::show_instance_cover_for(entry.path, cx);
                        }
                    },
                ))
                .child(item(
                    "instance-menu-folder",
                    t!("Library.file_locations"),
                    lucide_gpui::icon!(folder_open),
                    false,
                    |v, target, _, cx| {
                        if let Some(entry) = target {
                            v.show_locations(&entry.path, cx);
                        }
                    },
                ))
                .child(item(
                    "instance-menu-shortcut",
                    t!("Library.shortcut"),
                    lucide_gpui::icon!(external_link),
                    false,
                    |v, target, _, cx| {
                        if let Some(entry) = target {
                            v.create_shortcut_for(&entry.folder, cx);
                        }
                    },
                ));
            if view.read(cx).level_dat_editor.is_some() {
                rows = rows.child(item(
                    "instance-menu-editor",
                    t!("Library.resume"),
                    lucide_gpui::icon!(file_text),
                    false,
                    |v, _, _, cx| v.resume_level_dat_editor(cx),
                ));
            }
            rows = rows.child(item(
                "instance-menu-remove",
                t!("Library.remove"),
                lucide_gpui::icon!(trash_2),
                true,
                |v, target, _, cx| {
                    if let Some(entry) = target {
                        v.request_delete_for(entry, cx);
                    }
                },
            ));
            cx.global::<ManagePageState>()
                .versions
                .iter()
                .find(|entry| entry.path == path)
                .map(|entry| entry.display_name())
                .unwrap_or_else(|| t!("Library.actions"))
        }
    };
    let panel = dialog::container(c, px(472.))
        .child(dialog::title_bar(c, title, move |cx| dismiss.dismiss(cx)))
        .child(div().min_h(px(0.)).overflow_y_scrollbar().child(rows));
    modal::dismissible_layer(
        panel,
        c.bg,
        Rc::new(move |cx| {
            let _ = weak.update(cx, |view, cx| {
                view.instance_menu = None;
                cx.notify();
            });
        }),
        modal::DismissOptions::default().with_handle(handle),
    )
}

pub fn render_manage_overlay(
    colors: &ThemeColors,
    i18n: &I18n,
    view: &Entity<ManagePageView>,
    viewport: Size<Pixels>,
    cx: &App,
) -> Option<AnyElement> {
    let body_inset = px(if viewport.width <= px(760.) { 16. } else { 24. });
    if let Some(editor) = &view.read(cx).options_editor {
        return Some(modal::layer(editor.clone(), colors.backdrop));
    }
    if let Some(prompt) = view.read(cx).world_account.as_ref() {
        return Some(world_account::render(
            prompt,
            colors,
            view.downgrade(),
            viewport,
            cx,
        ));
    }
    if let Some(draft) = view.read(cx).transfer_dialog.as_ref() {
        return Some(transfer::render(draft, colors, i18n, view.downgrade()));
    }
    if let Some(confirm) = &view.read(cx).confirm_dialog
        && matches!(&confirm.action, ConfirmAction::RemoveLeviLamina { .. })
    {
        return Some(render_confirm_dialog(
            confirm,
            colors,
            i18n,
            view.downgrade(),
        ));
    }
    if let Some(loader) = super::version_settings::render_loader_dialog(colors, view, cx) {
        return Some(loader);
    }
    if let Some(details) = &view.read(cx).pack_details
        && let Some(modal) = assets_tab::pack_list::render_details(colors, details, view, cx)
    {
        return Some(modal);
    }
    if let Some(menu) = view.read(cx).instance_menu.clone() {
        return Some(instance_menu(menu, colors, view, cx));
    }
    if cx.global::<ManagePageState>().tab == ManageTab::Screenshot
        && let Some(details) = view.read(cx).screenshot_details.clone()
    {
        return Some(screenshots_tab::render_screenshot_details(&details, colors, view.downgrade(), cx));
    }
    if let Some((title, preview, handle)) = view.read(cx).appearance_preview.clone() {
        let close = handle.clone();
        let owner = view.downgrade();
        let wide = viewport.width >= px(800.);
        let body = dialog::container(colors, px(if wide { 824. } else { 560. }))
            // The preview is informational. Keep a single close target in the
            // header, with Esc supplied by the shared modal layer.
            .occlude()
            .max_h(viewport.height * 0.90)
            .child(dialog::title_bar_with_pointer(
                colors,
                title,
                true,
                move |cx| close.dismiss(cx),
            ))
            .child(
                div()
                    .id("appearance-preview-scroll")
                    .min_h(px(0.))
                    .flex_shrink()
                    .overflow_y_scrollbar()
                    .px(px(if wide { 24. } else { 16. }))
                    .pt(px(4.))
                    .pb(px(24.))
                    .child(preview),
            );
        return Some(modal::dismissible_layer(
            body,
            colors.backdrop,
            Rc::new(move |cx| {
                let _ = owner.update(cx, |view, cx| {
                    view.appearance_preview = None;
                    view.appearance_source = None;
                    cx.notify();
                });
            }),
            modal::DismissOptions::default().with_handle(handle),
        ));
    }
    let (confirm_dialog, value_prompt, mod_type_dialog, server_editor_dialog, mod_updates_dialog) =
        view.read_with(cx, |this, cx| {
            (
                this.confirm_dialog.clone(),
                this.value_prompt.clone(),
                this.mod_type_dialog.clone(),
                this.server_editor_dialog.clone(),
                this.mod_updates_dialog
                    .as_ref()
                    .and_then(|path| cx.global::<mod_updates::UpdateChecks>().get(path))
                    .cloned(),
            )
        });

    if confirm_dialog.is_none()
        && value_prompt.is_none()
        && mod_type_dialog.is_none()
        && server_editor_dialog.is_none()
        && mod_updates_dialog.is_none()
    {
        return None;
    }

    let view_handle = view.downgrade();
    let mut root = div().absolute().inset_0();

    if let Some(dialog) = confirm_dialog.as_ref() {
        root = root.child(render_confirm_dialog(
            dialog,
            colors,
            i18n,
            view_handle.clone(),
        ));
    }
    if let Some(dialog) = value_prompt.as_ref() {
        root = root.child(render_value_prompt(
            dialog,
            colors,
            i18n,
            view_handle.clone(),
            body_inset,
        ));
    }
    if let Some(dialog) = mod_type_dialog.as_ref() {
        root = root.child(render_mod_type_dialog(
            dialog,
            colors,
            i18n,
            view_handle.clone(),
            body_inset,
        ));
    }
    if let Some(dialog) = server_editor_dialog.as_ref() {
        root = root.child(render_server_editor_dialog(
            dialog,
            colors,
            i18n,
            view_handle.clone(),
            body_inset,
        ));
    }
    if let Some(dialog) = mod_updates_dialog.as_ref() {
        root = root.child(mod_updates::render(dialog, colors, view_handle));
    }

    Some(root.into_any_element())
}
