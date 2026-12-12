use gpui::{Global, SharedString};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::core::version::game_info::GameInfo;

use crate::core::version::launch_versions::LaunchVersionEntry;

#[derive(Clone)]
pub(crate) struct SavedInstanceSettings {
    pub enable_isolation: bool,
    pub game_data_directory: Option<PathBuf>,
    pub icon: Option<Arc<str>>,
}

pub struct LocalVersionsState {
    pub catalog_generation: u64,
    pub snapshot_revision: u64,
    pub loaded: bool,
    pub loading: bool,
    pub loading_force_refresh: bool,
    pub refresh_pending: bool,
    pub full_refresh_pending: bool,
    pub error: Option<SharedString>,
    pub versions: Arc<[LaunchVersionEntry]>,
    pub pending_game_info: HashMap<PathBuf, Arc<GameInfo>>,
    pub(crate) pending_settings: HashMap<Arc<str>, SavedInstanceSettings>,
}

impl Default for LocalVersionsState {
    fn default() -> Self {
        Self {
            catalog_generation: 0,
            snapshot_revision: 0,
            loaded: false,
            loading: false,
            loading_force_refresh: false,
            refresh_pending: false,
            full_refresh_pending: false,
            error: None,
            versions: Arc::default(),
            pending_game_info: HashMap::new(),
            pending_settings: HashMap::new(),
        }
    }
}

impl Global for LocalVersionsState {}
