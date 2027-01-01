use super::*;
use crate::ui::state::local_versions::LocalVersionsState;
use crate::ui::views::download::state::{DownloadPageState, DownloadTab};
use crate::ui::views::settings::state::{SettingsPageState, SettingsTab};
use std::hash::{Hash, Hasher};

pub(super) fn settings_visible(state: &SettingsPageState) -> bool {
    state.preview_dialog_open()
        || state.font_restart_confirm_open
        || (state.tab == SettingsTab::Plugins
            && (state.plugin_list_actions_open || state.plugin_uninstall_confirmation.is_some()))
        || (state.tab == SettingsTab::Customization
            && (state.background_dialog_open || state.theme_color_picker_popup_open))
        || (matches!(state.tab, SettingsTab::Game | SettingsTab::Storage)
            && state.directory_editor.is_some())
        || (state.tab == SettingsTab::Storage
            && (state.storage_directories_open || state.storage_cleanup_confirmation.is_some()))
        || (state.tab == SettingsTab::Launcher
            && (state.launcher_connectivity_open || state.launcher_panel.is_some()))
        || (state.tab == SettingsTab::About
            && (state.about_sponsors_open
                || state.about_dependencies_open
                || state.about_agreement_open))
}

pub(super) fn download_visible(state: &DownloadPageState) -> bool {
    state.game_dialog.is_some()
        || state.plugin_install_review_revision().is_some()
        || state.game_catalog_cdn_sample.is_some()
        || (state.levilauncher_modal_open
            && state.levilauncher_targets_started
            && state.levilauncher_selected_mod.is_some())
        || (state.native_mod_modal_open && state.native_mod_selected.is_some())
        || (state.tab == DownloadTab::ResourcePack && (state.curseforge_install_open || state.curseforge_share_import.is_some()))
}

pub(super) struct PageOverlayView {
    route: AppRoute,
    was_visible: bool,
    settings_projection: u64,
    download_projection: u64,
    _subscriptions: Vec<Subscription>,
}

impl PageOverlayView {
    pub(super) fn new(route: AppRoute, cx: &mut Context<Self>) -> Self {
        Self {
            route,
            was_visible: false,
            settings_projection: settings_projection(
                cx.global::<SettingsPageState>(),
                cx.global::<AgreementState>(),
            ),
            download_projection: download_projection(
                cx.global::<DownloadPageState>(),
                cx.global::<crate::ui::views::manage::state::ManagePageState>(),
                cx.global::<LocalVersionsState>(),
            ),
            _subscriptions: vec![
                cx.observe_global::<SettingsPageState>(|this, cx| {
                    if this.route == AppRoute::Settings && (this.was_visible || this.visible(cx)) {
                        let next = settings_projection(
                            cx.global::<SettingsPageState>(),
                            cx.global::<AgreementState>(),
                        );
                        if this.settings_projection != next {
                            this.settings_projection = next;
                            this.notify_if_visible(cx);
                        }
                    }
                }),
                cx.observe_global::<DownloadPageState>(|this, cx| {
                    if this.route == AppRoute::Download {
                        this.notify_download_if_changed(cx);
                    }
                }),
                cx.observe_global::<crate::ui::views::manage::state::ManagePageState>(
                    |this, cx| {
                        if this.route == AppRoute::Download {
                            this.notify_download_if_changed(cx);
                        }
                    },
                ),
                cx.observe_global::<LocalVersionsState>(|this, cx| {
                    if this.route == AppRoute::Download {
                        this.notify_download_if_changed(cx);
                    }
                }),
                cx.observe_global::<AgreementState>(|this, cx| {
                    if this.route == AppRoute::Settings && (this.was_visible || this.visible(cx)) {
                        let next = settings_projection(
                            cx.global::<SettingsPageState>(),
                            cx.global::<AgreementState>(),
                        );
                        if this.settings_projection != next {
                            this.settings_projection = next;
                            this.notify_if_visible(cx);
                        }
                    }
                }),
                cx.observe_global::<ThemeState>(Self::notify_if_visible),
                cx.observe_global::<I18n>(Self::notify_if_visible),
                cx.observe_global::<gpui_router::RouterState>(Self::notify_if_visible),
            ],
        }
    }

