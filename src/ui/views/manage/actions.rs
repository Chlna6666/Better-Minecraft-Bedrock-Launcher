use super::*;

impl ManagePageView {
    pub fn close_version_settings(&mut self, cx: &mut Context<Self>) {
        self.loader_dialog_path = None;
        self.version_settings_modal = None;
        if cx.global::<ManagePageState>().tab == ManageTab::VersionSettings {
            self.set_tab(ManageTab::Overview, cx);
        }
        cx.notify();
    }

    pub fn toggle_version_setting(
        &mut self,
        field: version_settings::VersionSettingsToggle,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.version_settings_modal.as_mut() else {
            return;
        };
        match field {
            version_settings::VersionSettingsToggle::DebugConsole => {
                state.config.enable_debug_console = !state.config.enable_debug_console;
            }
            version_settings::VersionSettingsToggle::EditorMode => {
                state.config.editor_mode = !state.config.editor_mode;
            }
            version_settings::VersionSettingsToggle::DisableModLoading => {
                state.config.disable_mod_loading = !state.config.disable_mod_loading;
            }
            version_settings::VersionSettingsToggle::EnableCosmetics => {
                state.config.enable_cosmetics = !state.config.enable_cosmetics;
            }
            version_settings::VersionSettingsToggle::LockMouseOnLaunch => {
                state.config.lock_mouse_on_launch = !state.config.lock_mouse_on_launch;
            }
            version_settings::VersionSettingsToggle::ShortcutSilentLaunch => {
                state.config.shortcut_silent_launch = !state.config.shortcut_silent_launch;
            }
            version_settings::VersionSettingsToggle::CustomCloudEnabled => {
                state.custom_cloud_enabled = !state.custom_cloud_enabled;
            }
            version_settings::VersionSettingsToggle::CustomCloudIsolate => {
                state.custom_cloud_isolate = !state.custom_cloud_isolate;
            }
        }
        cx.notify();
    }

    pub(super) fn set_game_data_location(
        &mut self,
        location: crate::core::minecraft::paths::GameDataLocation,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.version_settings_modal.as_mut() {
            (
                state.config.enable_redirection,
                state.config.game_data_directory,
            ) = location.into_redirection();
            cx.notify();
        }
    }

    pub fn set_version_hotkey(&mut self, hotkey: SharedString, cx: &mut Context<Self>) {
        if let Some(state) = self.version_settings_modal.as_mut() {
            state.config.unlock_mouse_hotkey = hotkey;
            cx.notify();
        }
    }

