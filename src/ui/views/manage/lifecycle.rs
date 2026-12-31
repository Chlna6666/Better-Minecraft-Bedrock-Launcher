use super::snapshots::{
    Key, Kind, Lookup, Snapshot,
    presentation::{self, Presentation},
};
use super::state::LibrarySort;
use super::*;
use crate::core::minecraft::paths::{BuildType, GameDataRoot, GamePathOptions, game_root_at};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManagePageRenderSignature {
    compact: bool,
    pub(super) tab: ManageTab,
    pub(super) versions_revision: u64,
    pub(super) loaded: bool,
    pub(super) loading: bool,
    pub(super) error: Option<SharedString>,
    pub(super) versions_ptr: usize,
    pub(super) versions_len: usize,
    pub(super) selected_folder: Option<SharedString>,
    pub(super) search_query: SharedString,
    pub(super) version_config: ManageVersionConfig,
    pub(super) version_config_error: Option<SharedString>,
}

impl ManagePageRenderSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        Self {
            compact: match state.tab {
                ManageTab::Screenshot => state.screenshots.is_empty(),
                ManageTab::Server => state.servers.is_empty(),
                ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => false,
                _ => state.assets_loaded && state.assets.is_empty(),
            },
            tab: state.tab,
            versions_revision: state.versions_revision,
            loaded: state.loaded,
            loading: state.loading,
            error: state.error.clone(),
            versions_ptr: state.versions.as_ptr() as usize,
            versions_len: state.versions.len(),
            selected_folder: state.selected_folder.clone(),
            search_query: state.search_query.clone(),
            version_config: state.version_config.clone(),
            version_config_error: state.version_config_error.clone(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManageTabBodyRenderSignature {
    pub(super) tab: ManageTab,
    pub(super) selected_folder: Option<SharedString>,
    pub(super) versions_revision: u64,
    pub(super) version_config: ManageVersionConfig,
    pub(super) version_config_loading: bool,
    pub(super) version_config_error: Option<SharedString>,
    pub(super) version_config_request_id: u64,
    pub(super) tab_anim_started_at: Option<Instant>,
    pub(super) pack_subtype_anim_started_at: Option<Instant>,
    pub(super) gdk_users_ptr: usize,
    pub(super) gdk_users_len: usize,
    pub(super) selected_gdk_user: Option<SharedString>,
    pub(super) gdk_users_loading: bool,
    pub(super) gdk_users_error: Option<SharedString>,
    pub(super) gdk_users_request_id: u64,
    pub(super) data: ManageTabBodyDataSignature,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ManageTabBodyDataSignature {
    Library {
        list: ManagePageRenderSignature,
        sort: LibrarySort,
        input: Option<EntityId>,
    },
    Summary,
    Statistics {
        loading: bool,
        error: Option<SharedString>,
    },
    Assets {
        search_query: SharedString,
        pack_subtype: ManagePackSubtype,
        pack_subtype_anim_seq: u64,
        asset_sort_key: ManageAssetSortKey,
        asset_sort_desc: bool,
        asset_selection_mode: bool,
        selected_asset_keys: Vec<SharedString>,
        assets_layout_revision: u64,
        assets_len: usize,
        assets_loaded: bool,
        assets_loading: bool,
        assets_error: Option<SharedString>,
        assets_request_id: u64,
    },
    Screenshots {
        search_query: SharedString,
        selecting: bool,
        keys: Vec<SharedString>,
        screenshots_layout_revision: u64,
        screenshots_len: usize,
        screenshots_loaded: bool,
        screenshots_loading: bool,
        screenshots_error: Option<SharedString>,
        screenshots_request_id: u64,
    },
    Servers {
        search_query: SharedString,
        servers_ptr: usize,
        servers_len: usize,
        servers_loaded: bool,
        servers_loading: bool,
        servers_error: Option<SharedString>,
        servers_request_id: u64,
        server_motd_ptr: usize,
        server_motd_len: usize,
        server_motd_loading: bool,
        server_motd_request_id: u64,
    },
}

impl ManageTabBodyRenderSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        let data = match state.tab {
            ManageTab::Overview => ManageTabBodyDataSignature::Library {
                list: ManagePageRenderSignature::from_state(state),
                sort: state.library_sort,
                input: state.search_input.as_ref().map(|input| input.entity_id()),
            },
            ManageTab::Statistics => ManageTabBodyDataSignature::Statistics {
                loading: state.loading,
                error: state.error.clone(),
            },
            ManageTab::VersionSettings => ManageTabBodyDataSignature::Summary,
            ManageTab::Mod
            | ManageTab::ResourcePack
            | ManageTab::SkinPack
            | ManageTab::Cape
            | ManageTab::Map => ManageTabBodyDataSignature::Assets {
                search_query: state.asset_search_query.clone(),
                pack_subtype: state.pack_subtype,
                pack_subtype_anim_seq: state.pack_subtype_anim_seq,
                asset_sort_key: state.asset_sort_key,
                asset_sort_desc: state.asset_sort_desc,
                asset_selection_mode: state.asset_selection_mode,
                selected_asset_keys: state.selected_asset_keys.clone(),
                assets_layout_revision: state.assets_layout_revision,
                assets_len: state.assets.len(),
                assets_loaded: state.assets_loaded,
                assets_loading: state.assets_loading,
                assets_error: state.assets_error.clone(),
                assets_request_id: state.assets_request_id,
            },
            ManageTab::Screenshot => ManageTabBodyDataSignature::Screenshots {
                search_query: state.screenshot_search_query.clone(),
                selecting: state.asset_selection_mode,
                keys: state.selected_asset_keys.clone(),
                screenshots_layout_revision: state.screenshots_layout_revision,
                screenshots_len: state.screenshots.len(),
                screenshots_loaded: state.screenshots_loaded,
                screenshots_loading: state.screenshots_loading,
                screenshots_error: state.screenshots_error.clone(),
                screenshots_request_id: state.screenshots_request_id,
            },
            ManageTab::Server => ManageTabBodyDataSignature::Servers {
                search_query: state.server_search_query.clone(),
                servers_ptr: state.servers.as_ptr() as usize,
                servers_len: state.servers.len(),
                servers_loaded: state.servers_loaded,
                servers_loading: state.servers_loading,
                servers_error: state.servers_error.clone(),
                servers_request_id: state.servers_request_id,
                server_motd_ptr: Arc::as_ptr(&state.server_motd) as usize,
                server_motd_len: state.server_motd.len(),
                server_motd_loading: state.server_motd_loading,
                server_motd_request_id: state.server_motd_request_id,
            },
        };

        Self {
            tab: state.tab,
            selected_folder: state.selected_folder.clone(),
            versions_revision: state.versions_revision,
            version_config: state.version_config.clone(),
            version_config_loading: state.version_config_loading,
            version_config_error: state.version_config_error.clone(),
            version_config_request_id: state.version_config_request_id,
            tab_anim_started_at: state.tab_anim_started_at,
            pack_subtype_anim_started_at: state.pack_subtype_anim_started_at,
            gdk_users_ptr: state.gdk_users.as_ptr() as usize,
            gdk_users_len: state.gdk_users.len(),
            selected_gdk_user: state.selected_gdk_user.clone(),
            gdk_users_loading: state.gdk_users_loading,
            gdk_users_error: state.gdk_users_error.clone(),
            gdk_users_request_id: state.gdk_users_request_id,
            data,
        }
    }
}

#[cfg(test)]
mod render_signature_tests {
    use super::super::state::{ManagePageState, ManageTab};
    use super::{ManagePageRenderSignature, ManageTabBodyRenderSignature};
    use std::time::Instant;