    fn visible(&self, cx: &App) -> bool {
        crate::ui::navigation::current_route(cx) == self.route
            && match self.route {
                AppRoute::Settings => settings_visible(cx.global::<SettingsPageState>()),
                AppRoute::Download => download_visible(cx.global::<DownloadPageState>()),
                _ => false,
            }
    }

    fn notify_if_visible(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        if visible || self.was_visible {
            cx.notify();
        }
        self.was_visible = visible;
    }

    fn notify_download_if_changed(&mut self, cx: &mut Context<Self>) {
        // Hidden overlays have no visible output. Open/close transitions still
        // pass this guard and invalidate their retained subtree.
        if !self.was_visible && !self.visible(cx) {
            return;
        }
        let next = download_projection(
            cx.global::<DownloadPageState>(),
            cx.global::<crate::ui::views::manage::state::ManagePageState>(),
            cx.global::<LocalVersionsState>(),
        );
        if self.download_projection != next {
            self.download_projection = next;
            self.notify_if_visible(cx);
        }
    }
}

fn settings_projection(state: &SettingsPageState, agreement: &AgreementState) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (state.tab as u8).hash(&mut hasher);
    state.preview_dialog_projection().hash(&mut hasher);
    if state.tab == SettingsTab::Customization {
        state.background_dialog_open.hash(&mut hasher);
        if state.background_dialog_open {
            state.background_option.hash(&mut hasher);
            state.background_opacity_preview.to_bits().hash(&mut hasher);
            state.background_blur_preview.to_bits().hash(&mut hasher);
            state.local_image_path.hash(&mut hasher);
            state.network_image_url_input.is_some().hash(&mut hasher);
            state.network_image_url.trim().is_empty().hash(&mut hasher);
            state.network_image_refreshing.hash(&mut hasher);
        }
        state.theme_color_picker_popup_open.hash(&mut hasher);
        if state.theme_color_picker_popup_open {
            state
                .theme_color_picker_popup_anchor_x
                .to_bits()
                .hash(&mut hasher);
            state
                .theme_color_picker_popup_anchor_y
                .to_bits()
                .hash(&mut hasher);
            state.theme_color.hash(&mut hasher);
        }
    }
    state.font_restart_confirm_open.hash(&mut hasher);
    if state.tab == SettingsTab::Plugins {
        state.plugin_uninstall_confirmation.hash(&mut hasher);
        state.plugin_list_actions_open.hash(&mut hasher);
    }
    state.directory_editor.is_some().hash(&mut hasher);
    state.storage_directories_open.hash(&mut hasher);
    state.storage_cleanup_confirmation.hash(&mut hasher);
    if state.storage_directories_open {
        state.directory_revision.hash(&mut hasher);
    }
    state.launcher_panel.hash(&mut hasher);
    match state.launcher_panel.filter(|_| state.tab == SettingsTab::Launcher) {
        Some(crate::ui::views::settings::state::LauncherPanel::Downloads) => {
            state.download_multi_thread.hash(&mut hasher);
            state.download_auto_thread_count.hash(&mut hasher);
            state.download_max_threads.hash(&mut hasher);
            state.download_proxy_type.hash(&mut hasher);
            state.download_github_source.hash(&mut hasher);
            state.download_github_key_configured.hash(&mut hasher);
            state.download_curseforge_api_source.hash(&mut hasher);
            state.download_curseforge_key_configured.hash(&mut hasher);
        }
        Some(crate::ui::views::settings::state::LauncherPanel::Logs) => {
            state.log_storage_loading.hash(&mut hasher);
            state.log_cleanup_running.hash(&mut hasher);
            state.log_retention_days.hash(&mut hasher);
            state.log_active_file_size_mb.hash(&mut hasher);
            state.log_max_archive_files.hash(&mut hasher);
            state.log_max_total_size_mb.hash(&mut hasher);
            state.log_compression_level.hash(&mut hasher);
            state.log_advanced_open.hash(&mut hasher);
            state.log_file_count.hash(&mut hasher);
            state.log_archive_count.hash(&mut hasher);
            state.log_archive_bytes.hash(&mut hasher);
            state.log_pending_count.hash(&mut hasher);
            state.log_total_bytes.hash(&mut hasher);
            state.log_active_bytes.hash(&mut hasher);
            state.log_previous_bytes.hash(&mut hasher);
            state.log_oldest_archive.hash(&mut hasher);
        }
        None => {}
    }
    state.launcher_connectivity_open.hash(&mut hasher);
    if state.launcher_connectivity_open && state.tab == SettingsTab::Launcher {
        state.launcher_connectivity_running.hash(&mut hasher);
        state.launcher_connectivity_req_id.hash(&mut hasher);
        for item in &state.launcher_connectivity_items {
            item.group_index.hash(&mut hasher);
            item.item_index.hash(&mut hasher);
            item.name.hash(&mut hasher);
            item.url.hash(&mut hasher);
            (item.status as u8).hash(&mut hasher);
            item.latency_ms.hash(&mut hasher);
            item.error.hash(&mut hasher);
        }
    }
    state.about_sponsors_open.hash(&mut hasher);
    if state.about_sponsors_open && state.tab == SettingsTab::About {
        state.about_sponsors_loading.hash(&mut hasher);
        state.about_sponsors_error.hash(&mut hasher);
        state.about_sponsors_req_id.hash(&mut hasher);
        state.about_sponsors_page.hash(&mut hasher);
        state.about_sponsors_page_size.hash(&mut hasher);
        state.about_sponsors_skeleton_phase.hash(&mut hasher);
        for sponsor in state.about_sponsors.iter() {
            sponsor.user_id.hash(&mut hasher);
            sponsor.name.hash(&mut hasher);
            sponsor.avatar_url.hash(&mut hasher);
            sponsor.all_sum_amount.hash(&mut hasher);
        }
    }
    state.about_dependencies_open.hash(&mut hasher);
    state.about_agreement_open.hash(&mut hasher);
    if state.about_agreement_open && state.tab == SettingsTab::About {
        agreement.accepted.hash(&mut hasher);
    }
    hasher.finish()
}

