use super::*;

impl MainWindowView {
    pub(super) fn ensure_route_page_data_loaded(
        &mut self,
        route: AppRoute,
        cx: &mut Context<Self>,
    ) {
        match route {
            AppRoute::Download => self.ensure_download_route_data_loaded(cx),
            AppRoute::Manage => self.ensure_manage_page_loaded(cx),
            AppRoute::Home | AppRoute::Tasks | AppRoute::Settings => {}
        }
    }

    fn ensure_download_route_data_loaded(&mut self, cx: &mut Context<Self>) {
        let download_state: &crate::old_ui::views::download::state::DownloadPageState =
            cx.global::<crate::old_ui::views::download::state::DownloadPageState>();
        let force_refresh = download_state.force_refresh_next;
        let tab = download_state.tab;

        match tab {
            crate::old_ui::views::download::state::DownloadTab::Plugin => {
                crate::old_ui::views::download::plugins::load(cx, false);
            }
            crate::old_ui::views::download::state::DownloadTab::Game => {
                self.ensure_download_page_loaded(force_refresh, cx);
            }
            crate::old_ui::views::download::state::DownloadTab::ResourcePack => {
                self.ensure_manage_page_loaded(cx);
                self.ensure_curseforge_loaded(cx);
                crate::old_ui::views::download::curseforge::ensure_results_loaded(cx);
            }
            crate::old_ui::views::download::state::DownloadTab::Mod => {
                // Mod catalogs and install targets are independent from the remote game-version
                // API. Load only the active source so entering Download does not fan out several
                // network/disk jobs that compete with input/render work.
                self.ensure_manage_page_loaded(cx);
                crate::old_ui::views::download::ensure_levilamina_support_loaded(cx);
                let native_source = cx.read_global(
                    |state: &crate::old_ui::views::download::state::DownloadPageState, _cx| {
                        state.levilauncher_selected_loader == "native"
                    },
                );
                if native_source {
                    crate::old_ui::views::download::ensure_native_mods_loaded(cx);
                } else {
                    crate::old_ui::views::download::ensure_levilauncher_loaded(cx);
                }
            }
        }
    }

    pub(super) fn ensure_manage_page_loaded(&mut self, cx: &mut Context<Self>) {
        // LocalVersionsState drives ManagePageState and the view observes that global directly.
        // Avoid an unconditional extra notify when the snapshot is already current.
        crate::old_ui::hooks::local_versions::ensure_loaded(
            crate::old_ui::hooks::local_versions::VersionRefresh::IfNeeded,
            cx,
        );
    }

    pub(super) fn ensure_settings_loaded(&mut self, cx: &mut Context<Self>) {
        if self.settings_load_started {
            return;
        }
        self.settings_load_started = true;

        let settings_ready = cx.update_global(
            |state: &mut crate::old_ui::views::settings::state::SettingsPageState, _cx| {
                if state.loaded {
                    return true;
                }
                tracing::warn!("settings state was not initialized from startup configuration");
                state.loaded = true;
                true
            },
        );

        if settings_ready {
            if let Some(view) = &self.settings_page_view {
                notify_view(view, cx);
            }
            cx.notify();
        }
    }
}