    #[gpui::test]
    fn switching_to_the_same_game_root_preserves_the_list(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::core::minecraft::paths::Edition;
        use std::path::Path;

        let shared = GameDataRoot {
            path: Arc::from(Path::new("shared")),
            build_type: BuildType::Gdk,
            edition: Edition::Release,
        };
        let redirected = GameDataRoot {
            path: Arc::from(Path::new("redirected")),
            ..shared.clone()
        };
        use super::super::state::ManageGdkUser;
        let users: Arc<[ManageGdkUser]> = Arc::from([ManageGdkUser {
            folder_name: "player".into(),
            directory_evidence: crate::core::minecraft::player_directory::Evidence::new(
                "player",
                Default::default(),
            ),
            has_worlds: false,
            has_screenshots: true,
            has_servers: false,
            last_modified: None,
        }]);
        let manager = cx.update(|cx| {
            cx.set_global(ManagePageState {
                gdk_users: users.clone(),
                selected_gdk_user: Some("player".into()),
                ..ManagePageState::default()
            });
            cx.set_global(I18n::new());
            cx.new(ManagePageView::new)
        });
        manager.update(cx, |view, cx| {
            view.game_root = Some(shared.clone());
            view.set_game_root(Some(shared), cx);
            let state = cx.global::<ManagePageState>();
            assert!(Arc::ptr_eq(&state.gdk_users, &users));
            assert_eq!(state.selected_gdk_user.as_deref(), Some("player"));

            view.set_game_root(Some(redirected), cx);
            let state = cx.global::<ManagePageState>();
            assert!(state.gdk_users.is_empty());
            assert!(state.selected_gdk_user.is_none());
        });
    }

    #[test]
    fn statistics_settles_a_retry_even_when_the_snapshot_revision_is_unchanged() {
        let mut state = ManagePageState {
            tab: ManageTab::Statistics,
            ..ManagePageState::default()
        };
        let ready = ManageTabBodyRenderSignature::from_state(&state);
        state.loading = true;
        let loading = ManageTabBodyRenderSignature::from_state(&state);
        state.loading = false;
        state.error = Some("read failed".into());
        let failed = ManageTabBodyRenderSignature::from_state(&state);
        assert!(ready != loading && failed != loading && ready != failed);
    }