fn hash_levilamina_detail_phase(state: &DownloadPageState, hasher: &mut impl Hasher) {
    (state.levilauncher_detail_state as u8).hash(hasher);
    state.levilauncher_targets_started.hash(hasher);
    state.levilauncher_install_targets.len().hash(hasher);
    state.levilauncher_readme_request.hash(hasher);
    state.levilauncher_readme.phase().hash(hasher);
}

fn download_projection(
    state: &DownloadPageState,
    manage: &crate::ui::views::manage::state::ManagePageState,
    local_versions: &LocalVersionsState,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Some(revision) = state.plugin_install_review_revision() {
        7_u8.hash(&mut hasher);
        revision.hash(&mut hasher);
    } else if let Some(sample) = &state.game_catalog_cdn_sample {
        6_u8.hash(&mut hasher);
        sample.hash(&mut hasher);
        state.game_preferred_cdn_base.hash(&mut hasher);
        state.game_dialog_cdn_loading.hash(&mut hasher);
        state.game_dialog_cdn_request_id.hash(&mut hasher);
        state.game_dialog_cdn_error.hash(&mut hasher);
        for result in &state.game_dialog_cdn_results {
            result.base.hash(&mut hasher);
            result.sample_ms.hash(&mut hasher);
            result.latency_ms.hash(&mut hasher);
            result.error.hash(&mut hasher);
        }
    } else if let Some(dialog) = &state.game_dialog {
        1_u8.hash(&mut hasher);
        state.game_detail.is_some().hash(&mut hasher);
        (dialog.kind as u8).hash(&mut hasher);
        dialog.version.hash(&mut hasher);
        dialog.package_id.hash(&mut hasher);
        dialog.version_type.hash(&mut hasher);
        dialog.md5.hash(&mut hasher);
        dialog.is_gdk.hash(&mut hasher);
        dialog.file_name.hash(&mut hasher);
        dialog.local_path.hash(&mut hasher);
        dialog.icon.hash(&mut hasher);
        dialog.choosing_icon.hash(&mut hasher);
        state.game_dialog_keep_package.hash(&mut hasher);
        state.game_dialog_install_parent.hash(&mut hasher);
        state.game_dialog_data_location.hash(&mut hasher);
        state.game_dialog_cdn_loading.hash(&mut hasher);
        state.game_dialog_cdn_request_id.hash(&mut hasher);
        state.game_dialog_cdn_error.hash(&mut hasher);
        state.game_dialog_selected_cdn_base.hash(&mut hasher);
        state.game_dialog_cdn_expanded.hash(&mut hasher);
        state.levilamina_support_loaded.hash(&mut hasher);
        state.game_dialog_loader_mode.hash(&mut hasher);
        state.game_dialog_install_levilamina.hash(&mut hasher);
        state
            .game_dialog_selected_levilamina_version
            .hash(&mut hasher);
        for result in &state.game_dialog_cdn_results {
            result.base.hash(&mut hasher);
            result.url.hash(&mut hasher);
            result.sample_ms.hash(&mut hasher);
            result.latency_ms.hash(&mut hasher);
            result.error.hash(&mut hasher);
        }
    } else if state.levilauncher_modal_open && state.levilauncher_targets_started {
        2_u8.hash(&mut hasher);
        if let Some(mod_entry) = &state.levilauncher_selected_mod {
            mod_entry.package_id.hash(&mut hasher);
            mod_entry.name.hash(&mut hasher);
            mod_entry.description.hash(&mut hasher);
        }
        // The install configuration response can leave the index summary
        // unchanged. Publish its phase independently.
        hash_levilamina_detail_phase(state, &mut hasher);
        state.levilauncher_selected_version.hash(&mut hasher);
        state.levilauncher_install_target_path.hash(&mut hasher);
        state.levilauncher_install_busy.hash(&mut hasher);
        state.levilauncher_install_targets_loading.hash(&mut hasher);
        state
            .levilauncher_install_targets_request_id
            .hash(&mut hasher);
        state.levilauncher_install_error.hash(&mut hasher);
    } else if state.native_mod_modal_open {
        3_u8.hash(&mut hasher);
        if let Some(mod_entry) = &state.native_mod_selected {
            mod_entry.id.hash(&mut hasher);
            mod_entry.name.hash(&mut hasher);
            mod_entry.description.hash(&mut hasher);
        }
        state.native_mod_selected_file.hash(&mut hasher);
        state.native_mod_target_path.hash(&mut hasher);
        state.native_mod_install_busy.hash(&mut hasher);
        state.native_mod_install_error.hash(&mut hasher);
        state.native_mod_versions.render_signature().hash(&mut hasher);
    } else if state.tab == DownloadTab::ResourcePack && state.curseforge_share_import.is_some() {
        5_u8.hash(&mut hasher);
        state.curseforge_share_import.as_ref().map(Entity::entity_id).hash(&mut hasher);
    } else if state.tab == DownloadTab::ResourcePack
        && (state.curseforge_install_open || state.curseforge_mod_page_open)
    {
        4_u8.hash(&mut hasher);
        state.curseforge_install_open.hash(&mut hasher);
        (state.curseforge_install_stage as u8).hash(&mut hasher);
        state.curseforge_install_error.hash(&mut hasher);
        state.curseforge_install_files_request_id.hash(&mut hasher);
        state.curseforge_install_selected_file_id.hash(&mut hasher);
        state.curseforge_install_target_folder.hash(&mut hasher);
        for file in &state.curseforge_install_files {
            file.id.hash(&mut hasher);
            file.display_name.hash(&mut hasher);
            file.file_name.hash(&mut hasher);
        }
        state.curseforge_mod_page_open.hash(&mut hasher);
        state.curseforge_mod_page_loading.hash(&mut hasher);
        state.curseforge_mod_page_request_id.hash(&mut hasher);
        state.curseforge_mod_page_mod_id.hash(&mut hasher);
        state.curseforge_mod_page_error.hash(&mut hasher);
        state
            .curseforge_mod_page_document_revision
            .hash(&mut hasher);
        if let Some(mod_entry) = &state.curseforge_mod_page_mod {
            mod_entry.id.hash(&mut hasher);
            mod_entry.name.hash(&mut hasher);
            mod_entry.summary.hash(&mut hasher);
        }
        manage.selected_folder.hash(&mut hasher);
        manage.versions_revision.hash(&mut hasher);
        local_versions.snapshot_revision.hash(&mut hasher);
    }
    hasher.finish()
}

