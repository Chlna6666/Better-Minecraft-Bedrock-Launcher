use gpui::{Entity, Global, SharedString};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod gdk_users;
pub use gdk_users::ManageGdkUser;
pub(super) use gdk_users::preferred_gdk_user;

use crate::core::minecraft::paths::{BuildType, Edition};
use crate::ui::components::input::InputState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManageTab {
    Overview,
    Map,
    Mod,
    ResourcePack,
    SkinPack,
    Cape,
    Server,
    Screenshot,
    Statistics,
    VersionSettings,
}

impl ManageTab {
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagePackSubtype {
    Resource,
    Behavior,
}

impl ManagePackSubtype {
    pub const fn index(self) -> usize {
        match self {
            Self::Resource => 0,
            Self::Behavior => 1,
        }
    }
}

// Tab-entry animations can contain a spring-based page transition and the statistics
// counter/chart tracks. Keep the presentation gate alive through completion without
// introducing calendar-index delays between visible chart bars.
const TAB_ANIMATION_WINDOW: Duration = Duration::from_millis(1_200);
const PACK_SUBTYPE_ANIMATION_WINDOW: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManageAssetSortKey {
    Name,
    Date,
    Size,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManageAssetKind {
    Mod,
    ResourcePack,
    SkinPack,
    Cape,
    Map,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManageVersionConfig {
    pub virtual_mods: std::collections::BTreeMap<String, String>,
    pub enable_debug_console: bool,
    pub enable_redirection: bool,
    pub game_data_directory: Option<std::path::PathBuf>,
    pub loader_mode: crate::core::version::settings::LoaderMode,
    pub editor_mode: bool,
    pub disable_mod_loading: bool,
    pub enable_cosmetics: bool,
    pub lock_mouse_on_launch: bool,
    pub unlock_mouse_hotkey: SharedString,
    pub reduce_pixels: i32,
    pub vanilla_skin_pack_redirect: Option<SharedString>,
    pub shortcut_silent_launch: bool,
}

impl Default for ManageVersionConfig {
    fn default() -> Self {
        Self {
            virtual_mods: Default::default(),
            enable_debug_console: false,
            enable_redirection: false,
            game_data_directory: None,
            loader_mode: Default::default(),
            editor_mode: false,
            disable_mod_loading: false,
            enable_cosmetics: true,
            lock_mouse_on_launch: false,
            unlock_mouse_hotkey: SharedString::from("ALT"),
            reduce_pixels: 20,
            vanilla_skin_pack_redirect: None,
            shortcut_silent_launch: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManageSkinPreviewEntry {
    pub display_name: SharedString,
    pub full_texture_path: SharedString,
    pub preview_path: Option<SharedString>,
    pub model_label: SharedString,
    pub geometry_path: Option<SharedString>,
    pub geometry_identifier: Option<SharedString>,
    pub base_pose_animation: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManageCapePreviewEntry {
    pub display_name: SharedString,
    pub texture_path: SharedString,
    pub elytra_texture_path: Option<SharedString>,
    pub preview_path: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManageAssetEntry {
    pub key: SharedString,
    pub folder_name: SharedString,
    pub display_name: SharedString,
    pub detail: Option<SharedString>,
    pub description: Option<SharedString>,
    pub file_path: SharedString,
    pub open_path: SharedString,
    pub icon_path: Option<SharedString>,
    pub(super) icon_digest: Option<u128>,
    pub world_revision: Option<bedrock_world::discover::WorldRevision>,
    pub(super) asset_revision: Option<Arc<super::snapshots::AssetRevision>>,
    pub modified_iso: Option<SharedString>,
    pub modified_label: Option<SharedString>,
    pub size_bytes: Option<u64>,
    pub size_label: Option<SharedString>,
    pub source: Option<SharedString>,
    pub edition: Option<SharedString>,
    pub gdk_user: Option<SharedString>,
    pub enabled: Option<bool>,
    pub mod_type: Option<SharedString>,
    pub inject_delay_ms: Option<u64>,
    pub resource_pack_count: Option<usize>,
    pub behavior_pack_count: Option<usize>,
    pub skin_count: Option<usize>,
    pub first_skin_full_texture_path: Option<SharedString>,
    pub first_skin_model_label: Option<SharedString>,
    pub skin_previews: Option<Arc<[ManageSkinPreviewEntry]>>,
    pub cape_previews: Option<Arc<[ManageCapePreviewEntry]>>,
    pub kind: ManageAssetKind,
}

impl ManageAssetEntry {
    /// The exact card image source, independent of the optional pack icon used
    /// in detail views.
    pub(super) fn primary_image_path(&self) -> Option<&SharedString> {
        match self.kind {
            ManageAssetKind::SkinPack => self
                .skin_previews
                .as_ref()
                .and_then(|items| items.first())
                .and_then(|item| item.preview_path.as_ref()),
            ManageAssetKind::Cape => self
                .cape_previews
                .as_ref()
                .and_then(|items| items.first())
                .map(|item| &item.preview_path),
            _ => None,
        }
        .or(self.icon_path.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ManageScreenshotEntry {
    pub key: SharedString,
    pub image_path: SharedString,
    pub(super) asset_revision: Option<Arc<super::snapshots::AssetRevision>>,
    pub folder_path: SharedString,
    pub file_name: SharedString,
    pub capture_time_iso: Option<SharedString>,
    pub capture_time_label: Option<SharedString>,
    pub modified_iso: Option<SharedString>,
    pub modified_label: Option<SharedString>,
    pub size_bytes: Option<u64>,
    pub size_label: Option<SharedString>,
    pub gdk_user: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManageServerEntry {
    pub key: SharedString,
    pub index: usize,
    pub name: SharedString,
    pub address: SharedString,
    pub port: u16,
    pub file_path: SharedString,
    pub line_number: usize,
}

#[derive(Clone, Debug)]
pub struct ManageServerMotdTarget {
    pub key: SharedString,
    pub address: SharedString,
    pub port: u16,
}

impl From<&ManageServerEntry> for ManageServerMotdTarget {
    fn from(entry: &ManageServerEntry) -> Self {
        Self {
            key: entry.key.clone(),
            address: entry.address.clone(),
            port: entry.port,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ManageServerMotd {
    pub line_1: SharedString,
    pub line_2: Option<SharedString>,
    pub version: Option<SharedString>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub latency_ms: Option<u128>,
}

#[derive(Clone, Debug)]
pub enum ManageServerMotdStatus {
    Loading,
    Online(ManageServerMotd),
    Offline(SharedString),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibrarySort {
    #[default]
    Recent,
    Name,
    PlayTime,
}

#[derive(Clone, Copy)]
pub(crate) enum InstanceAction {
    Settings,
    Rename,
    OpenFolder,
    Shortcut,
    Remove,
}

#[derive(Clone)]
pub struct ManagePageState {
    pub(crate) pending_instance_action: Option<(SharedString, InstanceAction)>,
    pub(crate) enter_from_home: bool,
    pub(crate) library_sort: LibrarySort,
    pub tab: ManageTab,
    pub tab_anim_seq: u64,
    pub tab_anim_from: ManageTab,
    pub tab_anim_started_at: Option<Instant>,
    pub versions_revision: u64,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<SharedString>,
    pub versions: Arc<[ManagedVersionEntry]>,
    // Shares the parsed source allocation, allowing projection reuse without
    // copying the source catalog or storing process-global pointer caches.
    pub(crate) versions_source: Arc<[crate::core::version::launch_versions::LaunchVersionEntry]>,
    pub selected_folder: Option<SharedString>,
    // The automatically suggested first entry may change after the warm catalog
    // acquires history. An explicit choice instead follows the exact instance.
    pub(crate) picked_path: Option<SharedString>,
    pub search_input: Option<Entity<InputState>>,
    pub search_query: SharedString,

    pub asset_search_query: SharedString,
    pub pack_subtype: ManagePackSubtype,
    pub pack_subtype_anim_seq: u64,
    pub pack_subtype_anim_from: ManagePackSubtype,
    pub pack_subtype_anim_started_at: Option<Instant>,
    pub asset_sort_key: ManageAssetSortKey,
    pub asset_sort_desc: bool,
    pub selected_asset_keys: Vec<SharedString>,
    pub(super) asset_selection_mode: bool,

    pub version_config: ManageVersionConfig,
    pub version_config_loading: bool,
    pub version_config_error: Option<SharedString>,
    pub version_config_request_id: u64,

    pub gdk_users: Arc<[ManageGdkUser]>,
    pub selected_gdk_user: Option<SharedString>,
    pub gdk_users_loading: bool,
    pub gdk_users_error: Option<SharedString>,
    pub gdk_users_request_id: u64,

    pub assets: Arc<[ManageAssetEntry]>,
    pub(super) assets_layout_revision: u64,
    pub assets_loaded: bool,
    pub assets_loading: bool,
    pub assets_error: Option<SharedString>,
    pub assets_request_id: u64,

    pub screenshot_search_query: SharedString,
    pub screenshots: Arc<[ManageScreenshotEntry]>,
    pub(super) screenshots_layout_revision: u64,
    pub screenshots_loaded: bool,
    pub screenshots_loading: bool,
    pub screenshots_error: Option<SharedString>,
    pub screenshots_request_id: u64,

    pub server_search_query: SharedString,
    pub servers: Arc<[ManageServerEntry]>,
    pub servers_loaded: bool,
    pub servers_loading: bool,
    pub servers_error: Option<SharedString>,
    pub servers_request_id: u64,
    pub server_motd: Arc<HashMap<SharedString, ManageServerMotdStatus>>,
    pub server_motd_loading: bool,
    pub server_motd_request_id: u64,
}

impl ManagePageState {
    pub(crate) fn select_tab(&mut self, tab: ManageTab) -> bool {
        if self.tab == tab {
            return false;
        }

        self.tab_anim_from = self.tab;
        self.tab_anim_seq = self.tab_anim_seq.wrapping_add(1);
        let now = Instant::now();
        self.tab_anim_started_at = Some(now);
        self.tab = tab;
        self.asset_selection_mode = false;
        self.selected_asset_keys.clear();
        match tab {
            ManageTab::Map | ManageTab::Screenshot => {
                self.asset_sort_key = ManageAssetSortKey::Date;
                self.asset_sort_desc = true;
            }
            ManageTab::Overview
            | ManageTab::Statistics
            | ManageTab::Mod
            | ManageTab::ResourcePack
            | ManageTab::SkinPack
            | ManageTab::Cape
            | ManageTab::Server
            | ManageTab::VersionSettings => {
                self.asset_sort_key = ManageAssetSortKey::Name;
                self.asset_sort_desc = false;
            }
        }
        true
    }

    pub(crate) fn selected(&self) -> Option<&ManagedVersionEntry> {
        let folder = self.selected_folder.as_ref()?;
        self.versions.iter().find(|entry| {
            entry.folder == *folder && self.picked_path.as_ref().is_none_or(|p| p == &entry.path)
        })
    }

    pub(crate) fn reconcile_picker_selection(&mut self) {
        if self.picked_path.is_some() && (self.selected().is_some() || self.loading) {
            return;
        }
        self.picked_path = None;
        self.selected_folder = self.versions.first().map(|entry| entry.folder.clone());
    }

    pub(crate) fn select(&mut self, folder: &SharedString, path: &SharedString) -> bool {
        if !self
            .versions
            .iter()
            .any(|v| v.folder == *folder && v.path == *path)
        {
            return false;
        }
        let changed = self.selected().is_none_or(|current| &current.path != path);
        self.picked_path = Some(path.clone());
        if changed {
            self.selected_folder = Some(folder.clone());
            self.asset_selection_mode = false;
            self.selected_asset_keys.clear();
            self.tab_anim_from = self.tab;
            self.tab_anim_started_at = Some(Instant::now());
            self.pack_subtype_anim_from = self.pack_subtype;
            self.pack_subtype_anim_started_at = None;
        }
        true
    }

    pub(super) fn selected_instance_revision(&self) -> ManagedInstanceRevision {
        let selected = self.selected();
        ManagedInstanceRevision {
            folder: selected.map(|version| version.folder.clone()),
            path: selected.map(|version| version.path.clone()),
            layout: selected.map(|version| (version.build_type(), version.edition())),
        }
    }

    pub(super) fn tab_animation_active(&self, now: Instant) -> bool {
        self.tab_anim_seq != 0
            && self.tab_anim_from != self.tab
            && self.tab_anim_started_at.is_some_and(|started_at| {
                now.saturating_duration_since(started_at) <= TAB_ANIMATION_WINDOW
            })
    }

    pub(super) fn pack_subtype_animation_active(&self, now: Instant) -> bool {
        self.tab == ManageTab::ResourcePack
            && self.pack_subtype_anim_seq != 0
            && self.pack_subtype_anim_from != self.pack_subtype
            && self.pack_subtype_anim_started_at.is_some_and(|started_at| {
                now.saturating_duration_since(started_at) <= PACK_SUBTYPE_ANIMATION_WINDOW
            })
    }

    pub fn has_transient_requests(&self) -> bool {
        self.loading
            || self.version_config_loading
            || self.gdk_users_loading
            || self.assets_loading
            || self.screenshots_loading
            || self.servers_loading
            || self.server_motd_loading
    }

    pub fn reset_transient_requests(&mut self) {
        self.tab_anim_started_at = None;
        self.pack_subtype_anim_started_at = None;
        self.loading = false;
        self.version_config_loading = false;
        self.gdk_users_loading = false;
        self.assets_loading = false;
        self.screenshots_loading = false;
        self.servers_loading = false;
        self.server_motd_loading = false;

        self.version_config_request_id = self.version_config_request_id.wrapping_add(1);
        self.gdk_users_request_id = self.gdk_users_request_id.wrapping_add(1);
        self.assets_request_id = self.assets_request_id.wrapping_add(1);
        self.screenshots_request_id = self.screenshots_request_id.wrapping_add(1);
        self.servers_request_id = self.servers_request_id.wrapping_add(1);
        self.server_motd_request_id = self.server_motd_request_id.wrapping_add(1);
    }

    pub fn has_releasable_route_state(&self) -> bool {
        self.search_input.is_some()
            || self.has_transient_requests()
            || self.asset_selection_mode
            || !self.selected_asset_keys.is_empty()
            || self.selected_asset_keys.capacity() != 0
            || !self.gdk_users.is_empty()
            || self.gdk_users_error.is_some()
            || self.assets_loaded
            || !self.assets.is_empty()
            || self.assets_error.is_some()
            || self.screenshots_loaded
            || !self.screenshots.is_empty()
            || self.screenshots_error.is_some()
            || self.servers_loaded
            || !self.servers.is_empty()
            || self.servers_error.is_some()
            || !self.server_motd.is_empty()
            || self.server_motd.capacity() != 0
    }

    pub fn release_route_state(&mut self) {
        self.reset_transient_requests();
        self.selected_asset_keys = Vec::new();
        self.asset_selection_mode = false;
        self.gdk_users = Arc::from([]);
        self.gdk_users_error = None;
        self.assets = Arc::from([]);
        self.assets_layout_revision = self.assets_layout_revision.wrapping_add(1);
        self.assets_loaded = false;
        self.assets_error = None;
        self.screenshots = Arc::from([]);
        self.screenshots_layout_revision = self.screenshots_layout_revision.wrapping_add(1);
        self.screenshots_loaded = false;
        self.screenshots_error = None;
        self.servers = Arc::from([]);
        self.servers_loaded = false;
        self.servers_error = None;
        self.server_motd = Arc::new(HashMap::new());
    }
}

impl Default for ManagePageState {
    fn default() -> Self {
        Self {
            pending_instance_action: None,
            enter_from_home: false,
            library_sort: LibrarySort::Recent,
            tab: ManageTab::Overview,
            tab_anim_seq: 0,
            tab_anim_from: ManageTab::Overview,
            tab_anim_started_at: None,
            versions_revision: 0,
            loaded: false,
            loading: false,
            error: None,
            versions: Arc::<[ManagedVersionEntry]>::from(Vec::new()),
            versions_source: Arc::default(),
            selected_folder: None,
            picked_path: None,
            search_input: None,
            search_query: SharedString::from(""),
            asset_search_query: SharedString::from(""),
            pack_subtype: ManagePackSubtype::Resource,
            pack_subtype_anim_seq: 0,
            pack_subtype_anim_from: ManagePackSubtype::Resource,
            pack_subtype_anim_started_at: None,
            asset_sort_key: ManageAssetSortKey::Name,
            asset_sort_desc: false,
            selected_asset_keys: Vec::new(),
            asset_selection_mode: false,
            version_config: ManageVersionConfig::default(),
            version_config_loading: false,
            version_config_error: None,
            version_config_request_id: 0,
            gdk_users: Arc::<[ManageGdkUser]>::from(Vec::new()),
            selected_gdk_user: None,
            gdk_users_loading: false,
            gdk_users_error: None,
            gdk_users_request_id: 0,
            assets: Arc::<[ManageAssetEntry]>::from(Vec::new()),
            assets_layout_revision: 0,
            assets_loaded: false,
            assets_loading: false,
            assets_error: None,
            assets_request_id: 0,
            screenshot_search_query: SharedString::from(""),
            screenshots: Arc::<[ManageScreenshotEntry]>::from(Vec::new()),
            screenshots_layout_revision: 0,
            screenshots_loaded: false,
            screenshots_loading: false,
            screenshots_error: None,
            screenshots_request_id: 0,
            server_search_query: SharedString::from(""),
            servers: Arc::<[ManageServerEntry]>::from(Vec::new()),
            servers_loaded: false,
            servers_loading: false,
            servers_error: None,
            servers_request_id: 0,
            server_motd: Arc::new(HashMap::new()),
            server_motd_loading: false,
            server_motd_request_id: 0,
        }
    }
}

impl Global for ManagePageState {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ManagedInstanceRevision {
    pub(super) folder: Option<SharedString>,
    pub(super) path: Option<SharedString>,
    pub(super) layout: Option<(BuildType, Edition)>,
}

#[cfg(test)]
mod tests {
    use gpui::SharedString;

    use super::{ManageAssetEntry, ManageAssetKind, ManagePageState, ManageScreenshotEntry};
    use std::sync::Arc;

    #[test]
    fn reset_transient_requests_clears_loading_and_invalidates_results() {
        let mut state = ManagePageState {
            loading: true,
            version_config_loading: true,
            gdk_users_loading: true,
            assets_loading: true,
            screenshots_loading: true,
            servers_loading: true,
            server_motd_loading: true,
            version_config_request_id: 10,
            gdk_users_request_id: 20,
            assets_request_id: 30,
            screenshots_request_id: 40,
            servers_request_id: 50,
            server_motd_request_id: 60,
            ..ManagePageState::default()
        };

        state.reset_transient_requests();

        assert!(!state.has_transient_requests());
        assert_eq!(state.version_config_request_id, 11);
        assert_eq!(state.gdk_users_request_id, 21);
        assert_eq!(state.assets_request_id, 31);
        assert_eq!(state.screenshots_request_id, 41);
        assert_eq!(state.servers_request_id, 51);
        assert_eq!(state.server_motd_request_id, 61);
    }

    #[test]
    fn release_route_state_drops_loaded_instance_snapshots() {
        let mut state = ManagePageState::default();
        let assets: Arc<[ManageAssetEntry]> = vec![ManageAssetEntry {
            key: SharedString::from("asset"),
            folder_name: SharedString::from("folder"),
            display_name: SharedString::from("Asset"),
            detail: None,
            description: None,
            file_path: SharedString::from("asset_path"),
            open_path: SharedString::from("asset_path"),
            icon_path: None,
            icon_digest: None,
            world_revision: None,
            asset_revision: None,
            modified_iso: None,
            modified_label: None,
            size_bytes: None,
            size_label: None,
            source: None,
            edition: None,
            gdk_user: None,
            enabled: None,
            mod_type: None,
            inject_delay_ms: None,
            resource_pack_count: None,
            behavior_pack_count: None,
            skin_count: None,
            first_skin_full_texture_path: None,
            first_skin_model_label: None,
            skin_previews: None,
            cape_previews: None,
            kind: ManageAssetKind::Mod,
        }]
        .into();
        let assets_weak = Arc::downgrade(&assets);
        state.assets = assets;
        state.assets_loaded = true;
        let screenshots: Arc<[ManageScreenshotEntry]> = vec![ManageScreenshotEntry {
            key: SharedString::from("screenshot"),
            image_path: SharedString::from("image"),
            asset_revision: None,
            folder_path: SharedString::from("folder"),
            file_name: SharedString::from("image.png"),
            capture_time_iso: None,
            capture_time_label: None,
            modified_iso: None,
            modified_label: None,
            size_bytes: None,
            size_label: None,
            gdk_user: None,
        }]
        .into();
        let screenshots_weak = Arc::downgrade(&screenshots);
        state.screenshots = screenshots;
        state.screenshots_loaded = true;
        state.selected_folder = Some(SharedString::from("folder"));
        state.loaded = true;

        assert!(state.has_releasable_route_state());
        state.release_route_state();

        assert!(assets_weak.upgrade().is_none());
        assert!(screenshots_weak.upgrade().is_none());
        assert!(!state.assets_loaded);
        assert!(!state.screenshots_loaded);
        assert!(state.assets.is_empty());
        assert!(state.screenshots.is_empty());
        assert!(state.loaded);
        assert_eq!(state.selected_folder.as_deref(), Some("folder"));
        assert!(!state.has_releasable_route_state());
    }

    #[test]
    fn explicit_instance_selection_survives_reordering_not_removal() {
        let entry = |path: &'static str| super::ManagedVersionEntry {
            folder: "Shared title".into(),
            name: "Minecraft".into(),
            version: "1.26".into(),
            manifest_version: "1.26".into(),
            path: path.into(),
            kind: "GDK".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Arc::default(),
        };
        let (a, b) = (entry("root/a"), entry("root/b"));
        let mut state = ManagePageState {
            versions: Arc::from([a.clone(), b.clone()]),
            ..Default::default()
        };
        state.reconcile_picker_selection();
        assert_eq!(state.selected().unwrap().path, a.path);
        state.versions = Arc::from([b.clone(), a.clone()]);
        state.reconcile_picker_selection();
        assert_eq!(state.selected().unwrap().path, b.path); // provisional selection follows rank
        assert!(state.select(&a.folder, &a.path));
        state.reconcile_picker_selection();
        assert_eq!(state.selected().unwrap().path, a.path); // explicit selection follows identity
        state.versions = Arc::from([b.clone()]);
        state.reconcile_picker_selection();
        assert_eq!(state.selected().unwrap().path, b.path);
        assert!(state.picked_path.is_none());
    }

    #[test]
    fn catalog_refresh_does_not_change_selected_instance_identity() {
        let mut state = ManagePageState {
            selected_folder: Some(SharedString::from("26.12")),
            versions: Arc::from([super::ManagedVersionEntry {
                folder: "26.12".into(),
                name: "Minecraft".into(),
                version: "26.12".into(),
                manifest_version: "26.12".into(),
                path: "versions/26.12".into(),
                kind: "GDK".into(),
                icon_path: None,
                mod_loaders: Arc::from([]),
                game_info: Arc::default(),
            }]),
            versions_revision: 7,
            ..ManagePageState::default()
        };
        let previous = state.selected_instance_revision();
        assert_eq!(previous.path.as_deref(), Some("versions/26.12"));

        state.versions_revision = 8;

        assert_eq!(state.selected_instance_revision(), previous);
    }
}

#[derive(Clone, Debug)]
pub struct ManagedModLoader {
    pub id: SharedString,
    pub name: SharedString,
    pub version: SharedString,
}

#[derive(Clone, Debug)]
pub struct ManagedVersionEntry {
    pub folder: SharedString,
    pub name: SharedString,
    pub version: SharedString,
    pub manifest_version: SharedString,
    pub path: SharedString,
    pub kind: SharedString,
    pub icon_path: Option<SharedString>,
    pub mod_loaders: Arc<[ManagedModLoader]>,
    pub game_info: Arc<crate::core::version::game_info::GameInfo>,
}

impl ManagedVersionEntry {
    pub(crate) fn launch(&self, args: Option<SharedString>, cx: &mut gpui::App) {
        let _ = crate::ui::hooks::launcher::start(self.launch_descriptor(args), cx);
    }

    pub(super) fn launch_descriptor(
        &self,
        args: Option<SharedString>,
    ) -> crate::ui::hooks::launcher::LaunchVersionDescriptor {
        crate::ui::hooks::launcher::LaunchVersionDescriptor {
            folder: self.folder.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            kind: self.kind.clone(),
            path: self.path.clone(),
            launch_args: args,
        }
    }

    pub(crate) fn subtitle(&self) -> SharedString {
        format!("{} · {}", self.version, self.kind.to_ascii_uppercase()).into()
    }

    pub fn build_type(&self) -> BuildType {
        if self.kind.eq_ignore_ascii_case("gdk") {
            BuildType::Gdk
        } else {
            BuildType::Uwp
        }
    }

    pub fn edition(&self) -> Edition {
        if self.name.contains("Preview") || self.name.contains("Beta") {
            Edition::Preview
        } else {
            Edition::Release
        }
    }

    pub fn is_gdk(&self) -> bool {
        self.build_type() == BuildType::Gdk
    }

    pub fn is_preview(&self) -> bool {
        self.edition() == Edition::Preview
    }

    pub fn display_name(&self) -> SharedString {
        if !self.folder.is_empty() {
            return self.folder.clone();
        }
        if !self.name.is_empty() {
            return self.name.clone();
        }
        if !self.version.is_empty() {
            return self.version.clone();
        }
        SharedString::from("Unknown")
    }
}

impl ManagePageState {
    pub(super) fn account_folder(&self, xuid: u64) -> Option<SharedString> {
        self.gdk_users
            .iter()
            .find(|user| user.directory_evidence.matches(xuid))
            .map(|user| user.folder_name.clone())
    }

    // An account may already have remote saves before its first local launch.
    // Represent the empty directory in the picker without creating it on disk.
    pub(super) fn include_player(&mut self, xuid: u64) {
        use crate::core::minecraft::player_directory;
        let folder = player_directory::folder_id(xuid).to_string();
        if self
            .gdk_users
            .iter()
            .any(|user| user.folder_name.as_ref() == folder)
        {
            return;
        }
        let mut users = self.gdk_users.to_vec();
        users.push(ManageGdkUser {
            directory_evidence: player_directory::Evidence::new(
                &folder,
                player_directory::RecordedXuid::Value(xuid),
            ),
            folder_name: folder.into(),
            has_worlds: false,
            has_screenshots: false,
            has_servers: false,
            last_modified: None,
        });
        self.gdk_users = users.into();
    }
}

pub(crate) fn follow_account(xuid: u64, cx: &mut gpui::App) {
    use gpui::BorrowAppContext as _;
    let Some(state) = cx.try_global::<ManagePageState>() else {
        return;
    };
    if !state.selected().is_some_and(ManagedVersionEntry::is_gdk) {
        return;
    }
    cx.update_global(|state: &mut ManagePageState, _| {
        state.include_player(xuid);
        let folder = state.account_folder(xuid);
        if state.selected_gdk_user == folder {
            return;
        }
        state.selected_gdk_user = folder;
        state.selected_asset_keys.clear();
        state.asset_selection_mode = false;
    });
}