    pub fn open_reduce_pixels_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.version_settings_modal.as_ref() else {
            return;
        };
        let Some(input) = create_text_input(
            window,
            cx,
            t!("ManagePage.input_pixels").as_ref(),
            &state.config.reduce_pixels.to_string(),
        ) else {
            return;
        };
        self.value_prompt = Some(ValuePromptDialogState {
            title: t!("ManagePage.reduce_pixels"),
            description: t!("ManagePage.reduce_pixels_desc"),
            confirm_label: t!("common.apply"),
            input,
            target: ValuePromptTarget::VersionReducePixels,
            pending: false,
        });
        cx.notify();
    }

    pub fn save_version_settings(&mut self, cx: &mut Context<Self>) {
        let Some(modal_state) = self.version_settings_modal.as_mut() else {
            return;
        };
        if modal_state.saving {
            return;
        }
        modal_state.saving = true;
        let version = modal_state.version.clone();
        let config = modal_state.config.clone();
        let custom_cloud_enabled = modal_state.custom_cloud_enabled;
        let custom_cloud_isolate = modal_state.custom_cloud_isolate;
        let icon_source_path = modal_state.icon_source_path.clone();
        let previous = &cx.global::<ManagePageState>().version_config;
        #[cfg(any(windows, target_os = "linux"))]
        let check_bloader = version.is_gdk()
            && previous.loader_mode != crate::core::version::settings::LoaderMode::BLoader
            && config.loader_mode == crate::core::version::settings::LoaderMode::BLoader;
        let update_runtime = icon_source_path.is_some()
            || previous.enable_redirection != config.enable_redirection
            || previous.game_data_directory != config.game_data_directory;
        let _i18n = cx.global::<I18n>().clone();
        cx.spawn(async move |handle, cx| {
            let version_for_save = version.clone();
            let config_for_save = config.clone();
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                data::save_manage_version_config(&version_for_save, &config_for_save)
                    .await
                    .map_err(anyhow::Error::msg)?;
                crate::core::minecraft::cloud_saves::save_bloader_custom_cloud_flags(
                    std::path::Path::new(version_for_save.path.as_ref()),
                    custom_cloud_enabled,
                    custom_cloud_isolate,
                )
                .map_err(|error| anyhow::anyhow!("failed to save custom cloud flags: {error:?}"))?;
                let icon_result = if let Some(icon_source_path) = icon_source_path {
                    crate::core::version::icons::copy_version_icon(
                        std::path::Path::new(icon_source_path.as_ref()),
                        std::path::Path::new(version_for_save.path.as_ref()),
                    )
                    .await
                    .map(|path| Some(Arc::from(path.to_string_lossy().into_owned())))
                    .map_err(|error| anyhow::anyhow!("failed to save version icon: {error}"))
                } else {
                    Ok(None)
                };
                Ok::<_, anyhow::Error>(icon_result)
            })
            .await;
            let _ = handle.update(cx, |this, cx| {
                let same_dialog = this
                    .version_settings_modal
                    .as_ref()
                    .is_some_and(|modal| modal.version.path == version.path);
                if let Some(modal) = this.version_settings_modal.as_mut().filter(|_| same_dialog) {
                    modal.saving = false;
                }

                let result = result.and_then(|icon_result| {
                    if update_runtime {
                        crate::ui::hooks::local_versions::update_instance_settings(
                            version.path.as_ref(),
                            crate::ui::state::local_versions::SavedInstanceSettings {
                                enable_isolation: config.enable_redirection,
                                game_data_directory: config.game_data_directory.clone(),
                                icon: icon_result.as_ref().ok().and_then(Clone::clone),
                            },
                            cx,
                        );
                    }
                    this.save_config_snapshot(&version, config, cx);
                    icon_result.map(|_| ())
                });
                match result {
                    Ok(()) => {
                        #[cfg(any(windows, target_os = "linux"))]
                        if check_bloader {
                            crate::core::minecraft::launcher::bloader_checks::schedule_instance(
                                std::path::PathBuf::from(version.path.as_ref()), false,
                            );
                        }
                        toast::success(cx, t!("ManagePage.settings_saved"));
                        if same_dialog
                            && cx.global::<ManagePageState>().tab != ManageTab::VersionSettings
                        {
                            this.version_settings_modal = None;
                        }
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let localized_message =
                            t!("ManagePage.settings_save_failed", message = &message);
                        toast::error(cx, localized_message);
                    }
                }
                cx.notify();
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
    pub(super) fn refresh_versions(&mut self, cx: &mut Context<Self>) {
        self.invalidate_version_dependent_data(cx);
        ensure_loaded(VersionRefresh::Force, cx);
        let message = t!("ManagePage.refreshing_versions");
        toast::push(cx, message);
    }
    pub(super) fn ensure_version_settings_draft(&mut self, cx: &mut Context<Self>) {
        if self.version_settings_modal.is_some() {
            return;
        }
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        if state.version_config_loading || state.version_config_error.is_some() {
            return;
        }
        let supports_levilamina = version.is_gdk();
        self.version_settings_modal = Some(version_settings::VersionSettingsModalState {
            version: version.clone(),
            config: state.version_config.clone(),
            custom_cloud_enabled:
                crate::core::minecraft::cloud_saves::load_bloader_custom_cloud_flags(
                    std::path::Path::new(version.path.as_ref()),
                )
                .0,
            custom_cloud_isolate:
                crate::core::minecraft::cloud_saves::load_bloader_custom_cloud_flags(
                    std::path::Path::new(version.path.as_ref()),
                )
                .1,
            icon_source_path: None,
            saving: false,
            levilamina_loading: supports_levilamina,
            levilamina_busy: false,
            levilamina_error: None,
            levilamina_versions: Vec::new(),
            selected_levilamina_version: SharedString::from(""),
            levilamina_installation: crate::core::levilamina::LeviLaminaInstallation::default(),
        });
        cx.notify();
        if supports_levilamina {
            self.load_levilamina_settings(version, cx);
        }
    }

    pub fn select_version_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(icon_source_path) = pick_file_path(Some(window), "PNG Image", &["png"]) else {
            return;
        };
        let Some(modal_state) = self.version_settings_modal.as_mut() else {
            return;
        };
        modal_state.icon_source_path = Some(SharedString::from(icon_source_path));
        cx.notify();
    }

    pub(super) fn select_version(&mut self, folder: SharedString, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        if state.selected_folder.as_ref() == Some(&folder) {
            return;
        }
        let Some(entry) = state
            .versions
            .iter()
            .find(|version| version.folder == folder)
        else {
            return;
        };
        let path = entry.path.clone();
        cx.update_global(|state: &mut ManagePageState, _| state.select(&folder, &path));
        self.sync_data_requests(cx);
        cx.notify();
    }

    pub(super) fn set_tab(&mut self, tab: ManageTab, cx: &mut Context<Self>) {
        if !cx.update_global(|s: &mut ManagePageState, _| s.select_tab(tab)) {
            return;
        }
        self.asset_watch.clear();
        if tab != ManageTab::Screenshot {
            self.close_screenshot_details(cx);
        }
        if tab != ManageTab::VersionSettings {
            self.loader_dialog_path = None;
        }
        if tab != ManageTab::VersionSettings
            && self
                .version_settings_modal
                .as_ref()
                .is_some_and(|draft| !draft.saving)
        {
            self.version_settings_modal = None;
        }
        // The render preflight reads the most recent tab and requests its snapshot.
        // Do not make rapid pointer releases wait on work for superseded tabs.
        match tab {
            ManageTab::Mod
            | ManageTab::ResourcePack
            | ManageTab::SkinPack
            | ManageTab::Cape
            | ManageTab::Map => {
                self.asset_scroll_handle.set_offset(point(px(0.), px(0.)));
            }
            ManageTab::Screenshot => {
                self.screenshot_scroll_handle
                    .set_offset(point(px(0.), px(0.)));
            }
            ManageTab::Server => {
                self.server_scroll_handle.set_offset(point(px(0.), px(0.)));
            }
            ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => {
                self.statistics_scroll_handle
                    .set_offset(point(px(0.), px(0.)));
            }
        }
        cx.notify();
    }

    pub(super) fn open_selected_version_folder(&mut self, cx: &mut Context<Self>) {
        let path = cx
            .global::<ManagePageState>()
            .selected_folder
            .as_ref()
            .and_then(|folder| {
                cx.global::<ManagePageState>()
                    .versions
                    .iter()
                    .find(|version| version.folder.as_ref() == folder.as_ref())
                    .map(|version| version.path.clone())
            });
        let Some(path) = path else {
            return;
        };

        cx.spawn(async move |_handle, cx| {
            if let Err(error) = crate::utils::open_path::open(path.to_string()).await {
                let _ = cx.update(|cx| {
                    toast::error(cx, SharedString::from(error));
                });
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn request_delete_version(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        self.request_delete_for(version, cx);
    }

    pub(super) fn request_delete_for(
        &mut self,
        version: ManagedVersionEntry,
        cx: &mut Context<Self>,
    ) {
        let _i18n = cx.global::<I18n>().clone();
        let version_name = version.display_name().to_string();
        self.confirm_dialog = Some(ConfirmDialogState {
            title: t!("ManagePage.delete_version_title"),
            description: t!(
                "ManagePage.delete_version_confirm_named",
                name = &version_name
            ),
            confirm_label: t!("ManagePage.delete_version"),
            danger: true,
            pending: false,
            action: ConfirmAction::DeleteVersion { version },
        });
        cx.notify();
    }

    pub(super) fn launch_selected_version(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected() else {
            return;
        };
        version.clone().launch(None, cx);
    }

    pub(super) fn create_selected_version_shortcut(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected() else {
            return;
        };
        let folder = version.folder.clone();
        self.create_shortcut_for(&folder, cx);
    }

    pub(super) fn create_shortcut_for(&mut self, folder: &str, cx: &mut Context<Self>) {
        let _i18n = cx.global::<I18n>().clone();
        match crate::utils::shortcut::create_desktop_shortcut(folder, folder) {
            Ok(path) => {
                let message = t!(
                    "ManagePage.shortcut_created",
                    path = &path.display().to_string()
                );
                toast::success(cx, message);
            }
            Err(error) => {
                let message = t!("ManagePage.shortcut_failed", message = &error.to_string());
                toast::error(cx, message);
            }
        }
    }
    pub(super) fn open_path_background(&mut self, path: SharedString, cx: &mut Context<Self>) {
        cx.spawn(async move |_handle, cx| {
            if let Err(error) = crate::utils::open_path::open(path.to_string()).await {
                let _ = cx.update(|cx| {
                    toast::error(cx, SharedString::from(error));
                });
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}