impl Render for PageOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.was_visible = self.visible(cx);
        if !self.was_visible {
            return Empty {}.into_any_element();
        }
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let factor = theme.factor(now);
        let accent = theme.accent;
        let colors = crate::ui::theme::ThemeColors::new(factor, accent);
        if theme.is_animating(now) {
            crate::ui::animation::request_layout_frame(window);
        }
        let overlay = match self.route {
            AppRoute::Settings => crate::ui::views::settings::render_settings_overlay(
                &colors,
                window.bounds().size.width,
                window.bounds().size.height,
                factor,
                accent,
                cx.global::<I18n>(),
                cx.global::<SettingsPageState>(),
                cx.global::<AgreementState>().cached_document(),
            ),
            AppRoute::Download => {
                crate::ui::views::download::render_download_overlay(&colors, window, cx)
            }
            _ => None,
        };
        div()
            .absolute()
            .inset_0()
            .children(overlay)
            .into_any_element()
    }
}

#[cfg(test)]
mod levilamina_projection_tests {
    use super::{DownloadPageState, hash_levilamina_detail_phase};
    use crate::ui::views::download::state::ModDetailState;
    use std::hash::Hasher;

    fn phase_signature(state: &DownloadPageState) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hash_levilamina_detail_phase(state, &mut hasher);
        hasher.finish()
    }

    #[test]
    fn unchanged_project_summary_still_publishes_detail_ready() {
        let mut state = DownloadPageState::default();
        state.levilauncher_detail_state = ModDetailState::Loading;
        let loading = phase_signature(&state);
        state.levilauncher_detail_state = ModDetailState::Ready;
        let ready = phase_signature(&state);
        assert_ne!(loading, ready);
        state.levilauncher_targets_started = true;
        assert_ne!(ready, phase_signature(&state));
    }

    #[test]
    fn readme_result_invalidates_only_on_request_and_phase_changes() {
        use crate::ui::views::download::state::ModReadmeState;
        let mut state = DownloadPageState::default();
        let idle = phase_signature(&state);
        state.levilauncher_readme_request = 1;
        state.levilauncher_readme = ModReadmeState::Loading;
        let loading = phase_signature(&state);
        assert_ne!(idle, loading);
        state.levilauncher_readme = ModReadmeState::Ready {
            document: std::sync::Arc::new(crate::ui::components::markdown::Document::default()),
            items: std::sync::Arc::new(Vec::new()),
            list_state: gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(120.)),
        };
        assert_ne!(loading, phase_signature(&state));
    }
}
