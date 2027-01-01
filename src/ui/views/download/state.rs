use gpui::{
    App, BoundedImageCache, Entity, Global, ScrollHandle, SharedString, Task, WeakEntity, point, px,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ui::components::html_renderer::{HtmlDocument, HtmlRenderOptions};
use crate::ui::components::input::InputState;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadTab {
    Game,
    ResourcePack,
    Mod,
    Plugin,
}

impl DownloadTab {
    pub const fn index(self) -> usize {
        match self {
            Self::Game => 0,
            Self::ResourcePack => 1,
            Self::Mod => 2,
            Self::Plugin => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceCategory {
    All,
    Addon,
    Map,
    Skin,
    Texture,
    Script,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceViewMode {
    List,
    Grid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadChannelFilter {
    All,
    Release,
    Beta,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadLoaderFilter {
    All,
    Vanilla,
    LeviLamina,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameDialogKind {
    ConfirmDownload,
    LocalActions,
    ConfirmDelete,
}

#[derive(Clone, Debug)]
pub struct GameDialogState {
    pub(crate) icon: Option<&'static str>,
    pub(crate) choosing_icon: bool,
    pub architecture: crate::core::minecraft::package_architecture::PackageArchitecture,
    pub kind: GameDialogKind,
    pub version: SharedString,
    pub package_id: SharedString,
    pub version_type: i32,
    pub md5: Option<SharedString>,
    pub is_gdk: bool,
    pub file_name: SharedString,
    pub local_path: Option<SharedString>,
    pub(crate) cache_policy: crate::core::minecraft::game_package::CachePolicy,
    pub(crate) import_after: Option<ImportAfterInstall>,
}

impl GameDialogState {
    pub(super) fn levilamina_versions(
        &self,
        support: &crate::core::levilamina::support::Database,
    ) -> Vec<String> {
        if self.architecture == crate::core::minecraft::package_architecture::PackageArchitecture::X64 && self.is_gdk && self.version_type == 0 {
            support.loader_versions(self.version.as_ref())
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ImportAfterInstall {
    pub(crate) content: crate::core::minecraft::install::ContentImport,
    pub(crate) launch: bool,
}

#[derive(Clone, Debug)]
pub struct GameDialogCdnResult {
    pub sample_ms: u64,
    pub base: SharedString,
    pub url: SharedString,
    pub latency_ms: Option<u64>,
    pub error: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRemoteVersion {
    pub architecture: crate::core::minecraft::package_architecture::PackageArchitecture,
    pub date: Option<SharedString>,
    pub package_version: Option<SharedString>,
    pub version: SharedString,
    pub package_id: SharedString,
    pub version_type: i32,
    pub build_type: SharedString,
    pub archival_status: Option<i32>,
    pub meta_present: bool,
    pub md5: Option<SharedString>,
    pub is_gdk: bool,
}

impl DownloadRemoteVersion {
    pub(crate) fn catalog_key(&self) -> (SharedString, i32, bool, SharedString) {
        (self.version.clone(), self.version_type, self.is_gdk, self.package_id.clone())
    }
}

#[derive(Clone, Debug)]
pub struct DownloadOperation {
    pub package_id: SharedString,
    pub file_name: SharedString,
    pub task_id: SharedString,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ModSort {
    Name,
    #[default]
    Stars,
    Downloads,
    Updated,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ModDetailState {
    #[default]
    Idle,
    Loading,
    Ready,
    Error,
}

#[derive(Default)]
pub(crate) enum ModReadmeState {
    #[default]
    Idle,
    Loading,
    Ready {
        document: Arc<crate::ui::components::markdown::Document>,
        items: Arc<Vec<crate::ui::components::markdown::Item>>,
        list_state: gpui::ListState,
    },
    Error(SharedString),
}

impl ModReadmeState {
    pub(crate) fn phase(&self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Loading => 1,
            Self::Ready { .. } => 2,
            Self::Error(_) => 3,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LeviLaminaModInstallTarget {
    pub(crate) path: SharedString,
    pub(crate) game_version: SharedString,
    pub(crate) loader_version: SharedString,
    pub(crate) label: SharedString,
    /// None means the local registration query failed; an empty vector
    /// means no registered variant of this project was found.
    pub(crate) registrations: Option<Vec<crate::core::levilamina::PackageRegistration>>,
}

#[derive(Clone, Debug)]
pub struct CurseForgeCategoryEntry {
    pub id: i32,
    pub name: SharedString,
    pub slug: SharedString,
    pub icon_url: Option<SharedString>,
    pub is_class: bool,
    pub class_id: Option<i32>,
    pub parent_category_id: Option<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurseForgeModEntry {
    pub id: i32,
    pub name: SharedString,
    pub summary: Option<SharedString>,
    pub author_names: Vec<SharedString>,
    pub logo_url: Option<SharedString>,
    pub download_count: f64,
    pub date_modified: SharedString,
    pub class_id: Option<i32>,
    pub category_ids: Vec<i32>,
}

#[derive(Clone, Debug)]
pub struct CurseForgeFileEntry {
    pub id: i32,
    pub display_name: SharedString,
    pub file_name: SharedString,
    pub file_length: u64,
    pub download_url: Option<SharedString>,
    pub game_versions: Vec<SharedString>,
    pub file_date: SharedString,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurseForgeInstallStage {
    Idle,
    LoadingFiles,
    Error,
}

pub struct DownloadPageState {
    pub tab: DownloadTab,
    pub(super) plugin_catalog: super::plugins::State,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<SharedString>,
    pub versions: Vec<DownloadRemoteVersion>,
    pub local_path_by_package: HashMap<SharedString, SharedString>,
    pub local_files: HashSet<SharedString>,
    pub operations_by_package: HashMap<SharedString, DownloadOperation>,
    pub task_snapshots: HashMap<Arc<str>, Arc<crate::tasks::task_manager::TaskSnapshot>>,
    pub force_refresh_next: bool,
    pub versions_request_id: u64,
    pub(crate) versions_revision: u64,
    pub(crate) versions_clock: super::catalog::cache::RefreshClock,
    pub(crate) versions_source: String,
    pub downloads_index_loaded: bool,
    pub downloads_index_loading: bool,
    pub downloads_index_request_id: u64,
    pub search_input: Option<Entity<InputState>>,
    pub search_query: SharedString,
    pub(super) catalog_searches: [SharedString; 4],
    pub(super) mod_catalog_filters_open: bool,
    pub(super) page_turns: [Option<super::catalog::PageTurn>; 4],
    pub channel_filter: DownloadChannelFilter,
    pub loader_filter: DownloadLoaderFilter,
    pub sort_by_date: bool,
    pub page_index: usize,
    pub page_size: usize,
    pub(super) game_page_anchor: Option<usize>,
    pub(crate) page_jump: Option<Entity<super::page_jump::PageJumpView>>,
    pub game_dialog: Option<GameDialogState>,
    pub game_detail: Option<DownloadRemoteVersion>,
    pub game_dialog_input: Option<Entity<InputState>>,
    pub game_dialog_folder_input: Option<Entity<InputState>>,
    pub(crate) game_dialog_scroll: ScrollHandle,
    pub(crate) game_dialog_install_parent: Option<std::path::PathBuf>,
    pub(crate) game_dialog_data_location: crate::core::minecraft::paths::GameDataLocation,
    pub(crate) game_dialog_keep_package: bool,
    /// (package URL, version label) used to probe the same real CDN
    /// endpoints that serve a normal GDK install.
    pub game_catalog_cdn_sample: Option<(SharedString, SharedString)>,
    pub(crate) game_preferred_cdn_base: Option<SharedString>,
    pub game_dialog_cdn_loading: bool,
    pub game_dialog_cdn_request_id: u64,
    pub game_dialog_cdn_error: Option<SharedString>,
    pub game_dialog_cdn_results: Vec<GameDialogCdnResult>,
    pub game_dialog_selected_cdn_base: Option<SharedString>,
    pub game_dialog_cdn_expanded: bool,
    pub game_dialog_loader_mode: crate::core::version::settings::LoaderMode,
    // BLoader preference, preserved while switching to direct loading or vanilla.
    pub game_dialog_install_levilamina: bool,
    pub game_dialog_selected_levilamina_version: SharedString,
    pub levilamina_support_loaded: bool,
    pub levilamina_support_loading: bool,
    pub levilamina_support_error: Option<SharedString>,
    pub levilamina_support: crate::core::levilamina::support::Database,
    pub game_rows_scroll: ScrollHandle,
    pub curseforge_sidebar_scroll: ScrollHandle,
    pub curseforge_results_scroll: ScrollHandle,
    pub curseforge_mod_page_scroll: ScrollHandle,
    pub resource_category: ResourceCategory,
    pub(super) catalog_view_modes: [ResourceViewMode; 4],
    pub curseforge_loaded: bool,
    pub curseforge_loading: bool,
    pub curseforge_metadata_request_id: u64,
    pub curseforge_error: Option<SharedString>,
    pub curseforge_categories: Vec<CurseForgeCategoryEntry>,
    pub curseforge_categories_revision: u64,
    pub curseforge_versions: Vec<SharedString>,
    pub curseforge_versions_loading: bool,
    pub curseforge_versions_error: Option<SharedString>,
    pub curseforge_versions_revision: u64,
    pub curseforge_versions_request_id: u64,
    pub curseforge_selected_root_id: Option<i32>,
    pub curseforge_selected_sub_id: Option<i32>,
    pub curseforge_selected_game_version: SharedString,
    pub curseforge_sort_field: i32,
    pub curseforge_sort_order: SharedString,
    pub curseforge_page_index: usize,
    pub curseforge_page_size: u32,
    pub curseforge_page_anchor: Option<usize>,
    pub curseforge_results_loading: bool,
    pub curseforge_results_error: Option<SharedString>,
    pub curseforge_mods: Vec<CurseForgeModEntry>,
    pub(super) curseforge_pages: super::curseforge::PageCache<CurseForgeModEntry>,
    pub curseforge_results_list_seq: u64,
    pub curseforge_total_count: Option<u32>,
    pub curseforge_has_more: bool,
    pub curseforge_last_query_key: SharedString,
    pub(super) curseforge_visible_query: SharedString,
    pub curseforge_view_epoch: u64,
    pub curseforge_results_epoch: u64,
    pub curseforge_results_abort_handle: Option<tokio::task::AbortHandle>,
    pub(super) curseforge_prefetch_abort: Option<tokio::task::AbortHandle>,
    pub(super) curseforge_prefetch_epoch: u64,
    pub(super) curseforge_prefetch_backoff: Option<std::time::Instant>,

    // 翻页时滚动重置标记：true 表示新数据加载完成后需要重置滚动条到顶部
    pub curseforge_pending_scroll_reset_to_top: bool,

    pub curseforge_invalidate_seq: u64,
    pub curseforge_invalidate_task: Option<Task<()>>,
    pub curseforge_page_commit_seq: u64,
    pub curseforge_page_commit_task: Option<Task<()>>,
    pub curseforge_pending_page_index: Option<usize>,
    pub(super) curseforge_failed_page_index: Option<usize>,
    pub curseforge_search_commit_seq: u64,
    pub curseforge_search_commit_task: Option<Task<()>>,
    pub curseforge_mod_page_open: bool,
    pub curseforge_mod_page_loading: bool,
    pub curseforge_mod_page_request_id: u64,
    pub curseforge_mod_page_error: Option<SharedString>,
    pub curseforge_mod_page_mod_id: Option<i32>,
    pub curseforge_mod_page_mod: Option<CurseForgeModEntry>,
    pub curseforge_mod_page_description_len: usize,
    pub curseforge_mod_page_document: Arc<HtmlDocument>,
    pub curseforge_mod_page_document_revision: u64,
    pub(crate) curseforge_share_import: Option<Entity<super::curseforge::ShareImport>>,
    pub curseforge_install_open: bool,
    pub curseforge_install_stage: CurseForgeInstallStage,
    pub curseforge_install_error: Option<SharedString>,
    pub curseforge_install_mod: Option<CurseForgeModEntry>,
    pub curseforge_install_files: Vec<CurseForgeFileEntry>,
    pub curseforge_install_files_request_id: u64,
    pub curseforge_install_selected_file_id: Option<i32>,
    pub curseforge_install_target_folder: Option<SharedString>,
    pub(super) levi_clock: super::catalog::cache::RefreshClock,
    pub(super) native_clock: super::catalog::cache::RefreshClock,
    pub levilauncher_loaded: bool,
    pub levilauncher_loading: bool,
    pub levilauncher_error: Option<SharedString>,
    pub levilauncher_catalog_revision: u64,
    pub levilauncher_all_mods: Vec<crate::core::levilamina::LeviLaminaModEntry>,
    pub levilauncher_selected_loader: SharedString,
    pub levilauncher_loader_versions: Vec<SharedString>,
    pub levilauncher_selected_loader_version: SharedString,
    pub levilauncher_sort: ModSort,
    pub levilauncher_sort_descending: bool,
    pub levilauncher_min_downloads: u64,
    pub levilauncher_min_stars: u32,
    pub levilauncher_page_index: usize,
    pub levilauncher_page_size: usize,
    pub(super) mod_page_anchor: Option<usize>,
    pub levilauncher_scroll: ScrollHandle,
    pub(crate) levilauncher_detail_scroll: ScrollHandle,
    pub(crate) levilauncher_install_scroll: ScrollHandle,
    pub(super) levilauncher_install_from_project: bool,
    pub(super) levilauncher_target_discovery_generation: u64,
    pub levilauncher_modal_open: bool,
    pub(crate) mod_image_cache: Option<WeakEntity<BoundedImageCache>>,
    pub(crate) levilauncher_readme_file: Option<SharedString>,
    pub(crate) levilauncher_readme_request: u64,
    pub(crate) levilauncher_readme: ModReadmeState,
    pub(super) levilauncher_readme_task: Option<gpui::Task<anyhow::Result<()>>>,
    pub(crate) levilauncher_detail_state: ModDetailState,
    pub(crate) levilauncher_targets_started: bool,
    pub levilauncher_selected_mod: Option<crate::core::levilamina::LeviLaminaModEntry>,
    pub levilauncher_selected_version: SharedString,
    pub levilauncher_install_target_path: Option<SharedString>,
    pub levilauncher_install_target_version: SharedString,
    pub levilauncher_install_targets: Vec<LeviLaminaModInstallTarget>,
    pub levilauncher_install_targets_loading: bool,
    pub levilauncher_install_targets_request_id: u64,
    pub levilauncher_install_busy: bool,
    pub levilauncher_install_error: Option<SharedString>,
    pub native_mods_loaded: bool,
    pub native_mods_loading: bool,
    pub native_mods_error: Option<SharedString>,
    pub native_mods: Vec<crate::core::native_mods::NativeModEntry>,
    pub(super) native_mod_project: Option<super::native::Project>,
    pub native_mod_modal_open: bool,
    pub native_mod_selected: Option<crate::core::native_mods::NativeModEntry>,
    pub native_mod_selected_file: SharedString,
    pub(crate) native_mod_versions: super::native::versions::VersionState,
    pub native_mod_target_path: Option<SharedString>,
    pub native_mod_target_version: SharedString,
    pub native_mod_install_busy: bool,
    pub native_mod_install_error: Option<SharedString>,
    pub tab_fade_started_at: Option<std::time::Instant>,
    pub tab_switch_revision: u64,
}

impl Default for DownloadPageState {
    fn default() -> Self {
        Self {
            tab: DownloadTab::Game,
            plugin_catalog: super::plugins::State::default(),
            loaded: false,
            loading: false,
            error: None,
            versions: Vec::new(),
            local_path_by_package: HashMap::new(),
            local_files: HashSet::new(),
            operations_by_package: HashMap::new(),
            task_snapshots: HashMap::new(),
            force_refresh_next: false,
            versions_request_id: 0,
            versions_revision: 0,
            versions_clock: Default::default(),
            versions_source: String::new(),
            downloads_index_loaded: false,
            downloads_index_loading: false,
            downloads_index_request_id: 0,
            search_input: None,
            search_query: SharedString::from(""),
            catalog_searches: std::array::from_fn(|_| SharedString::default()),
            mod_catalog_filters_open: false,
            page_turns: [None; 4],
            channel_filter: DownloadChannelFilter::Release,
            loader_filter: DownloadLoaderFilter::All,
            page_index: 0,
            sort_by_date: true,
            page_size: 6,
            game_page_anchor: None,
            page_jump: None,
            game_dialog: None,
            game_detail: None,
            game_dialog_input: None,
            game_dialog_folder_input: None,
            game_dialog_scroll: ScrollHandle::new(),
            game_dialog_install_parent: None,
            game_dialog_data_location: Default::default(),
            game_dialog_keep_package: true,
            game_catalog_cdn_sample: None,
            game_preferred_cdn_base: None,
            game_dialog_cdn_loading: false,
            game_dialog_cdn_request_id: 0,
            game_dialog_cdn_error: None,
            game_dialog_cdn_results: Vec::new(),
            game_dialog_selected_cdn_base: None,
            game_dialog_cdn_expanded: false,
            game_dialog_loader_mode: Default::default(),
            game_dialog_install_levilamina: false,
            game_dialog_selected_levilamina_version: SharedString::from(""),
            levilamina_support_loaded: false,
            levilamina_support_loading: false,
            levilamina_support_error: None,
            levilamina_support: crate::core::levilamina::support::Database::default(),
            game_rows_scroll: ScrollHandle::new(),
            curseforge_sidebar_scroll: ScrollHandle::new(),
            curseforge_results_scroll: ScrollHandle::new(),
            curseforge_mod_page_scroll: ScrollHandle::new(),
            resource_category: ResourceCategory::All,
            catalog_view_modes: [ResourceViewMode::List; 4],
            curseforge_loaded: false,
            curseforge_loading: false,
            curseforge_metadata_request_id: 0,
            curseforge_error: None,
            curseforge_categories: Vec::new(),
            curseforge_categories_revision: 0,
            curseforge_versions: Vec::new(),
            curseforge_versions_loading: false,
            curseforge_versions_error: None,
            curseforge_versions_revision: 0,
            curseforge_versions_request_id: 0,
            curseforge_selected_root_id: None,
            curseforge_selected_sub_id: None,
            curseforge_selected_game_version: SharedString::from(""),
            curseforge_sort_field: 1,
            curseforge_sort_order: SharedString::from("desc"),
            curseforge_page_index: 0,
            curseforge_page_size: super::curseforge::LIST_PAGE_SIZE,
            curseforge_page_anchor: None,
            curseforge_results_loading: false,
            curseforge_results_error: None,
            curseforge_mods: Vec::new(),
            curseforge_pages: Default::default(),
            curseforge_results_list_seq: 0,
            curseforge_total_count: None,
            curseforge_has_more: false,
            curseforge_last_query_key: SharedString::from(""),
            curseforge_visible_query: SharedString::default(),
            curseforge_view_epoch: 0,
            curseforge_results_epoch: 0,
            curseforge_results_abort_handle: None,
            curseforge_prefetch_abort: None,
            curseforge_prefetch_epoch: 0,
            curseforge_prefetch_backoff: None,
            curseforge_pending_scroll_reset_to_top: false,
            curseforge_invalidate_seq: 0,
            curseforge_invalidate_task: None,
            curseforge_page_commit_seq: 0,
            curseforge_page_commit_task: None,
            curseforge_pending_page_index: None,
            curseforge_failed_page_index: None,
            curseforge_search_commit_seq: 0,
            curseforge_search_commit_task: None,
            curseforge_mod_page_open: false,
            curseforge_mod_page_loading: false,
            curseforge_mod_page_request_id: 0,
            curseforge_mod_page_error: None,
            curseforge_mod_page_mod_id: None,
            curseforge_mod_page_mod: None,
            curseforge_mod_page_description_len: 0,
            curseforge_mod_page_document: Arc::default(),
            curseforge_mod_page_document_revision: 0,
            curseforge_share_import: None,
            curseforge_install_open: false,
            curseforge_install_stage: CurseForgeInstallStage::Idle,
            curseforge_install_error: None,
            curseforge_install_mod: None,
            curseforge_install_files: Vec::new(),
            curseforge_install_files_request_id: 0,
            curseforge_install_selected_file_id: None,
            curseforge_install_target_folder: None,
            levi_clock: Default::default(),
            native_clock: Default::default(),
            levilauncher_loaded: false,
            levilauncher_loading: false,
            levilauncher_error: None,
            levilauncher_catalog_revision: 0,
            levilauncher_all_mods: Vec::new(),
            levilauncher_selected_loader: SharedString::from(super::mods::LEVI_CATALOG_SOURCE),
            levilauncher_loader_versions: Vec::new(),
            levilauncher_selected_loader_version: SharedString::default(),
            levilauncher_sort: ModSort::Updated,
            levilauncher_sort_descending: true,
            levilauncher_min_downloads: 0,
            levilauncher_min_stars: 0,
            levilauncher_page_index: 0,
            levilauncher_page_size: super::mods::LIST_PAGE_SIZE,
            mod_page_anchor: None,
            levilauncher_scroll: ScrollHandle::new(),
            levilauncher_detail_scroll: ScrollHandle::new(),
            levilauncher_install_scroll: ScrollHandle::new(),
            levilauncher_install_from_project: false,
            levilauncher_target_discovery_generation: 0,
            levilauncher_modal_open: false,
            mod_image_cache: None,
            levilauncher_readme_file: None,
            levilauncher_readme_request: 0,
            levilauncher_readme: ModReadmeState::Idle,
            levilauncher_readme_task: None,
            levilauncher_detail_state: ModDetailState::Idle,
            levilauncher_targets_started: false,
            levilauncher_selected_mod: None,
            levilauncher_selected_version: SharedString::from(""),
            levilauncher_install_target_path: None,
            levilauncher_install_target_version: SharedString::from(""),
            levilauncher_install_targets: Vec::new(),
            levilauncher_install_targets_loading: false,
            levilauncher_install_targets_request_id: 0,
            levilauncher_install_busy: false,
            levilauncher_install_error: None,
            native_mods_loaded: false,
            native_mods_loading: false,
            native_mods_error: None,
            native_mods: Vec::new(),
            native_mod_project: None,
            native_mod_modal_open: false,
            native_mod_selected: None,
            native_mod_selected_file: SharedString::from(""),
            native_mod_versions: Default::default(),
            native_mod_target_path: None,
            native_mod_target_version: SharedString::from(""),
            native_mod_install_busy: false,
            native_mod_install_error: None,
            tab_fade_started_at: None,
            tab_switch_revision: 0,
        }
    }
}

impl Global for DownloadPageState {}

impl DownloadPageState {
    pub(super) fn install_levilamina(&self) -> bool {
        use crate::core::version::settings::LoaderMode;
        match self.game_dialog_loader_mode {
            LoaderMode::BLoader => self.game_dialog_install_levilamina,
            LoaderMode::PreLoader => true,
            LoaderMode::Vanilla => false,
        }
    }

    pub(crate) fn reset_mod_pagination(&mut self) {
        self.levilauncher_page_index = 0;
        self.mod_page_anchor = None;
        self.page_turns[DownloadTab::Mod.index()] = None;
        self.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(crate) fn publish_versions(&mut self, versions: Vec<DownloadRemoteVersion>) {
        if super::catalog::cache::reconcile(&mut self.versions, versions, DownloadRemoteVersion::catalog_key) {
            self.versions_revision = self.versions_revision.wrapping_add(1);
        }
        self.loaded = true;
    }

    pub(crate) fn set_page_index(&mut self, page: usize) {
        self.page_index = page;
        self.game_page_anchor = None;
    }

    /// Cancels native-mod release discovery and discards the closed modal's selection.
    pub(crate) fn release_native_mod_state(&mut self) {
        self.native_mod_project = None;
        self.release_native_mod_install();
    }

    pub(super) fn release_native_mod_install(&mut self) {
        self.native_mod_versions.clear();
        self.native_mod_modal_open = false;
        self.native_mod_selected = None;
        self.native_mod_install_error = None;
    }

    pub fn has_releasable_route_state(&self) -> bool {
        self.native_mod_modal_open
            || self.tab != DownloadTab::Game
            || self.force_refresh_next
            || self.search_input.is_some()
            || self.page_jump.is_some()
            || self.curseforge_results_abort_handle.is_some()
            || self.curseforge_invalidate_task.is_some()
            || self.curseforge_page_commit_task.is_some()
            || self.curseforge_search_commit_task.is_some()
            || self.curseforge_pending_page_index.is_some()
            || self.curseforge_loaded
            || self.curseforge_loading
            || self.curseforge_error.is_some()
            || !self.curseforge_categories.is_empty()
            || !self.curseforge_versions.is_empty()
            || self.curseforge_versions_loading
            || self.curseforge_versions_error.is_some()
            || self.curseforge_selected_root_id.is_some()
            || self.curseforge_selected_sub_id.is_some()
            || !self.curseforge_selected_game_version.as_ref().is_empty()
            || self.curseforge_results_loading
            || self.curseforge_results_error.is_some()
            || !self.curseforge_mods.is_empty()
            || self.curseforge_total_count.is_some()
            || self.curseforge_has_more
            || !self.curseforge_last_query_key.as_ref().is_empty()
            || self.curseforge_pending_scroll_reset_to_top
            || self.curseforge_mod_page_open
            || self.curseforge_mod_page_loading
            || self.curseforge_mod_page_error.is_some()
            || self.curseforge_mod_page_mod_id.is_some()
            || self.curseforge_mod_page_mod.is_some()
            || self.curseforge_mod_page_description_len > 0
            || self.curseforge_install_open
            || self.curseforge_install_stage != CurseForgeInstallStage::Idle
            || self.curseforge_install_error.is_some()
            || self.curseforge_install_mod.is_some()
            || !self.curseforge_install_files.is_empty()
            || self.curseforge_install_selected_file_id.is_some()
            || self.curseforge_install_target_folder.is_some()
    }

    pub fn release_route_state(&mut self, cx: &mut App) {
        self.release_game_tab_state();
        self.release_curseforge_tab_state(cx);
        *self = Self::default();
    }

    pub fn set_mod_page_description(&mut self, description: SharedString) {
        let description_len = description.len();
        if description.is_empty() {
            if self.curseforge_mod_page_description_len != 0
                || !self.curseforge_mod_page_document.blocks.is_empty()
            {
                self.set_curseforge_mod_page_document(0, HtmlDocument::default());
            }
            return;
        }
        let document = crate::ui::components::html_renderer::parse_document(
            description.as_ref(),
            &HtmlRenderOptions::default(),
        );
        self.set_curseforge_mod_page_document(description_len, document);
    }

    pub fn set_curseforge_mod_page_document(
        &mut self,
        description_len: usize,
        document: HtmlDocument,
    ) {
        self.curseforge_mod_page_document = Arc::new(document);
        self.curseforge_mod_page_document_revision =
            self.curseforge_mod_page_document_revision.wrapping_add(1);
        self.curseforge_mod_page_description_len = description_len;
    }

    pub(crate) fn invalidate_downloads_index(&mut self) {
        self.local_path_by_package.clear();
        self.local_files.clear();
        self.downloads_index_loaded = false;
        self.downloads_index_loading = false;
        self.downloads_index_request_id = self.downloads_index_request_id.wrapping_add(1);
    }

    pub fn release_game_tab_state(&mut self) {
        self.loaded = false;
        self.loading = false;
        self.error = None;
        self.versions_request_id = self.versions_request_id.wrapping_add(1);
        self.versions.clear();
        self.versions_clock.invalidate();
        self.versions_revision = self.versions_revision.wrapping_add(1);
        self.invalidate_downloads_index();
        self.set_page_index(0);
        self.game_dialog = None;
        self.game_detail = None;
        self.game_dialog_input = None;
        self.game_dialog_folder_input = None;
        self.game_dialog_scroll = ScrollHandle::new();
        self.game_catalog_cdn_sample = None;
        self.game_dialog_cdn_loading = false;
        self.game_dialog_cdn_request_id = self.game_dialog_cdn_request_id.wrapping_add(1);
        self.game_dialog_cdn_error = None;
        self.game_dialog_cdn_results.clear();
        self.game_dialog_selected_cdn_base = None;
        self.game_dialog_cdn_expanded = false;
        self.game_dialog_loader_mode = Default::default();
        self.game_dialog_install_levilamina = false;
        self.game_dialog_selected_levilamina_version = SharedString::from("");
        self.game_rows_scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn reset_curseforge_versions(&mut self) {
        self.curseforge_versions.clear();
        self.curseforge_versions_loading = false;
        self.curseforge_versions_error = None;
        self.curseforge_versions_request_id = self.curseforge_versions_request_id.wrapping_add(1);
        self.curseforge_versions_revision = self.curseforge_versions_revision.wrapping_add(1);
    }

    pub fn release_curseforge_tab_state(&mut self, _cx: &mut App) {
        self.cancel_curseforge_prefetch();
        if let Some(handle) = self.curseforge_results_abort_handle.take() {
            handle.abort();
        }
        self.curseforge_view_epoch = self.curseforge_view_epoch.wrapping_add(1);
        self.curseforge_metadata_request_id = self.curseforge_metadata_request_id.wrapping_add(1);
        self.curseforge_results_epoch = self.curseforge_results_epoch.wrapping_add(1);
        self.curseforge_invalidate_seq = self.curseforge_invalidate_seq.wrapping_add(1);
        self.curseforge_page_commit_seq = self.curseforge_page_commit_seq.wrapping_add(1);
        self.curseforge_search_commit_seq = self.curseforge_search_commit_seq.wrapping_add(1);
        self.curseforge_invalidate_task.take();
        self.curseforge_page_commit_task.take();
        self.curseforge_search_commit_task.take();
        self.curseforge_pending_page_index = None;
        self.curseforge_failed_page_index = None;
        self.curseforge_loaded = false;
        self.curseforge_loading = false;
        self.curseforge_error = None;
        self.curseforge_categories.clear();
        self.curseforge_categories_revision = self.curseforge_categories_revision.wrapping_add(1);
        self.reset_curseforge_versions();
        self.curseforge_selected_root_id = None;
        self.curseforge_selected_sub_id = None;
        self.curseforge_selected_game_version = SharedString::from("");
        self.curseforge_mod_page_loading = false;
        self.curseforge_mod_page_request_id = self.curseforge_mod_page_request_id.wrapping_add(1);
        self.curseforge_last_query_key = SharedString::from("");
        self.curseforge_results_loading = false;
        self.curseforge_results_error = None;
        // Keep only bounded public summaries for a quick return; renderer entities,
        // image owners and requests are released with the route. Changing source clears them.
        self.curseforge_visible_query = SharedString::default();
        self.curseforge_mods.clear();
        self.curseforge_total_count = None;
        self.curseforge_has_more = false;
        self.curseforge_pending_scroll_reset_to_top = false;
        self.curseforge_results_scroll
            .set_offset(point(px(0.), px(0.)));
        self.curseforge_sidebar_scroll
            .set_offset(point(px(0.), px(0.)));
        self.curseforge_mod_page_open = false;
        self.curseforge_mod_page_error = None;
        self.curseforge_mod_page_mod_id = None;
        self.curseforge_mod_page_mod = None;
        self.set_mod_page_description(SharedString::from(""));
        self.curseforge_share_import = None;
        self.curseforge_install_open = false;
        self.curseforge_install_stage = CurseForgeInstallStage::Idle;
        self.curseforge_install_files_request_id =
            self.curseforge_install_files_request_id.wrapping_add(1);
        self.curseforge_install_error = None;
        self.curseforge_install_mod = None;
        self.curseforge_install_files.clear();
        self.curseforge_install_selected_file_id = None;
        self.curseforge_install_target_folder = None;
    }

    pub(crate) fn cancel_curseforge_prefetch(&mut self) {
        if let Some(handle) = self.curseforge_prefetch_abort.take() { handle.abort(); }
        self.curseforge_prefetch_epoch = self.curseforge_prefetch_epoch.wrapping_add(1);
    }

    pub fn bump_curseforge_results_list_seq(&mut self) {
        self.curseforge_results_list_seq = self.curseforge_results_list_seq.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_game_versions_do_not_force_route_release() {
        let mut state = DownloadPageState::default();
        state.versions.push(DownloadRemoteVersion {
            architecture: Default::default(),
            date: None,
            package_version: None,
            version: SharedString::from("1.21.0"),
            package_id: SharedString::from("package"),
            version_type: 0,
            build_type: SharedString::from("release"),
            archival_status: None,
            meta_present: true,
            md5: None,
            is_gdk: false,
        });

        assert!(!state.has_releasable_route_state());
    }

    #[test]
    fn curseforge_runtime_state_forces_route_release() {
        let mut state = DownloadPageState::default();
        state.curseforge_loaded = true;

        assert!(state.has_releasable_route_state());
    }
}