    #[test]
    fn asset_updates_only_invalidate_the_tab_body() {
        let mut state = ManagePageState::default();
        state.tab = ManageTab::Mod;
        let page_before = ManagePageRenderSignature::from_state(&state);
        let body_before = ManageTabBodyRenderSignature::from_state(&state);

        state.assets_loading = true;

        assert!(page_before == ManagePageRenderSignature::from_state(&state));
        assert!(body_before != ManageTabBodyRenderSignature::from_state(&state));
    }

    #[test]
    fn inactive_tab_updates_do_not_invalidate_the_tab_body() {
        let mut state = ManagePageState::default();
        state.tab = ManageTab::Mod;
        let body_before = ManageTabBodyRenderSignature::from_state(&state);

        state.screenshots_loading = true;

        assert!(body_before == ManageTabBodyRenderSignature::from_state(&state));
    }

    #[test]
    fn animation_anchor_updates_invalidate_the_tab_body() {
        let mut state = ManagePageState::default();
        let body_before = ManageTabBodyRenderSignature::from_state(&state);

        state.tab_anim_started_at = Some(Instant::now());
        assert!(body_before != ManageTabBodyRenderSignature::from_state(&state));

        let body_before = ManageTabBodyRenderSignature::from_state(&state);
        state.pack_subtype_anim_started_at = Some(Instant::now());
        assert!(body_before != ManageTabBodyRenderSignature::from_state(&state));
    }
}

impl ManagePageView {
    pub(super) fn ensure_asset_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asset_search_input.is_some() {
            return;
        }

        let _i18n = cx.global::<I18n>().clone();
        let input = cx.update_global(|state: &mut ManagePageState, cx| {
            let initial = state.asset_search_query.to_string();
            cx.new(|cx| {
                let mut input_state = InputState::new(window, cx);
                input_state.set_placeholder(t!("Library.search_name"), cx);
                if !initial.trim().is_empty() {
                    input_state.set_value(SharedString::from(initial), window, cx);
                }
                input_state
            })
        });

        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                let changed = cx.update_global(|state: &mut ManagePageState, _cx| {
                    if state.asset_search_query == value {
                        return false;
                    }
                    state.asset_search_query = value;
                    true
                });
                if changed {
                    this.reset_asset_list_view();
                }
            }
        });
        self._subscriptions.push(subscription);
        self.asset_search_input = Some(input);
    }

    pub(super) fn ensure_screenshot_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screenshot_search_input.is_some() {
            return;
        }

        let _i18n = cx.global::<I18n>().clone();
        let input = cx.update_global(|state: &mut ManagePageState, cx| {
            let initial = state.screenshot_search_query.to_string();
            cx.new(|cx| {
                let mut input_state = InputState::new(window, cx);
                input_state.set_placeholder(t!("Library.search_name"), cx);
                if !initial.trim().is_empty() {
                    input_state.set_value(SharedString::from(initial), window, cx);
                }
                input_state
            })
        });

        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                let changed = cx.update_global(|state: &mut ManagePageState, _cx| {
                    if state.screenshot_search_query == value {
                        return false;
                    }
                    state.screenshot_search_query = value;
                    true
                });
                if changed {
                    this.reset_screenshot_list_view();
                }
            }
        });
        self._subscriptions.push(subscription);
        self.screenshot_search_input = Some(input);
    }

    pub(super) fn ensure_server_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_search_input.is_some() {
            return;
        }

        let _i18n = cx.global::<I18n>().clone();
        let input = cx.update_global(|state: &mut ManagePageState, cx| {
            let initial = state.server_search_query.to_string();
            cx.new(|cx| {
                let mut input_state = InputState::new(window, cx);
                input_state.set_placeholder(t!("Library.search_name"), cx);
                if !initial.trim().is_empty() {
                    input_state.set_value(SharedString::from(initial), window, cx);
                }
                input_state
            })
        });

        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                let changed = cx.update_global(|state: &mut ManagePageState, _cx| {
                    if state.server_search_query == value {
                        return false;
                    }
                    state.server_search_query = value;
                    true
                });
                if changed {
                    this.reset_server_list_view();
                }
            }
        });
        self._subscriptions.push(subscription);
        self.server_search_input = Some(input);
    }

    pub(super) fn sync_selected_version(&mut self, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let identity = state.selected_instance_revision();
        if self.last_selected_instance_revision == identity {
            return;
        }

        let version = state.selected();
        let runtime = version.and_then(crate::ui::hooks::local_versions::manage_runtime);
        let key = version.map(Key::config);
        let config = key.as_ref().and_then(snapshots::cached);
        let instance_changed = self.last_selected_instance_revision.path != identity.path;
        self.last_selected_instance_revision = identity;
        self.world_account = None;
        self.version_settings_modal = None;
        self.confirm_dialog = None;
        if !self
            .transfer_dialog
            .as_ref()
            .is_some_and(|draft| draft.pending)
        {
            self.transfer_dialog = None;
        }
        self.value_prompt = None;
        self.mod_type_dialog = None;
        self.hide_mod_updates();
        self.drop_hover = None;
        self.pending_mod_import_dialogs.clear();
        self.pending_mod_import_items.clear();
        self.server_editor_dialog = None;
        self.level_dat_editor = None;

        if instance_changed
            && self
                .last_assets_signature
                .as_ref()
                .is_some_and(|key| key.kind() == Kind::Mod)
        {
            self.clear_snapshot(Kind::Mod, cx);
        }
        let (isolated, root) = match runtime {
            Some((isolated, root)) => (isolated, Some(root)),
            None => (false, None),
        };
        if let Some(config) = config {
            self.last_version_config_signature = key;
            self.snapshot_interests.remove(&Kind::Config);
            self.apply_snapshot(Kind::Config, Ok(config), cx);
            return;
        }
        self.set_game_root(root, cx);
        self.last_version_config_signature = None;
        self.snapshot_interests.remove(&Kind::Config);
        cx.update_global(|state: &mut ManagePageState, _| {
            state.version_config = ManageVersionConfig {
                enable_redirection: isolated,
                ..ManageVersionConfig::default()
            };
            state.version_config_loading = false;
            state.version_config_error = None;
            state.version_config_request_id = state.version_config_request_id.wrapping_add(1);
        });
    }

    fn set_game_root(&mut self, root: Option<GameDataRoot>, cx: &mut Context<Self>) {
        if self.game_root == root {
            return;
        }
        self.game_root = root;
        self.asset_watch.clear();
        if let Some(Key::Game { kind, .. }) = self.last_assets_signature.as_ref() {
            self.clear_snapshot(*kind, cx);
        }
        for kind in [Kind::Users, Kind::Screenshot, Kind::Server] {
            self.clear_snapshot(kind, cx);
        }
    }

    pub(super) fn invalidate_version_dependent_data(&mut self, cx: &mut Context<Self>) {
        snapshots::invalidate();
        self.set_game_root(None, cx);
        self.last_version_config_signature = None;
        self.clear_snapshot(Kind::Mod, cx);
        cx.update_global(|state: &mut ManagePageState, _| {
            state.version_config_request_id = state.version_config_request_id.wrapping_add(1);
        });
    }

    pub(super) fn sync_data_requests(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            self.asset_watch.clear();
            return;
        }
        self.sync_selected_version(cx);
        let identity = &self.last_selected_instance_revision;
        let (Some(instance), Some(folder)) = (&identity.path, &identity.folder) else {
            self.asset_watch.clear();
            return;
        };
        self.request_snapshot(
            Key::Config {
                instance: instance.clone(),
                folder: folder.clone(),
            },
            cx,
        );

        let state = cx.global::<ManagePageState>();
        let kind = match Kind::for_tab(state.tab, state.pack_subtype) {
            Some(Kind::World) if state.asset_sort_key == ManageAssetSortKey::Size => {
                Some(Kind::WorldSizes)
            }
            kind => kind,
        };
        let settings = state.tab == ManageTab::VersionSettings;
        if kind.is_none() {
            self.asset_watch.clear();
        }
        self.snapshot_interests.retain(|pending, _| {
            *pending == Kind::Config
                || Some(*pending) == kind
                || (*pending == Kind::Users && (settings || kind.is_some_and(Kind::uses_gdk_user)))
        });
        if settings {
            if let Some(root) = self
                .game_root
                .clone()
                .filter(|r| r.build_type == BuildType::Gdk)
            {
                let locale = SharedString::from(cx.global::<I18n>().locale().code());
                self.request_snapshot(Key::game(&root, Kind::Users, None, &locale), cx);
            }
            return;
        }
        let Some(kind) = kind else { return };
        if kind == Kind::Cape
            && !state
                .selected()
                .is_some_and(version_settings::supports_capes)
        {
            return;
        }
        if kind == Kind::Mod {
            if let Some(path) = self.last_selected_instance_revision.path.clone() {
                let key = Key::Mods(path);
                self.request_snapshot(key.clone(), cx);
                self.watch_assets(&key, cx);
            }
            return;
        }
        let Some(root) = self.game_root.clone() else {
            self.asset_watch.clear();
            return;
        };
        let locale = SharedString::from(cx.global::<I18n>().locale().code());
        if root.build_type == BuildType::Gdk && kind.uses_gdk_user() {
            self.request_snapshot(Key::game(&root, Kind::Users, None, &locale), cx);
            let state = cx.global::<ManagePageState>();
            if state.gdk_users_loading || state.gdk_users_error.is_some() {
                self.asset_watch.clear();
                return;
            }
            if state.selected_gdk_user.is_none() {
                self.asset_watch.clear();
                if self.snapshot_signature(kind).is_some() {
                    self.clear_snapshot(kind, cx);
                }
                return;
            }
        }

        let user = cx.global::<ManagePageState>().selected_gdk_user.as_ref();
        let key = Key::game(&root, kind, user, &locale);
        self.request_snapshot(key.clone(), cx);
        self.watch_assets(&key, cx);
        if kind == Kind::Server {
            let state = cx.global::<ManagePageState>();
            if state.servers_loaded && !state.servers.is_empty() && state.server_motd.is_empty() {
                self.refresh_server_motds(cx);
            }
        }
    }

    pub(super) fn recheck_player_directories(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.last_gdk_users_signature.clone() else {
            return;
        };
        let state = cx.global::<ManagePageState>();
        if !self.active
            || state.gdk_users_loading
            || self.player_directory_probe.as_ref() == Some(&key)
        {
            return;
        }
        let Some(root) = self.game_root.clone() else {
            return;
        };
        let cached = state.gdk_users.clone();
        let evidence = cached
            .iter()
            .map(|entry| (entry.folder_name.to_string(), entry.directory_evidence))
            .collect();
        self.player_directory_probe = Some(key.clone());
        cx.spawn(async move |view, cx| {
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                let changed = crate::tasks::manage_service::gdk_users_changed(
                    root.path.join("Users"),
                    evidence,
                )
                .await
                .map_err(anyhow::Error::msg)?;
                if !changed {
                    return Ok(None);
                }
                let users = data::load_gdk_users(&root)
                    .await
                    .map_err(anyhow::Error::msg)?;
                Ok(Some(Snapshot::Users(users.into())))
            })
            .await;
            let _ = view.update(cx, |this, cx| {
                if this.player_directory_probe.as_ref() != Some(&key) {
                    return;
                }
                this.player_directory_probe = None;
                let state = cx.global::<ManagePageState>();
                if !this.active
                    || this.last_gdk_users_signature.as_ref() != Some(&key)
                    || state.gdk_users_loading
                    || !Arc::ptr_eq(&cached, &state.gdk_users)
                {
                    return;
                }
                if let Ok(Some(snapshot)) = result {
                    snapshots::store(key, snapshot.clone());
                    this.apply_snapshot(Kind::Users, Ok(snapshot), cx);
                    this.sync_data_requests(cx);
                }
            });
        })
        .detach();
    }

    fn snapshot_signature(&mut self, kind: Kind) -> &mut Option<Key> {
        match kind {
            Kind::Config => &mut self.last_version_config_signature,
            Kind::Users => &mut self.last_gdk_users_signature,
            Kind::Screenshot => &mut self.last_screenshots_signature,
            Kind::Server => &mut self.last_servers_signature,
            _ => &mut self.last_assets_signature,
        }
    }

    fn request_snapshot(&mut self, key: Key, cx: &mut Context<Self>) {
        let kind = key.kind();
        if self.snapshot_signature(kind).as_ref() == Some(&key) {
            return;
        }
        let previous = self.snapshot_signature(kind).replace(key.clone());
        if let Some(previous) = previous {
            self.snapshot_interests.remove(&previous.kind());
            self.reset_snapshot_view(kind);
        }
        match snapshots::lookup(&key) {
            Lookup::Ready(value) => self.apply_snapshot(kind, Ok(value), cx),
            Lookup::Pending(flight) => {
                self.snapshot_interests.insert(kind, flight.subscribe());
                let state = cx.global::<ManagePageState>();
                let keep_warm = match kind {
                    Kind::Config | Kind::Users => false,
                    Kind::Screenshot => {
                        self.visible_screenshots_key.as_ref() == Some(&key)
                            && state.screenshots_loaded
                            && state.screenshots_error.is_none()
                    }
                    Kind::Server => {
                        self.visible_servers_key.as_ref() == Some(&key)
                            && state.servers_loaded
                            && state.servers_error.is_none()
                    }
                    _ => {
                        self.visible_assets_key.as_ref() == Some(&key)
                            && state.assets_loaded
                            && state.assets_error.is_none()
                    }
                };
                if !keep_warm {
                    cx.update_global(|state: &mut ManagePageState, _| match kind {
                        Kind::Config => {
                            state.version_config_loading = true;
                            state.version_config_error = None;
                        }
                        Kind::Users => {
                            state.gdk_users_loading = true;
                            state.gdk_users_error = None;
                        }
                        Kind::Screenshot => {
                            state.screenshots_loading = true;
                            state.screenshots_loaded = false;
                            state.screenshots_error = None;
                            state.screenshots = Arc::from([]);
                            state.screenshots_layout_revision =
                                state.screenshots_layout_revision.wrapping_add(1);
                            state.selected_asset_keys.clear();
                        }
                        Kind::Server => {
                            state.servers_loading = true;
                            state.servers_loaded = false;
                            state.servers_error = None;
                            state.servers = Arc::from([]);
                            state.server_motd = Arc::new(HashMap::new());
                        }
                        _ => {
                            state.assets_loading = true;
                            state.assets_loaded = false;
                            state.assets_error = None;
                            state.assets = Arc::from([]);
                            state.assets_layout_revision =
                                state.assets_layout_revision.wrapping_add(1);
                            state.selected_asset_keys.clear();
                        }
                    });
                    match kind {
                        Kind::Config | Kind::Users => {}
                        Kind::Screenshot => {
                            self.visible_screenshots_key = None;
                            self.close_screenshot_details(cx);
                            self.thumbnails.update_screenshots(&Arc::from([]), &[], cx);
                        }
                        Kind::Server => self.visible_servers_key = None,
                        _ => {
                            self.visible_assets_key = None;
                            self.thumbnails.update_assets(&Arc::from([]), &[], cx);
                        }
                    }
                }
                cx.spawn(async move |handle, cx| {
                    let request = key.clone();
                    let work = flight.clone();
                    let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                        work.read(&request).await.map_err(anyhow::Error::msg)
                    })
                    .await
                    .map_err(|error| error.to_string());
                    let _ = handle.update(cx, |this, cx| {
                        if this.snapshot_signature(kind).as_ref() != Some(&key) {
                            return;
                        }
                        let state = cx.global::<ManagePageState>();
                        let pending = match kind {
                            Kind::Config => state.version_config_loading,
                            Kind::Users => state.gdk_users_loading,
                            Kind::Screenshot => state.screenshots_loading,
                            Kind::Server => state.servers_loading,
                            _ => state.assets_loading,
                        };
                        if (!pending && !keep_warm)
                            || this
                                .snapshot_interests
                                .get(&kind)
                                .is_some_and(|interest| !interest.is_for(&flight))
                        {
                            return;
                        }
                        let owns_flight = this.snapshot_interests.get(&kind).is_some_and(|interest|interest.is_for(&flight));
                        if keep_warm && !owns_flight { return; }
                        this.snapshot_interests.remove(&kind);
                        if keep_warm && result.is_err() && flight.ensure_current().is_ok() {
                            // A failed background validation must not blank a
                            // valid displayed cache. A later event/reactivation retries.
                            tracing::debug!(kind=?kind,"Keep warm Manage snapshot after failed refresh");
                            return;
                        }
                        if flight.ensure_current().is_err() {
                            *this.snapshot_signature(kind) = None;
                        } else {
                            this.apply_snapshot(kind, result, cx);
                        }
                        this.sync_data_requests(cx);
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn reload_matching(
        &mut self,
        matches: impl Fn(&Key) -> bool,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for kind in [
            Kind::Config,
            Kind::Users,
            Kind::Screenshot,
            Kind::Server,
            Kind::Mod,
        ] {
            let slot = self.snapshot_signature(kind);
            if slot.as_ref().is_some_and(&matches) {
                let previous = slot.take();
                if let Some(key) = previous {
                    self.snapshot_interests.remove(&key.kind());
                }
                changed = true;
            }
        }
        if changed && self.active {
            self.sync_data_requests(cx);
        }
    }

    pub(super) fn refresh_snapshot(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let Some(key) = self.snapshot_signature(kind).clone() else {
            return;
        };
        let matches = |candidate: &Key| candidate == &key;
        snapshots::invalidate_matching(matches);
        self.reload_matching(matches, cx);
    }

    pub(super) fn save_config_snapshot(
        &mut self,
        version: &ManagedVersionEntry,
        config: ManageVersionConfig,
        cx: &mut Context<Self>,
    ) {
        let key = Key::config(version);
        snapshots::store(key.clone(), Snapshot::Config(Arc::new(config)));
        self.reload_matching(|candidate| candidate == &key, cx);
    }

    fn reset_snapshot_view(&mut self, kind: Kind) {
        match kind {
            Kind::Config | Kind::Users => {}
            Kind::Screenshot => self.reset_screenshot_list_view(),
            Kind::Server => self.reset_server_list_view(),
            _ => self.reset_asset_list_view(),
        }
    }

    fn clear_snapshot(&mut self, kind: Kind, cx: &mut Context<Self>) {
        *self.snapshot_signature(kind) = None;
        self.snapshot_interests.remove(&kind);
        self.reset_snapshot_view(kind);
        let empty = match kind {
            Kind::Config => return,
            Kind::Users => Snapshot::Users(Arc::from([])),
            Kind::Screenshot => Snapshot::Screenshots(Arc::from([])),
            Kind::Server => Snapshot::Servers(Arc::from([]), Arc::default()),
            Kind::Mod => Snapshot::Mods(Arc::from([]), Arc::default()),
            _ => Snapshot::Assets(Arc::from([])),
        };
        self.apply_snapshot(kind, Ok(empty), cx);
    }

    fn apply_snapshot(
        &mut self,
        kind: Kind,
        result: Result<Snapshot, String>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(Snapshot::Config(config)) = &result {
            let state = cx.global::<ManagePageState>();
            let root = state.selected().and_then(|version| {
                let options = GamePathOptions {
                    build_type: version.build_type(),
                    edition: version.edition(),
                    version_name: version.folder.to_string(),
                    enable_isolation: config.enable_redirection,
                    user_id: None,
                    allow_shared_fallback: false,
                };
                game_root_at(
                    &options,
                    std::path::Path::new(version.path.as_ref()),
                    config.game_data_directory.as_deref(),
                )
                .map(|path| GameDataRoot {
                    path: Arc::from(path),
                    build_type: options.build_type,
                    edition: options.edition,
                })
            });
            self.set_game_root(root, cx);
        }
        let mut asset_layout_changed = false;
        let mut screenshot_layout_changed = false;
        match &result {
            Ok(Snapshot::Assets(assets) | Snapshot::Mods(assets, _)) => {
                let key = self.last_assets_signature.clone();
                let same_scope = key.is_some() && self.visible_assets_key == key;
                let state = cx.global::<ManagePageState>();
                let before = self.thumbnails.assets(&state.assets);
                let change = presentation::assets(&before, assets);
                let ready =
                    state.assets_loaded && !state.assets_loading && state.assets_error.is_none();
                asset_layout_changed = !same_scope || change == Presentation::Layout;
                self.visible_assets_key = key;
                if let Ok(Snapshot::Mods(_, revision)) = &result {
                    self.mod_scope_revision = Some(revision.clone());
                }
                if same_scope && ready && change == Presentation::Unchanged {
                    return;
                }
                let changed_paths = self.asset_images.apply(assets, cx);
                self.thumbnails.update_assets(assets, &changed_paths, cx);
                if same_scope
                    && change == Presentation::Images
                    && self.pack_details.as_ref().is_some_and(|details| {
                        details.image_changed(&before, assets, &changed_paths)
                    })
                {
                    // The modal is a separate overlay (not the card thumbnail).
                    // Only wake it if its own icon changed.
                    cx.notify();
                }
                if matches!(kind, Kind::SkinPack | Kind::Cape) {
                    self.update_appearance_preview(assets, cx);
                }
                if same_scope && ready && change != Presentation::Layout {
                    // Retained thumbnail leaves own the fresh image source;
                    // do not publish a tracked global read for the entire list.
                    return;
                }
            }
            Ok(Snapshot::Screenshots(entries)) => {
                let key = self.last_screenshots_signature.clone();
                let same_scope = key.is_some() && self.visible_screenshots_key == key;
                let state = cx.global::<ManagePageState>();
                let before = self.thumbnails.screenshots(&state.screenshots);
                let change = presentation::screenshots(&before, entries);
                let ready = state.screenshots_loaded
                    && !state.screenshots_loading
                    && state.screenshots_error.is_none();
                screenshot_layout_changed = !same_scope || change == Presentation::Layout;
                self.visible_screenshots_key = key;
                if same_scope && ready && change == Presentation::Unchanged {
                    return;
                }
                let changed_paths = self.asset_images.apply_screenshots(entries, cx);
                self.thumbnails
                    .update_screenshots(entries, &changed_paths, cx);
                self.update_screenshot_details(entries, same_scope, screenshot_layout_changed, cx);
                if same_scope && ready && change != Presentation::Layout {
                    return;
                }
            }
            Ok(Snapshot::Servers(servers, revision)) => {
                let key = self.last_servers_signature.clone();
                let same_scope = key.is_some() && self.visible_servers_key == key;
                self.visible_servers_key = key;
                self.server_scope_revision = Some(revision.clone());
                let state = cx.global::<ManagePageState>();
                if same_scope
                    && state.servers_loaded
                    && !state.servers_loading
                    && state.servers_error.is_none()
                    && state.servers == *servers
                {
                    return;
                }
            }
            Ok(Snapshot::Users(users)) => {
                let state = cx.global::<ManagePageState>();
                if Arc::ptr_eq(&state.gdk_users, users)
                    && !state.gdk_users_loading
                    && state.gdk_users_error.is_none()
                {
                    return;
                }
            }
            Ok(Snapshot::Config(config)) => {
                let state = cx.global::<ManagePageState>();
                if state.version_config == **config
                    && !state.version_config_loading
                    && state.version_config_error.is_none()
                {
                    return;
                }
            }
            Err(_) if kind == Kind::Mod => self.mod_scope_revision = None,
            Err(_) if kind == Kind::Server => self.server_scope_revision = None,
            _ => {}
        }
        cx.update_global(|state: &mut ManagePageState, cx| {
            let error = result
                .as_ref()
                .err()
                .map(|error| SharedString::from(error.as_str()));
            match (kind, result.ok()) {
                (Kind::Config, value) => {
                    state.version_config_loading = false;
                    state.version_config_error = error;
                    if let Some(Snapshot::Config(config)) = value {
                        state.version_config = (*config).clone();
                    }
                }
                (Kind::Users, value) => {
                    state.gdk_users_loading = false;
                    state.gdk_users_error = error;
                    state.gdk_users = match value {
                        Some(Snapshot::Users(users)) => users,
                        _ => Arc::from([]),
                    };
                    let active = crate::ui::components::gdk_player::active_xuid(cx);
                    if state.gdk_users_error.is_none()
                        && state.selected().is_some_and(ManagedVersionEntry::is_gdk)
                        && let Some(xuid) = active
                    {
                        state.include_player(xuid);
                    }
                    if !state.selected_gdk_user.as_ref().is_some_and(|selected| {
                        state
                            .gdk_users
                            .iter()
                            .any(|user| &user.folder_name == selected)
                    }) {
                        let preferred = active
                            .and_then(|xuid| state.account_folder(xuid))
                            .or_else(|| preferred_gdk_user(&state.gdk_users, state.tab));
                        if state.selected_gdk_user != preferred {
                            state.selected_asset_keys.clear();
                            state.asset_selection_mode = false;
                        }
                        state.selected_gdk_user = preferred;
                    }
                }
                (Kind::Screenshot, value) => {
                    if screenshot_layout_changed {
                        state.screenshots_layout_revision =
                            state.screenshots_layout_revision.wrapping_add(1);
                    }
                    state.screenshots_loading = false;
                    state.screenshots_loaded = true;
                    state.screenshots_error = error;
                    state.screenshots = match value {
                        Some(Snapshot::Screenshots(screenshots)) => screenshots,
                        _ => Arc::from([]),
                    };
                }
                (Kind::Server, value) => {
                    state.servers_loading = false;
                    state.servers_loaded = true;
                    state.servers_error = error;
                    state.servers = match value {
                        Some(Snapshot::Servers(servers, _)) => servers,
                        _ => Arc::from([]),
                    };
                    state.server_motd = Arc::new(HashMap::new());
                    state.server_motd_loading = false;
                    state.server_motd_request_id = state.server_motd_request_id.wrapping_add(1);
                }
                (_, value) => {
                    if asset_layout_changed {
                        state.assets_layout_revision = state.assets_layout_revision.wrapping_add(1);
                    }
                    state.assets_loading = false;
                    state.assets_loaded = true;
                    state.assets_error = error;
                    state.assets = match value {
                        Some(Snapshot::Assets(assets) | Snapshot::Mods(assets, _)) => assets,
                        _ => Arc::from([]),
                    };
                    state
                        .selected_asset_keys
                        .retain(|key| state.assets.iter().any(|asset| &asset.key == key));
                }
            }
        });
        if self.asset_watch.key().is_some_and(|key| key.kind() == kind)
            && let Some(hook) = self.asset_watch.resource()
        {
            hook.rebind();
        }
    }

    pub(super) fn refresh_server_motds(&mut self, cx: &mut Context<Self>) {
        let servers = cx
            .global::<ManagePageState>()
            .servers
            .iter()
            .map(ManageServerMotdTarget::from)
            .collect();
        self.request_server_motds(servers, cx);
    }

    pub(super) fn request_server_motds(
        &mut self,
        servers: Vec<ManageServerMotdTarget>,
        cx: &mut Context<Self>,
    ) {
        if servers.is_empty() {
            cx.update_global(|state: &mut ManagePageState, _cx| {
                state.server_motd = Arc::new(HashMap::new());
                state.server_motd_loading = false;
                state.server_motd_request_id = state.server_motd_request_id.wrapping_add(1);
            });
            return;
        }

        let mut statuses = HashMap::new();
        let servers = servers
            .into_iter()
            .filter(|server| {
                let cached = data::cached_server_motd(server);
                let missing = cached.is_none();
                statuses.insert(
                    server.key.clone(),
                    cached.unwrap_or(ManageServerMotdStatus::Loading),
                );
                missing
            })
            .collect::<Vec<_>>();
        let request_id = cx.update_global(|state: &mut ManagePageState, _cx| {
            state.server_motd_loading = !servers.is_empty();
            state.server_motd_request_id = state.server_motd_request_id.wrapping_add(1);
            state.server_motd = Arc::new(statuses);
            state.server_motd_request_id
        });

        if servers.is_empty() {
            return;
        }
        let query_task = gpui_tokio::Tokio::spawn_result(cx, async move {
            Ok::<_, anyhow::Error>(data::query_server_motd_batch(servers).await)
        });
        cx.spawn(async move |_handle, cx| {
            let result = query_task.await?;
            cx.update_global(|state: &mut ManagePageState, _cx| {
                if state.server_motd_request_id != request_id {
                    return;
                }
                let mut motd = (*state.server_motd).clone();
                for (key, status) in result {
                    motd.insert(key, status);
                }
                state.server_motd = Arc::new(motd);
                state.server_motd_loading = false;
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}
