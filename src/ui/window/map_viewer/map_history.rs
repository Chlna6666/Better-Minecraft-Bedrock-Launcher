use super::prelude::*;
use sha2::Digest as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use std::sync::atomic::{AtomicU64, Ordering};

static HISTORY_ORDER: AtomicU64 = AtomicU64::new(0);

const HISTORY_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;
const HISTORY_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const HISTORY_ENTRY_FILE: &str = "entry.json";
const HISTORY_STATUS_PENDING: &str = "pending-status.json";
const HISTORY_STATUS_LOCK: &str = ".history-status.lock";
const HISTORY_DELTA_FILE: &str = "delta.zst";
const HISTORY_OBJECT_STORE_DIR: &str = "objects";
const HISTORY_OBJECT_MIN_BYTES: usize = 128;
const HISTORY_STORAGE_INLINE_ZSTD: &str = "inlineZstd";
const HISTORY_STORAGE_OBJECT_STORE_V1: &str = "objectStoreV1";
const HISTORY_ATOMIC_BATCH_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MapHistoryEntryStatus {
    Success,
    Failed,
    Undone,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MapHistoryEntryKind {
    ChunkDelete,
    ChunkReset,
    ChunkPaste,
    RecordSave,
    RecordDelete,
    PlayerEdit,
    LevelDatSave,
    RestorePoint,
    /// A 3D world editor block edit routed through the shared map document history.
    BlockEdit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MapHistoryEntry {
    pub(super) id: String,
    pub(super) timestamp_secs: u64,
    /// Monotonic, high-resolution creation order; older indexes have zero.
    #[serde(default)]
    order_micros: u64,
    /// Order of the last successful undo/redo, separate from creation order.
    #[serde(default)]
    status_micros: u64,
    pub(super) kind: MapHistoryEntryKind,
    pub(super) label: String,
    pub(super) message: String,
    pub(super) world_path: String,
    pub(super) chunks: Vec<ChunkPos>,
    pub(super) raw_delta_count: usize,
    pub(super) raw_delta_bytes: u64,
    #[serde(default)]
    pub(super) stored_bytes: u64,
    #[serde(default)]
    pub(super) stored_object_count: usize,
    #[serde(default)]
    pub(super) reused_object_count: usize,
    #[serde(default = "default_history_storage_format")]
    pub(super) storage_format: String,
    pub(super) level_dat_changed: bool,
    pub(super) status: MapHistoryEntryStatus,
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MapHistoryChange {
    pub(super) raw_records: Vec<RawRecordDelta>,
    pub(super) level_dat: Option<LevelDatDelta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawRecordDelta {
    pub(super) key: Vec<u8>,
    pub(super) before: Option<Vec<u8>>,
    pub(super) after: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LevelDatDelta {
    pub(super) before: Option<Vec<u8>>,
    pub(super) after: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MapHistoryStoredChange {
    #[serde(default = "default_history_storage_format")]
    storage_format: String,
    raw_records: Vec<StoredRawRecordDelta>,
    level_dat: Option<StoredLevelDatDelta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRawRecordDelta {
    key: Vec<u8>,
    before: Option<StoredHistoryValue>,
    after: Option<StoredHistoryValue>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredLevelDatDelta {
    before: Option<StoredHistoryValue>,
    after: Option<StoredHistoryValue>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredHistoryValue {
    Blob(HistoryBlobRef),
    Inline(Vec<u8>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryBlobRef {
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, Default)]
struct HistoryStorageStats {
    stored_bytes: u64,
    stored_object_count: usize,
    reused_object_count: usize,
}

const HISTORY_VISUAL_COLUMN_SIDE: usize = 16;
const HISTORY_VISUAL_COLUMN_COUNT: usize = HISTORY_VISUAL_COLUMN_SIDE * HISTORY_VISUAL_COLUMN_SIDE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MapHistoryChunkVisualKind {
    Added,
    Removed,
    Modified,
    Mixed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MapHistoryVisualFilterKind {
    Added,
    Removed,
    Modified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MapHistoryVisualFilter {
    pub(super) show_added: bool,
    pub(super) show_removed: bool,
    pub(super) show_modified: bool,
}

impl Default for MapHistoryVisualFilter {
    fn default() -> Self {
        Self {
            show_added: true,
            show_removed: true,
            show_modified: true,
        }
    }
}

impl MapHistoryVisualFilter {
    pub(super) const fn includes(self, kind: MapHistoryVisualFilterKind) -> bool {
        match kind {
            MapHistoryVisualFilterKind::Added => self.show_added,
            MapHistoryVisualFilterKind::Removed => self.show_removed,
            MapHistoryVisualFilterKind::Modified => self.show_modified,
        }
    }

    pub(super) fn toggle(&mut self, kind: MapHistoryVisualFilterKind) {
        match kind {
            MapHistoryVisualFilterKind::Added => self.show_added = !self.show_added,
            MapHistoryVisualFilterKind::Removed => self.show_removed = !self.show_removed,
            MapHistoryVisualFilterKind::Modified => {
                self.show_modified = !self.show_modified;
            }
        }
    }

    pub(super) const fn any_enabled(self) -> bool {
        self.show_added || self.show_removed || self.show_modified
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MapHistoryColumnVisual {
    pub(super) added_blocks: u16,
    pub(super) removed_blocks: u16,
    pub(super) modified_blocks: u16,
}

impl MapHistoryColumnVisual {
    pub(super) const fn total_blocks(self) -> u32 {
        self.added_blocks as u32 + self.removed_blocks as u32 + self.modified_blocks as u32
    }

    pub(super) const fn filtered_counts(self, filter: MapHistoryVisualFilter) -> (u32, u32, u32) {
        (
            if filter.show_added {
                self.added_blocks as u32
            } else {
                0
            },
            if filter.show_removed {
                self.removed_blocks as u32
            } else {
                0
            },
            if filter.show_modified {
                self.modified_blocks as u32
            } else {
                0
            },
        )
    }

    fn add(&mut self, kind: MapHistoryVisualFilterKind) {
        match kind {
            MapHistoryVisualFilterKind::Added => {
                self.added_blocks = self.added_blocks.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Removed => {
                self.removed_blocks = self.removed_blocks.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Modified => {
                self.modified_blocks = self.modified_blocks.saturating_add(1);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct MapHistoryChunkVisual {
    pub(super) pos: ChunkPos,
    pub(super) kind: MapHistoryChunkVisualKind,
    pub(super) added_records: usize,
    pub(super) removed_records: usize,
    pub(super) modified_records: usize,
    pub(super) added_blocks: u32,
    pub(super) removed_blocks: u32,
    pub(super) modified_blocks: u32,
    pub(super) columns: [MapHistoryColumnVisual; HISTORY_VISUAL_COLUMN_COUNT],
    pub(super) max_column_blocks: u16,
    pub(super) precise_subchunks: usize,
    pub(super) unresolved_terrain_records: usize,
    pub(super) terrain_records: usize,
    pub(super) block_entity_records: usize,
    pub(super) entity_records: usize,
    pub(super) metadata_records: usize,
}

impl MapHistoryChunkVisual {
    pub(super) const fn total_blocks(&self) -> u32 {
        self.added_blocks
            .saturating_add(self.removed_blocks)
            .saturating_add(self.modified_blocks)
    }

    pub(super) const fn total_records(&self) -> usize {
        self.added_records
            .saturating_add(self.removed_records)
            .saturating_add(self.modified_records)
    }

    pub(super) const fn filtered_block_counts(
        &self,
        filter: MapHistoryVisualFilter,
    ) -> (u32, u32, u32) {
        (
            if filter.show_added {
                self.added_blocks
            } else {
                0
            },
            if filter.show_removed {
                self.removed_blocks
            } else {
                0
            },
            if filter.show_modified {
                self.modified_blocks
            } else {
                0
            },
        )
    }

    pub(super) const fn filtered_record_counts(
        &self,
        filter: MapHistoryVisualFilter,
    ) -> (usize, usize, usize) {
        (
            if filter.show_added {
                self.added_records
            } else {
                0
            },
            if filter.show_removed {
                self.removed_records
            } else {
                0
            },
            if filter.show_modified {
                self.modified_records
            } else {
                0
            },
        )
    }

    pub(super) fn filtered_total(&self, filter: MapHistoryVisualFilter) -> u64 {
        let (added, removed, modified) = self.filtered_block_counts(filter);
        let block_total = u64::from(added)
            .saturating_add(u64::from(removed))
            .saturating_add(u64::from(modified));
        if block_total > 0 {
            return block_total;
        }
        let (added, removed, modified) = self.filtered_record_counts(filter);
        (added as u64)
            .saturating_add(removed as u64)
            .saturating_add(modified as u64)
    }

    pub(super) fn filtered_kind(
        &self,
        filter: MapHistoryVisualFilter,
    ) -> Option<MapHistoryChunkVisualKind> {
        let (mut added, mut removed, mut modified) = self.filtered_block_counts(filter);
        if added == 0 && removed == 0 && modified == 0 {
            let records = self.filtered_record_counts(filter);
            added = u32::try_from(records.0).unwrap_or(u32::MAX);
            removed = u32::try_from(records.1).unwrap_or(u32::MAX);
            modified = u32::try_from(records.2).unwrap_or(u32::MAX);
        }
        history_visual_kind(added, removed, modified)
    }

    pub(super) fn has_kind(&self, kind: MapHistoryVisualFilterKind) -> bool {
        match kind {
            MapHistoryVisualFilterKind::Added => self.added_blocks > 0 || self.added_records > 0,
            MapHistoryVisualFilterKind::Removed => {
                self.removed_blocks > 0 || self.removed_records > 0
            }
            MapHistoryVisualFilterKind::Modified => {
                self.modified_blocks > 0 || self.modified_records > 0
            }
        }
    }

    pub(super) const fn precise_block_diff(&self) -> bool {
        self.precise_subchunks > 0
    }

    pub(super) const fn record_only_diff(&self) -> bool {
        self.precise_subchunks == 0
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct MapHistoryVisualization {
    pub(super) chunks: Vec<MapHistoryChunkVisual>,
    pub(super) added_records: usize,
    pub(super) removed_records: usize,
    pub(super) modified_records: usize,
    pub(super) added_blocks: u64,
    pub(super) removed_blocks: u64,
    pub(super) modified_blocks: u64,
    pub(super) changed_subchunks: usize,
    pub(super) precise_chunks: usize,
    pub(super) partial_chunks: usize,
    pub(super) record_only_chunks: usize,
    pub(super) mixed_chunks: usize,
    pub(super) terrain_records: usize,
    pub(super) block_entity_records: usize,
    pub(super) entity_records: usize,
    pub(super) metadata_records: usize,
    pub(super) unmapped_records: usize,
    pub(super) level_dat_changed: bool,
}

impl MapHistoryVisualization {
    pub(super) const fn total_blocks(&self) -> u64 {
        self.added_blocks
            .saturating_add(self.removed_blocks)
            .saturating_add(self.modified_blocks)
    }

    pub(super) const fn total_records(&self) -> usize {
        self.added_records
            .saturating_add(self.removed_records)
            .saturating_add(self.modified_records)
    }

    pub(super) const fn kind_blocks(&self, kind: MapHistoryVisualFilterKind) -> u64 {
        match kind {
            MapHistoryVisualFilterKind::Added => self.added_blocks,
            MapHistoryVisualFilterKind::Removed => self.removed_blocks,
            MapHistoryVisualFilterKind::Modified => self.modified_blocks,
        }
    }

    pub(super) const fn kind_records(&self, kind: MapHistoryVisualFilterKind) -> usize {
        match kind {
            MapHistoryVisualFilterKind::Added => self.added_records,
            MapHistoryVisualFilterKind::Removed => self.removed_records,
            MapHistoryVisualFilterKind::Modified => self.modified_records,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct MapHistoryState {
    pub(super) entries: Arc<Vec<MapHistoryEntry>>,
    pub(super) selected_entry_id: Option<String>,
    pub(super) loading: bool,
    pub(super) applying: bool,
    pub(super) error: Option<SharedString>,
    pub(super) visualization: Arc<MapHistoryVisualization>,
    pub(super) visualization_loading: bool,
    pub(super) visualization_enabled: bool,
    pub(super) visualization_filter: MapHistoryVisualFilter,
    pub(super) visualization_error: Option<SharedString>,
}

impl Default for MapHistoryState {
    fn default() -> Self {
        Self {
            entries: Arc::new(Vec::new()),
            selected_entry_id: None,
            loading: false,
            applying: false,
            error: None,
            visualization: Arc::new(MapHistoryVisualization::default()),
            visualization_loading: false,
            visualization_enabled: true,
            visualization_filter: MapHistoryVisualFilter::default(),
            visualization_error: None,
        }
    }
}

fn default_history_storage_format() -> String {
    HISTORY_STORAGE_INLINE_ZSTD.to_string()
}

#[derive(Clone, Debug)]
pub(crate) struct MapHistoryCapture {
    id: String,
    timestamp_secs: u64,
    order_micros: u64,
    kind: MapHistoryEntryKind,
    label: String,
    world_path: PathBuf,
    history_dir: PathBuf,
    chunks: BTreeSet<ChunkPos>,
    raw_keys: BTreeSet<Vec<u8>>,
    before_raw_records: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    before_level_dat: Option<Option<Vec<u8>>>,
}

#[derive(Clone, Debug)]
pub(crate) struct MapHistoryCaptureSpec {
    pub(crate) kind: MapHistoryEntryKind,
    pub(crate) label: String,
    pub(crate) world_path: PathBuf,
    pub(crate) chunks: BTreeSet<ChunkPos>,
    pub(crate) raw_keys: BTreeSet<Vec<u8>>,
    pub(crate) include_level_dat: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MapHistoryApplyOutcome {
    pub(super) affected_chunks: BTreeSet<ChunkPos>,
    pub(super) refresh_all_tiles: bool,
    pub(super) level_dat_changed: bool,
    pub(super) history_status_pending: bool,
    pub(super) message: String,
}

#[derive(Clone, Debug, Default)]
struct MapHistoryAppliedChange {
    affected_chunks: BTreeSet<ChunkPos>,
    refresh_all_tiles: bool,
    level_dat_changed: bool,
}

#[derive(Clone, Debug)]
pub(super) struct MapHistoryApplyProgress {
    pub(super) phase: TransferPhase,
    pub(super) completed: usize,
    pub(super) total: usize,
}

impl MapHistoryEntry {
    fn creation_order(&self) -> u64 {
        if self.order_micros == 0 {
            self.timestamp_secs.saturating_mul(1_000_000)
        } else {
            self.order_micros
        }
    }

    pub(super) fn short_status(&self) -> SharedString {
        match self.status {
            MapHistoryEntryStatus::Success => {
                t!("MapViewer.history.map_history.entry_status_success")
            }
            MapHistoryEntryStatus::Failed => {
                t!("MapViewer.history.map_history.entry_status_failed")
            }
            MapHistoryEntryStatus::Undone => {
                t!("MapViewer.history.map_history.entry_status_undone")
            }
        }
    }

    pub(super) fn kind_label(&self) -> SharedString {
        match self.kind {
            MapHistoryEntryKind::ChunkDelete => {
                t!("MapViewer.history.map_history.entry_kind_chunk_delete")
            }
            MapHistoryEntryKind::ChunkReset => {
                t!("MapViewer.history.map_history.entry_kind_chunk_reset")
            }
            MapHistoryEntryKind::ChunkPaste => {
                t!("MapViewer.history.map_history.entry_kind_chunk_paste")
            }
            MapHistoryEntryKind::RecordSave => {
                t!("MapViewer.history.map_history.entry_kind_record_save")
            }
            MapHistoryEntryKind::RecordDelete => {
                t!("MapViewer.history.map_history.entry_kind_record_delete")
            }
            MapHistoryEntryKind::PlayerEdit => {
                t!("MapViewer.history.map_history.entry_kind_player_edit")
            }
            MapHistoryEntryKind::LevelDatSave => "level.dat".into(),
            MapHistoryEntryKind::RestorePoint => {
                t!("MapViewer.history.map_history.entry_kind_restore_point")
            }
            MapHistoryEntryKind::BlockEdit => {
                t!("MapViewer.history.map_history.entry_kind_block_edit")
            }
        }
    }
}

pub(crate) fn capture_before(spec: MapHistoryCaptureSpec) -> Result<MapHistoryCapture, String> {
    let world = open_world_readonly(&spec.world_path)?;
    capture_before_in_world(spec, &world, |_| {})
}

pub(super) fn capture_before_in_world(
    spec: MapHistoryCaptureSpec,
    world: &World,
    mut progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryCapture, String> {
    let history_dir = history_dir(&spec.world_path);
    if history_dir.join(HISTORY_STATUS_PENDING).try_exists().map_err(|e| e.to_string())? {
        return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
    }
    let mut raw_keys = spec.raw_keys.clone();
    let chunk_total = spec.chunks.len().max(1);
    let phase = TransferPhase::CAPTURE_SNAPSHOT;
    progress(MapHistoryApplyProgress {
        phase,
        completed: 0,
        total: chunk_total,
    });
    for (index, chunk) in spec.chunks.iter().enumerate() {
        let keys = collect_chunk_raw_keys(world, *chunk)?;
        raw_keys.extend(keys);
        progress(MapHistoryApplyProgress {
            phase,
            completed: index.saturating_add(1),
            total: chunk_total,
        });
    }

    let mut before_raw_records = BTreeMap::new();
    for key in &raw_keys {
        let value = world
            .storage()
            .get(key)
            .map_err(|error| {
                t!(
                    "MapViewer.history.map_history.read_raw_records_failed",
                    error = error
                )
                .to_string()
            })?
            .map(|bytes| bytes.to_vec());
        before_raw_records.insert(key.clone(), value);
    }

    let before_level_dat = if spec.include_level_dat {
        Some(read_optional_file(spec.world_path.join("level.dat"))?)
    } else {
        None
    };

    Ok(MapHistoryCapture {
        id: new_history_id(),
        timestamp_secs: now_secs(),
        order_micros: next_history_order(),
        kind: spec.kind,
        label: spec.label,
        world_path: spec.world_path,
        history_dir,
        chunks: spec.chunks,
        raw_keys,
        before_raw_records,
        before_level_dat,
    })
}

pub(crate) fn complete_after(
    capture: MapHistoryCapture,
    message: impl Into<String>,
) -> Result<MapHistoryEntry, String> {
    let world = open_world_readonly(&capture.world_path)?;
    complete_after_in_world(capture, &world, message, |_| {})
}

pub(super) fn complete_after_in_world(
    capture: MapHistoryCapture,
    world: &World,
    message: impl Into<String>,
    mut progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryEntry, String> {
    fs::create_dir_all(&capture.history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.create_history_dir_failed",
            error = error
        )
        .to_string()
    })?;
    let mut raw_keys = capture.raw_keys.clone();
    let chunk_total = capture.chunks.len().max(1);
    let phase = TransferPhase::SAVE_HISTORY;
    progress(MapHistoryApplyProgress {
        phase,
        completed: 0,
        total: chunk_total,
    });
    for (index, chunk) in capture.chunks.iter().enumerate() {
        raw_keys.extend(collect_chunk_raw_keys(world, *chunk)?);
        progress(MapHistoryApplyProgress {
            phase,
            completed: index.saturating_add(1),
            total: chunk_total,
        });
    }
    let write_phase = TransferPhase::WRITE_HISTORY_FILE;
    progress(MapHistoryApplyProgress {
        phase: write_phase.clone(),
        completed: 0,
        total: 1,
    });
    let (raw_records, raw_delta_bytes) =
        build_raw_record_deltas(&capture.before_raw_records, &raw_keys, |key| {
            world
                .storage()
                .get(key)
                .map_err(|error| {
                    t!(
                        "MapViewer.history.map_history.read_records_after_write_failed",
                        error = error
                    )
                    .to_string()
                })
                .map(|value| value.map(|bytes| bytes.to_vec()))
        })?;

    let level_dat = if let Some(before) = capture.before_level_dat {
        let after = read_optional_file(capture.world_path.join("level.dat"))?;
        (before != after).then_some(LevelDatDelta { before, after })
    } else {
        None
    };

    let change = MapHistoryChange {
        raw_records,
        level_dat,
    };
    let mut entry = MapHistoryEntry {
        id: capture.id,
        timestamp_secs: capture.timestamp_secs,
        order_micros: capture.order_micros,
        status_micros: capture.order_micros,
        kind: capture.kind,
        label: capture.label,
        message: message.into(),
        world_path: capture.world_path.to_string_lossy().to_string(),
        chunks: capture.chunks.iter().copied().collect(),
        raw_delta_count: change.raw_records.len(),
        raw_delta_bytes,
        stored_bytes: 0,
        stored_object_count: 0,
        reused_object_count: 0,
        storage_format: HISTORY_STORAGE_OBJECT_STORE_V1.to_string(),
        level_dat_changed: change.level_dat.is_some(),
        status: MapHistoryEntryStatus::Success,
        error: None,
    };
    write_history_entry(&capture.history_dir, &mut entry, &change)?;
    prune_history(
        &capture.history_dir,
        HISTORY_MAX_AGE_SECS,
        HISTORY_MAX_BYTES,
    )?;
    progress(MapHistoryApplyProgress {
        phase: write_phase,
        completed: 1,
        total: 1,
    });
    Ok(entry)
}

pub(crate) fn complete_failed(
    capture: MapHistoryCapture,
    error: impl Into<String>,
) -> Result<MapHistoryEntry, String> {
    fs::create_dir_all(&capture.history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.create_history_dir_failed",
            error = error
        )
        .to_string()
    })?;
    let error = error.into();
    let mut entry = MapHistoryEntry {
        id: capture.id,
        timestamp_secs: capture.timestamp_secs,
        order_micros: capture.order_micros,
        status_micros: capture.order_micros,
        kind: capture.kind,
        label: capture.label,
        message: error.clone(),
        world_path: capture.world_path.to_string_lossy().to_string(),
        chunks: capture.chunks.iter().copied().collect(),
        raw_delta_count: 0,
        raw_delta_bytes: 0,
        stored_bytes: 0,
        stored_object_count: 0,
        reused_object_count: 0,
        storage_format: HISTORY_STORAGE_OBJECT_STORE_V1.to_string(),
        level_dat_changed: false,
        status: MapHistoryEntryStatus::Failed,
        error: Some(error),
    };
    write_history_entry(
        &capture.history_dir,
        &mut entry,
        &MapHistoryChange {
            raw_records: Vec::new(),
            level_dat: None,
        },
    )?;
    Ok(entry)
}

pub(super) fn list_history(world_path: &Path) -> Result<Vec<MapHistoryEntry>, String> {
    list_history_at(world_path, &history_dir(world_path))
}

fn list_history_at(world_path: &Path, history_dir: &Path) -> Result<Vec<MapHistoryEntry>, String> {
    if !history_dir.exists() {
        return Ok(Vec::new());
    }
    let _lock = lock_history_status(history_dir)?;
    recover_pending_history(world_path, history_dir)?;
    read_history_entries(history_dir)
}

fn read_history_entries(history_dir: &Path) -> Result<Vec<MapHistoryEntry>, String> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_dir_failed",
            error = error
        )
        .to_string()
    })? {
        let entry = entry.map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_entry_failed",
                error = error
            )
            .to_string()
        })?;
        let path = entry.path().join(HISTORY_ENTRY_FILE);
        if !path.exists() {
            continue;
        }
        let raw = fs::read_to_string(&path).map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_index_failed",
                path = path.display().to_string(),
                error = error
            )
            .to_string()
        })?;
        let parsed = serde_json::from_str::<MapHistoryEntry>(&raw).map_err(|error| {
            t!(
                "MapViewer.history.map_history.parse_history_index_failed",
                path = path.display().to_string(),
                error = error
            )
            .to_string()
        })?;
        HISTORY_ORDER.fetch_max(parsed.creation_order().max(parsed.status_micros), Ordering::Relaxed);
        entries.push(parsed);
    }
    entries.sort_by(|left, right| {
        right.creation_order().cmp(&left.creation_order())
            .then_with(|| right.id.cmp(&left.id))
    });
    Ok(entries)
}

#[derive(Clone, Copy, Debug)]
struct HistoryChunkDeltaStats {
    added_records: usize,
    removed_records: usize,
    modified_records: usize,
    added_blocks: u32,
    removed_blocks: u32,
    modified_blocks: u32,
    columns: [MapHistoryColumnVisual; HISTORY_VISUAL_COLUMN_COUNT],
    precise_subchunks: usize,
    unresolved_terrain_records: usize,
    terrain_records: usize,
    block_entity_records: usize,
    entity_records: usize,
    metadata_records: usize,
}

impl Default for HistoryChunkDeltaStats {
    fn default() -> Self {
        Self {
            added_records: 0,
            removed_records: 0,
            modified_records: 0,
            added_blocks: 0,
            removed_blocks: 0,
            modified_blocks: 0,
            columns: [MapHistoryColumnVisual::default(); HISTORY_VISUAL_COLUMN_COUNT],
            precise_subchunks: 0,
            unresolved_terrain_records: 0,
            terrain_records: 0,
            block_entity_records: 0,
            entity_records: 0,
            metadata_records: 0,
        }
    }
}

impl HistoryChunkDeltaStats {
    fn add_record(&mut self, kind: MapHistoryVisualFilterKind) {
        match kind {
            MapHistoryVisualFilterKind::Added => {
                self.added_records = self.added_records.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Removed => {
                self.removed_records = self.removed_records.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Modified => {
                self.modified_records = self.modified_records.saturating_add(1);
            }
        }
    }

    fn add_block(&mut self, local_x: u8, local_z: u8, kind: MapHistoryVisualFilterKind) {
        match kind {
            MapHistoryVisualFilterKind::Added => {
                self.added_blocks = self.added_blocks.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Removed => {
                self.removed_blocks = self.removed_blocks.saturating_add(1);
            }
            MapHistoryVisualFilterKind::Modified => {
                self.modified_blocks = self.modified_blocks.saturating_add(1);
            }
        }
        let index = usize::from(local_z)
            .saturating_mul(HISTORY_VISUAL_COLUMN_SIDE)
            .saturating_add(usize::from(local_x));
        if let Some(column) = self.columns.get_mut(index) {
            column.add(kind);
        }
    }

    fn add_record_category(&mut self, tag: ChunkRecordTag) {
        match tag {
            ChunkRecordTag::SubChunkPrefix
            | ChunkRecordTag::LegacyTerrain
            | ChunkRecordTag::Data3D
            | ChunkRecordTag::Data2D
            | ChunkRecordTag::Data2DLegacy
            | ChunkRecordTag::BiomeState => {
                self.terrain_records = self.terrain_records.saturating_add(1);
            }
            ChunkRecordTag::BlockEntity => {
                self.block_entity_records = self.block_entity_records.saturating_add(1);
            }
            ChunkRecordTag::Entity => {
                self.entity_records = self.entity_records.saturating_add(1);
            }
            _ => {
                self.metadata_records = self.metadata_records.saturating_add(1);
            }
        }
    }
}

pub(super) fn load_history_visualization(
    world_path: &Path,
    id: &str,
) -> Result<MapHistoryVisualization, String> {
    let history_dir = history_dir(world_path);
    let entry_path = history_dir.join(id).join(HISTORY_ENTRY_FILE);
    let entry_raw = fs::read_to_string(&entry_path).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_index_failed",
            path = entry_path.display().to_string(),
            error = error
        )
        .to_string()
    })?;
    let entry = serde_json::from_str::<MapHistoryEntry>(&entry_raw).map_err(|error| {
        t!(
            "MapViewer.history.map_history.parse_history_index_failed",
            path = entry_path.display().to_string(),
            error = error
        )
        .to_string()
    })?;
    let change = read_history_change(&history_dir, id)?;
    let fallback_chunks = entry.chunks;
    let mut visualization = MapHistoryVisualization {
        level_dat_changed: change.level_dat.is_some(),
        ..MapHistoryVisualization::default()
    };
    let mut chunks = BTreeMap::<ChunkPos, HistoryChunkDeltaStats>::new();

    for delta in change.raw_records {
        let Some(change_kind) = history_raw_change_kind(&delta) else {
            continue;
        };
        history_add_visualization_record(&mut visualization, change_kind);

        let Ok(chunk_key) = ChunkKey::decode(&delta.key) else {
            visualization.unmapped_records = visualization.unmapped_records.saturating_add(1);
            visualization.metadata_records = visualization.metadata_records.saturating_add(1);
            continue;
        };

        let stats = chunks.entry(chunk_key.pos).or_default();
        stats.add_record(change_kind);
        stats.add_record_category(chunk_key.tag);
        history_add_visualization_category(&mut visualization, chunk_key.tag);

        match chunk_key.tag {
            ChunkRecordTag::SubChunkPrefix => {
                visualization.changed_subchunks = visualization.changed_subchunks.saturating_add(1);
                let Some(subchunk_y) = chunk_key.subchunk_y else {
                    stats.unresolved_terrain_records =
                        stats.unresolved_terrain_records.saturating_add(1);
                    continue;
                };
                if accumulate_subchunk_delta(
                    stats,
                    subchunk_y,
                    delta.before.as_ref(),
                    delta.after.as_ref(),
                ) {
                    stats.precise_subchunks = stats.precise_subchunks.saturating_add(1);
                } else {
                    stats.unresolved_terrain_records =
                        stats.unresolved_terrain_records.saturating_add(1);
                }
            }
            ChunkRecordTag::LegacyTerrain => {
                if accumulate_legacy_terrain_delta(
                    stats,
                    delta.before.as_ref(),
                    delta.after.as_ref(),
                ) {
                    stats.precise_subchunks = stats.precise_subchunks.saturating_add(1);
                } else {
                    stats.unresolved_terrain_records =
                        stats.unresolved_terrain_records.saturating_add(1);
                }
            }
            ChunkRecordTag::Data3D
            | ChunkRecordTag::Data2D
            | ChunkRecordTag::Data2DLegacy
            | ChunkRecordTag::BiomeState => {
                stats.unresolved_terrain_records =
                    stats.unresolved_terrain_records.saturating_add(1);
            }
            _ => {}
        }
    }

    if chunks.is_empty() && visualization.total_records() > 0 {
        for chunk in fallback_chunks {
            let stats = chunks.entry(chunk).or_default();
            stats.metadata_records = stats.metadata_records.saturating_add(1);
            stats.modified_records = stats.modified_records.saturating_add(1);
        }
    }

    visualization.chunks = chunks
        .into_iter()
        .map(|(pos, stats)| history_chunk_visual(pos, stats))
        .collect();

    for chunk in &visualization.chunks {
        visualization.added_blocks = visualization
            .added_blocks
            .saturating_add(u64::from(chunk.added_blocks));
        visualization.removed_blocks = visualization
            .removed_blocks
            .saturating_add(u64::from(chunk.removed_blocks));
        visualization.modified_blocks = visualization
            .modified_blocks
            .saturating_add(u64::from(chunk.modified_blocks));
        if chunk.kind == MapHistoryChunkVisualKind::Mixed {
            visualization.mixed_chunks = visualization.mixed_chunks.saturating_add(1);
        }
        if chunk.precise_subchunks > 0 && chunk.unresolved_terrain_records == 0 {
            visualization.precise_chunks = visualization.precise_chunks.saturating_add(1);
        } else if chunk.precise_subchunks > 0 {
            visualization.partial_chunks = visualization.partial_chunks.saturating_add(1);
        } else {
            visualization.record_only_chunks = visualization.record_only_chunks.saturating_add(1);
        }
    }

    Ok(visualization)
}

fn history_raw_change_kind(delta: &RawRecordDelta) -> Option<MapHistoryVisualFilterKind> {
    match (delta.before.as_ref(), delta.after.as_ref()) {
        (None, Some(_)) => Some(MapHistoryVisualFilterKind::Added),
        (Some(_), None) => Some(MapHistoryVisualFilterKind::Removed),
        (Some(before), Some(after)) if before != after => {
            Some(MapHistoryVisualFilterKind::Modified)
        }
        _ => None,
    }
}

fn history_add_visualization_record(
    visualization: &mut MapHistoryVisualization,
    kind: MapHistoryVisualFilterKind,
) {
    match kind {
        MapHistoryVisualFilterKind::Added => {
            visualization.added_records = visualization.added_records.saturating_add(1);
        }
        MapHistoryVisualFilterKind::Removed => {
            visualization.removed_records = visualization.removed_records.saturating_add(1);
        }
        MapHistoryVisualFilterKind::Modified => {
            visualization.modified_records = visualization.modified_records.saturating_add(1);
        }
    }
}

fn history_add_visualization_category(
    visualization: &mut MapHistoryVisualization,
    tag: ChunkRecordTag,
) {
    match tag {
        ChunkRecordTag::SubChunkPrefix
        | ChunkRecordTag::LegacyTerrain
        | ChunkRecordTag::Data3D
        | ChunkRecordTag::Data2D
        | ChunkRecordTag::Data2DLegacy
        | ChunkRecordTag::BiomeState => {
            visualization.terrain_records = visualization.terrain_records.saturating_add(1);
        }
        ChunkRecordTag::BlockEntity => {
            visualization.block_entity_records =
                visualization.block_entity_records.saturating_add(1);
        }
        ChunkRecordTag::Entity => {
            visualization.entity_records = visualization.entity_records.saturating_add(1);
        }
        _ => {
            visualization.metadata_records = visualization.metadata_records.saturating_add(1);
        }
    }
}

fn history_chunk_visual(pos: ChunkPos, stats: HistoryChunkDeltaStats) -> MapHistoryChunkVisual {
    let kind = history_visual_kind(
        if stats.added_blocks > 0 {
            stats.added_blocks
        } else {
            u32::try_from(stats.added_records).unwrap_or(u32::MAX)
        },
        if stats.removed_blocks > 0 {
            stats.removed_blocks
        } else {
            u32::try_from(stats.removed_records).unwrap_or(u32::MAX)
        },
        if stats.modified_blocks > 0 {
            stats.modified_blocks
        } else {
            u32::try_from(stats.modified_records).unwrap_or(u32::MAX)
        },
    )
    .unwrap_or(MapHistoryChunkVisualKind::Modified);
    let max_column_blocks = stats
        .columns
        .iter()
        .map(|column| column.total_blocks())
        .max()
        .and_then(|count| u16::try_from(count).ok())
        .unwrap_or(u16::MAX);

    MapHistoryChunkVisual {
        pos,
        kind,
        added_records: stats.added_records,
        removed_records: stats.removed_records,
        modified_records: stats.modified_records,
        added_blocks: stats.added_blocks,
        removed_blocks: stats.removed_blocks,
        modified_blocks: stats.modified_blocks,
        columns: stats.columns,
        max_column_blocks,
        precise_subchunks: stats.precise_subchunks,
        unresolved_terrain_records: stats.unresolved_terrain_records,
        terrain_records: stats.terrain_records,
        block_entity_records: stats.block_entity_records,
        entity_records: stats.entity_records,
        metadata_records: stats.metadata_records,
    }
}

fn history_visual_kind(
    added: u32,
    removed: u32,
    modified: u32,
) -> Option<MapHistoryChunkVisualKind> {
    let kinds = [added > 0, removed > 0, modified > 0]
        .into_iter()
        .filter(|present| *present)
        .count();
    match kinds {
        0 => None,
        1 if added > 0 => Some(MapHistoryChunkVisualKind::Added),
        1 if removed > 0 => Some(MapHistoryChunkVisualKind::Removed),
        1 => Some(MapHistoryChunkVisualKind::Modified),
        _ => Some(MapHistoryChunkVisualKind::Mixed),
    }
}

fn accumulate_subchunk_delta(
    stats: &mut HistoryChunkDeltaStats,
    subchunk_y: i8,
    before: Option<&Vec<u8>>,
    after: Option<&Vec<u8>>,
) -> bool {
    let (before, before_decoded) = decode_history_subchunk(subchunk_y, before);
    let (after, after_decoded) = decode_history_subchunk(subchunk_y, after);
    if !before_decoded || !after_decoded {
        return false;
    }

    for local_x in 0_u8..16 {
        for local_z in 0_u8..16 {
            for local_y in 0_u8..16 {
                let Some(kind) = classify_history_subchunk_block(
                    before.as_ref(),
                    after.as_ref(),
                    local_x,
                    local_y,
                    local_z,
                ) else {
                    continue;
                };
                stats.add_block(local_x, local_z, kind);
            }
        }
    }
    true
}

fn decode_history_subchunk(
    y: i8,
    bytes: Option<&Vec<u8>>,
) -> (Option<bedrock_world::SubChunk>, bool) {
    let Some(bytes) = bytes else {
        return (None, true);
    };
    let Ok(subchunk) = bedrock_world::SubChunk::read(
        y,
        bytes::Bytes::copy_from_slice(bytes),
        bedrock_world::SubChunkDecodeMode::PackedIndices,
    ) else {
        return (None, false);
    };
    let decoded = matches!(
        &subchunk.format,
        bedrock_world::SubChunkFormat::Paletted { .. }
            | bedrock_world::SubChunkFormat::LegacySubChunk(_)
    );
    if decoded {
        (Some(subchunk), true)
    } else {
        (None, false)
    }
}

fn classify_history_subchunk_block(
    before: Option<&bedrock_world::SubChunk>,
    after: Option<&bedrock_world::SubChunk>,
    local_x: u8,
    local_y: u8,
    local_z: u8,
) -> Option<MapHistoryVisualFilterKind> {
    let before_air = history_subchunk_block_is_air(before, local_x, local_y, local_z)?;
    let after_air = history_subchunk_block_is_air(after, local_x, local_y, local_z)?;
    if before_air && after_air {
        return None;
    }
    if before_air {
        return Some(MapHistoryVisualFilterKind::Added);
    }
    if after_air {
        return Some(MapHistoryVisualFilterKind::Removed);
    }
    if let (Some(before), Some(after)) = (before, after)
        && history_subchunk_blocks_equal(before, after, local_x, local_y, local_z) == Some(true)
    {
        return None;
    }
    Some(MapHistoryVisualFilterKind::Modified)
}

fn history_block_name_is_air(name: &str) -> bool {
    matches!(
        name,
        "air"
            | "cave_air"
            | "void_air"
            | "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:structure_void"
            | "minecraft:light_block"
            | "minecraft:light"
    )
}

fn history_subchunk_block_is_air(
    subchunk: Option<&bedrock_world::SubChunk>,
    local_x: u8,
    local_y: u8,
    local_z: u8,
) -> Option<bool> {
    let Some(subchunk) = subchunk else {
        return Some(true);
    };
    match &subchunk.format {
        bedrock_world::SubChunkFormat::Paletted { storages, .. } => {
            if storages.is_empty() {
                return None;
            }
            let mut all_air = true;
            for storage in storages {
                let state = storage.block_state_at(local_x, local_y, local_z)?;
                if !history_block_name_is_air(&state.name) {
                    all_air = false;
                }
            }
            Some(all_air)
        }
        bedrock_world::SubChunkFormat::LegacySubChunk(_) => subchunk
            .legacy_block_id_at(local_x, local_y, local_z)
            .map(|id| id == 0),
        _ => None,
    }
}

fn history_subchunk_blocks_equal(
    before: &bedrock_world::SubChunk,
    after: &bedrock_world::SubChunk,
    local_x: u8,
    local_y: u8,
    local_z: u8,
) -> Option<bool> {
    match (&before.format, &after.format) {
        (
            bedrock_world::SubChunkFormat::Paletted {
                storages: before_storages,
                ..
            },
            bedrock_world::SubChunkFormat::Paletted {
                storages: after_storages,
                ..
            },
        ) => {
            if before_storages.len() != after_storages.len() {
                return Some(false);
            }
            for (before_storage, after_storage) in before_storages.iter().zip(after_storages.iter())
            {
                let before_state = before_storage.block_state_at(local_x, local_y, local_z)?;
                let after_state = after_storage.block_state_at(local_x, local_y, local_z)?;
                if before_state != after_state {
                    return Some(false);
                }
            }
            Some(true)
        }
        (
            bedrock_world::SubChunkFormat::LegacySubChunk(_),
            bedrock_world::SubChunkFormat::LegacySubChunk(_),
        ) => Some(
            before.legacy_block_id_at(local_x, local_y, local_z)?
                == after.legacy_block_id_at(local_x, local_y, local_z)?
                && before.legacy_block_data_at(local_x, local_y, local_z)
                    == after.legacy_block_data_at(local_x, local_y, local_z),
        ),
        _ => {
            let before_air =
                history_subchunk_block_is_air(Some(before), local_x, local_y, local_z)?;
            let after_air = history_subchunk_block_is_air(Some(after), local_x, local_y, local_z)?;
            Some(before_air && after_air)
        }
    }
}

fn accumulate_legacy_terrain_delta(
    stats: &mut HistoryChunkDeltaStats,
    before: Option<&Vec<u8>>,
    after: Option<&Vec<u8>>,
) -> bool {
    let (before, before_decoded) = decode_history_legacy_terrain(before);
    let (after, after_decoded) = decode_history_legacy_terrain(after);
    if !before_decoded || !after_decoded {
        return false;
    }

    for local_x in 0_u8..16 {
        for local_z in 0_u8..16 {
            for local_y in 0_u8..128 {
                let before_id = before
                    .as_ref()
                    .and_then(|terrain| terrain.block_id_at(local_x, local_y, local_z))
                    .unwrap_or(0);
                let after_id = after
                    .as_ref()
                    .and_then(|terrain| terrain.block_id_at(local_x, local_y, local_z))
                    .unwrap_or(0);
                let before_data = before
                    .as_ref()
                    .and_then(|terrain| terrain.block_data_at(local_x, local_y, local_z))
                    .unwrap_or(0);
                let after_data = after
                    .as_ref()
                    .and_then(|terrain| terrain.block_data_at(local_x, local_y, local_z))
                    .unwrap_or(0);
                let kind = if before_id == 0 && after_id == 0 {
                    None
                } else if before_id == 0 {
                    Some(MapHistoryVisualFilterKind::Added)
                } else if after_id == 0 {
                    Some(MapHistoryVisualFilterKind::Removed)
                } else if before_id != after_id || before_data != after_data {
                    Some(MapHistoryVisualFilterKind::Modified)
                } else {
                    None
                };
                if let Some(kind) = kind {
                    stats.add_block(local_x, local_z, kind);
                }
            }
        }
    }
    true
}

fn decode_history_legacy_terrain(
    bytes: Option<&Vec<u8>>,
) -> (Option<bedrock_world::chunk::LegacyTerrain>, bool) {
    let Some(bytes) = bytes else {
        return (None, true);
    };
    match bedrock_world::chunk::LegacyTerrain::parse(bytes::Bytes::copy_from_slice(bytes)) {
        Ok(terrain) => (Some(terrain), true),
        Err(_) => (None, false),
    }
}

pub(super) fn apply_undo(
    world_path: &Path,
    cancel: &CancelFlag,
    progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryApplyOutcome, String> {
    apply_history_step(world_path, &history_dir(world_path), HistoryDirection::Undo, cancel, progress)
}

/// Undo and redo share one native lock and one recoverable status publication.
/// Never select another entry in the same request that repairs a previous one.
fn apply_history_step(
    world_path: &Path,
    history_dir: &Path,
    direction: HistoryDirection,
    cancel: &CancelFlag,
    progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryApplyOutcome, String> {
    if !history_dir.exists() {
        return Err(match direction {
            HistoryDirection::Undo => t!("MapViewer.history.map_history.undo_unavailable"),
            HistoryDirection::Redo => t!("MapViewer.history.map_history.redo_unavailable"),
        }.to_string());
    }
    let _lock = lock_history_status(history_dir)?;
    if recover_pending_history(world_path, history_dir)? {
        return Err(t!("MapViewer.history.map_history.pending_status_recovered").to_string());
    }
    let entries = read_history_entries(history_dir)?;
    let entry = match direction {
        HistoryDirection::Undo => entries.iter().find(|entry| entry.status == MapHistoryEntryStatus::Success)
            .ok_or_else(|| t!("MapViewer.history.map_history.undo_unavailable").to_string())?,
        HistoryDirection::Redo => redo_entry(&entries)
            .ok_or_else(|| t!("MapViewer.history.map_history.redo_unavailable").to_string())?,
    };
    let (change, pending_error) =
        apply_history_entry(world_path, history_dir, entry, direction, true, cancel, progress)?;
    let history_status_pending = pending_error.is_some();
    let message = if let Some(error) = pending_error {
        t!("MapViewer.history.map_history.pending_status_saved_world", error = error).to_string()
    } else {
        match direction {
            HistoryDirection::Undo => t!("MapViewer.history.map_history.undone_message", label = entry.label),
            HistoryDirection::Redo => t!("MapViewer.history.map_history.redone_message", label = entry.label),
        }.to_string()
    };
    Ok(MapHistoryApplyOutcome {
        affected_chunks: change.affected_chunks,
        refresh_all_tiles: change.refresh_all_tiles,
        level_dat_changed: change.level_dat_changed,
        history_status_pending,
        message,
    })
}

/// Redo is a stack of the most recently *undone* entries, not a stack sorted
/// by original edit time. Any successful new edit starts a new branch and the
/// previous redo stack becomes ineligible without deleting its history files.
/// Old indexes lack undo order; retain deterministic oldest-undone fallback
/// until a new ordered history entry is created. Transaction preconditions
/// still reject incompatible old snapshots.
pub(super) fn redo_entry(entries: &[MapHistoryEntry]) -> Option<&MapHistoryEntry> {
    let changes_world = |entry: &MapHistoryEntry| entry.status != MapHistoryEntryStatus::Failed
        && entry.kind != MapHistoryEntryKind::RestorePoint
        && (entry.raw_delta_count != 0 || entry.level_dat_changed);
    let latest_edit = entries.iter().filter(|entry| changes_world(entry))
        .map(MapHistoryEntry::creation_order).max().unwrap_or(0);
    let has_ordered_edit = entries.iter().any(|entry|
        entry.order_micros != 0 && changes_world(entry));
    entries.iter()
        .filter(|entry| entry.status == MapHistoryEntryStatus::Undone)
        .filter(|entry| if entry.status_micros == 0 {
            !has_ordered_edit
        } else {
            entry.status_micros > latest_edit
        })
        .max_by(|left, right| left.status_micros.cmp(&right.status_micros)
            .then_with(|| right.creation_order().cmp(&left.creation_order()))
            .then_with(|| right.id.cmp(&left.id)))
}

pub(super) fn apply_redo(
    world_path: &Path,
    cancel: &CancelFlag,
    progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryApplyOutcome, String> {
    apply_history_step(world_path, &history_dir(world_path), HistoryDirection::Redo, cancel, progress)
}

pub(super) fn restore_history_entry(
    world_path: &Path,
    entry_id: &str,
    cancel: &CancelFlag,
    progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<MapHistoryApplyOutcome, String> {
    let history_dir = history_dir(world_path);
    if !history_dir.exists() {
        return Err(t!("MapViewer.history.map_history.restore_entry_not_found").to_string());
    }
    let _lock = lock_history_status(&history_dir)?;
    if recover_pending_history(world_path, &history_dir)? {
        return Err(t!("MapViewer.history.map_history.pending_status_recovered").to_string());
    }
    let entries = read_history_entries(&history_dir)?;
    let Some(entry) = entries.into_iter().find(|entry| entry.id == entry_id) else {
        return Err(t!("MapViewer.history.map_history.restore_entry_not_found").to_string());
    };
    if entry.status == MapHistoryEntryStatus::Failed {
        return Err(t!("MapViewer.history.map_history.restore_failed_entry").to_string());
    }
    let (applied_change, _) =
        apply_history_entry(world_path, &history_dir, &entry, HistoryDirection::Undo, false, cancel, progress)?;
    Ok(MapHistoryApplyOutcome {
        history_status_pending: false,
        affected_chunks: applied_change.affected_chunks,
        refresh_all_tiles: applied_change.refresh_all_tiles,
        level_dat_changed: applied_change.level_dat_changed,
        message: t!(
            "MapViewer.history.map_history.restored_message",
            label = entry.label
        )
        .to_string(),
    })
}

pub(super) fn create_restore_protection_point(
    world_path: &Path,
    chunks: BTreeSet<ChunkPos>,
    label: impl Into<String>,
) -> Result<MapHistoryEntry, String> {
    let capture = capture_before(MapHistoryCaptureSpec {
        kind: MapHistoryEntryKind::RestorePoint,
        label: label.into(),
        world_path: world_path.to_path_buf(),
        chunks,
        raw_keys: BTreeSet::new(),
        include_level_dat: true,
    })?;
    complete_snapshot(
        capture,
        t!("MapViewer.history.map_history.restore_protection_point_message").to_string(),
    )
}

pub(super) fn history_dir(world_path: &Path) -> PathBuf {
    crate::utils::file_ops::bmcbl_subdir("map_history").join(world_history_id(world_path))
}

pub(super) fn prune_history(
    history_dir: &Path,
    max_age_secs: u64,
    max_bytes: u64,
) -> Result<(), String> {
    if !history_dir.exists() {
        return Ok(());
    }
    // Pending status publication owns the referenced delta and its objects until
    // recovery. Pruning is best-effort; never contend with an active undo/redo.
    let Ok(_lock) = lock_history_status(history_dir) else {
        return Ok(());
    };
    if history_dir.join(HISTORY_STATUS_PENDING).try_exists().map_err(|error| error.to_string())? {
        return Ok(());
    }
    let now = now_secs();
    let mut entries = Vec::new();
    for dir_entry in fs::read_dir(history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_dir_failed",
            error = error
        )
        .to_string()
    })? {
        let dir_entry = dir_entry.map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_dir_entry_failed",
                error = error
            )
            .to_string()
        })?;
        let path = dir_entry.path();
        if !path.is_dir() || !path.join(HISTORY_ENTRY_FILE).exists() {
            continue;
        }
        let size = dir_size(&path)?;
        let entry = fs::read_to_string(path.join(HISTORY_ENTRY_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str::<MapHistoryEntry>(&raw).ok());
        let timestamp = entry.as_ref().map_or(0, |entry| entry.timestamp_secs);
        let order = entry.as_ref().map_or(0, MapHistoryEntry::creation_order);
        HISTORY_ORDER.fetch_max(order.max(entry.as_ref().map_or(0, |entry| entry.status_micros)), Ordering::Relaxed);
        entries.push((path, timestamp, order, size));
    }
    for (path, timestamp, _, _) in &entries {
        if timestamp.saturating_add(max_age_secs) < now {
            remove_dir_all_if_exists(path)?;
        }
    }
    entries.retain(|(path, timestamp, _, _)| {
        path.exists() && timestamp.saturating_add(max_age_secs) >= now
    });
    entries.sort_by_key(|(_, _, order, _)| *order);
    let mut total = entries
        .iter()
        .fold(0u64, |total, (_, _, _, size)| total.saturating_add(*size));
    for (path, _, _, size) in entries {
        if total <= max_bytes {
            break;
        }
        remove_dir_all_if_exists(&path)?;
        total = total.saturating_sub(size);
    }
    prune_unreferenced_history_objects(history_dir)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryDirection {
    Undo,
    Redo,
}

fn apply_history_entry(
    world_path: &Path,
    history_dir: &Path,
    entry: &MapHistoryEntry,
    direction: HistoryDirection,
    commit_status: bool,
    cancel: &CancelFlag,
    mut progress: impl FnMut(MapHistoryApplyProgress),
) -> Result<(MapHistoryAppliedChange, Option<String>), String> {
    if cancel.is_cancelled() {
        return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
    }
    let change = read_history_change(history_dir, &entry.id)?;
    if cancel.is_cancelled() {
        return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
    }
    if change.level_dat.is_some() && !change.raw_records.is_empty() {
        return Err(
            t!("MapViewer.history.map_history.mixed_level_dat_and_leveldb_unsupported").to_string(),
        );
    }
    let estimated_bytes = change
        .raw_records
        .iter()
        .try_fold(0_usize, |total, delta| {
            let source = match direction {
                HistoryDirection::Undo => &delta.after,
                HistoryDirection::Redo => &delta.before,
            };
            let target = match direction {
                HistoryDirection::Undo => &delta.before,
                HistoryDirection::Redo => &delta.after,
            };
            total
                .checked_add(delta.key.len().saturating_mul(2))
                .and_then(|total| total.checked_add(source.as_ref().map_or(0, Vec::len)))
                .and_then(|total| total.checked_add(target.as_ref().map_or(0, Vec::len)))
                .and_then(|total| total.checked_add(32))
        })
        .ok_or_else(|| {
            t!("MapViewer.history.map_history.atomic_batch_size_overflow").to_string()
        })?;
    if estimated_bytes > HISTORY_ATOMIC_BATCH_MAX_BYTES {
        return Err(t!(
            "MapViewer.history.map_history.atomic_batch_too_large",
            estimatedBytes = estimated_bytes,
            limit = HISTORY_ATOMIC_BATCH_MAX_BYTES
        )
        .to_string());
    }
    let applied_change = history_applied_change(entry.chunks.iter().copied(), &change);
    let raw_total = change.raw_records.len();
    let total = raw_total
        .saturating_add(usize::from(change.level_dat.is_some()))
        .saturating_add(usize::from(raw_total != 0))
        .max(1);
    let phase = match direction {
        HistoryDirection::Undo => TransferPhase::APPLY_HISTORY_UNDO,
        HistoryDirection::Redo => TransferPhase::APPLY_HISTORY_REDO,
    };
    progress(MapHistoryApplyProgress {
        phase,
        completed: 0,
        total,
    });
    let mut options = bedrock_world::OpenOptions::default();
    options.read_only = false;
    let world = World::open(world_path, options).map_err(|error| {
        t!(
            "MapViewer.history.map_history.open_world_failed",
            error = error
        )
        .to_string()
    })?;
    let pending = if commit_status {
        // Check the exact source while the writable world is held. The raw
        // transaction repeats this validation atomically at commit.
        let (source_matches, _) = history_transition_matches(world_path, &world, &change, direction)?;
        if !source_matches {
            return Err(t!("MapViewer.history.map_history.apply_atomic_batch_failed", error = "storage source changed").to_string());
        }
        if cancel.is_cancelled() {
            return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
        }
        let pending = PendingHistoryStatus::new(entry, direction);
        save_pending_history(history_dir, &pending)?;
        Some(pending)
    } else {
        None
    };
    let result = (|| -> Result<(), String> {
        if raw_total != 0 {
            let mut transaction = world.transaction();
            for (index, delta) in change.raw_records.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
                }
                if delta.key.is_empty() {
                    return Err(t!("MapViewer.history.map_history.apply_empty_leveldb_key").to_string());
                }
                let (source, target) = match direction {
                    HistoryDirection::Undo => (&delta.after, &delta.before),
                    HistoryDirection::Redo => (&delta.before, &delta.after),
                };
                let key = Bytes::copy_from_slice(&delta.key);
                transaction.require_raw_key(
                    key.clone(),
                    source.as_ref().map(|value| Bytes::copy_from_slice(value)),
                );
                match target {
                    Some(value) => transaction.put_raw_key(key, Bytes::copy_from_slice(value)),
                    None => transaction.delete_raw_key(key),
                }
                if (index + 1) % 1024 == 0 || index + 1 == raw_total {
                    progress(MapHistoryApplyProgress {
                        phase: TransferPhase::STAGE_HISTORY_RECORD,
                        completed: index + 1,
                        total,
                    });
                }
            }
            if cancel.is_cancelled() {
                return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
            }
            transaction.commit().map_err(|error| {
                t!(
                    "MapViewer.history.map_history.apply_atomic_batch_failed",
                    error = error
                )
                .to_string()
            })?;
            progress(MapHistoryApplyProgress {
                phase,
                completed: raw_total + 1,
                total,
            });
        }
        if let Some(delta) = &change.level_dat {
            if cancel.is_cancelled() {
                return Err(t!("MapViewer.history.map_history.operation_cancelled").to_string());
            }
            let (source, value) = match direction {
                HistoryDirection::Undo => (&delta.after, &delta.before),
                HistoryDirection::Redo => (&delta.before, &delta.after),
            };
            // A non-cooperating external editor may not honor our history
            // lock. Recheck the metadata after staging the pending intent.
            if commit_status && read_optional_file(world_path.join("level.dat"))?.as_deref() != source.as_deref() {
                return Err(t!("MapViewer.history.map_history.apply_atomic_batch_failed", error = "storage source changed").to_string());
            }
            write_optional_file(world_path.join("level.dat"), value.as_deref())?;
            progress(MapHistoryApplyProgress {
                phase,
                completed: total,
                total,
            });
        } else if raw_total == 0 {
            progress(MapHistoryApplyProgress {
                phase,
                completed: 1,
                total,
            });
        }
        Ok(())
    })();
    let Some(mut pending) = pending else {
        result?;
        return Ok((applied_change, None));
    };

    match result {
        Ok(()) => {
            // The world is already committed, so cancellation no longer
            // applies. On status failure preserve the committed outcome and
            // the intent; UI must invalidate the world, not repeat the edit.
            let pending_error = publish_pending_status(history_dir, &pending).err();
            if pending_error.is_some() {
                pending.applied = true;
                // If publication failed due to storage outage, the original
                // durable intent still permits exact before/after recovery.
                if let Err(error) = save_pending_history(history_dir, &pending) {
                    tracing::warn!(%error, "could not record committed history phase");
                }
            }
            Ok((applied_change, pending_error))
        }
        Err(error) => {
            // Do not assume an error always means nothing reached storage.
            // Confirm the actual bytes, retaining the pending record on doubt.
            match history_transition_matches(world_path, &world, &change, direction) {
                Ok((true, _)) => {
                    if let Err(cleanup_error) = clear_pending_history(history_dir) {
                        tracing::warn!(%cleanup_error, "could not clear uncommitted history intent");
                    }
                    Err(error)
                }
                Ok((false, true)) => {
                    pending.applied = true;
                    let pending_error = publish_pending_status(history_dir, &pending).err();
                    if pending_error.is_some() {
                        let _ = save_pending_history(history_dir, &pending);
                    }
                    Ok((applied_change, pending_error))
                }
                _ => Err(format!("{error}; {}", t!("MapViewer.history.map_history.pending_status_blocked"))),
            }
        }
    }
}

fn history_applied_change(
    entry_chunks: impl IntoIterator<Item = ChunkPos>,
    change: &MapHistoryChange,
) -> MapHistoryAppliedChange {
    let mut affected_chunks = entry_chunks.into_iter().collect::<BTreeSet<_>>();
    let mut has_raw_records = false;
    let mut has_unmapped_raw_records = false;
    for delta in &change.raw_records {
        has_raw_records = true;
        if let Some(chunk) = history_delta_chunk(&delta.key) {
            affected_chunks.insert(chunk);
        } else {
            has_unmapped_raw_records = true;
        }
    }
    let refresh_all_tiles =
        has_raw_records && affected_chunks.is_empty() && has_unmapped_raw_records;
    MapHistoryAppliedChange {
        affected_chunks,
        refresh_all_tiles,
        level_dat_changed: change.level_dat.is_some(),
    }
}

fn history_delta_chunk(key: &[u8]) -> Option<ChunkPos> {
    match bedrock_world::BedrockDbKey::decode(key) {
        bedrock_world::BedrockDbKey::Chunk(chunk_key) => Some(chunk_key.pos),
        bedrock_world::BedrockDbKey::ActorDigest { pos } => Some(pos),
        _ => None,
    }
}

fn build_raw_record_deltas(
    before_raw_records: &BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    raw_keys: &BTreeSet<Vec<u8>>,
    mut read_after: impl FnMut(&[u8]) -> Result<Option<Vec<u8>>, String>,
) -> Result<(Vec<RawRecordDelta>, u64), String> {
    let mut raw_records = Vec::new();
    let mut raw_delta_bytes = 0u64;
    for key in raw_keys {
        let after = read_after(key)?;
        let before = before_raw_records.get(key).cloned().unwrap_or(None);
        if before != after {
            raw_delta_bytes = raw_delta_bytes
                .saturating_add(key.len() as u64)
                .saturating_add(before.as_ref().map_or(0, |value| value.len() as u64))
                .saturating_add(after.as_ref().map_or(0, |value| value.len() as u64));
            raw_records.push(RawRecordDelta {
                key: key.clone(),
                before,
                after,
            });
        }
    }
    Ok((raw_records, raw_delta_bytes))
}

fn complete_snapshot(
    capture: MapHistoryCapture,
    message: impl Into<String>,
) -> Result<MapHistoryEntry, String> {
    fs::create_dir_all(&capture.history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.create_history_dir_failed",
            error = error
        )
        .to_string()
    })?;
    let raw_delta_bytes = capture
        .before_raw_records
        .iter()
        .fold(0u64, |total, (key, value)| {
            total
                .saturating_add(key.len() as u64)
                .saturating_add(value.as_ref().map_or(0, |value| value.len() as u64))
                .saturating_add(value.as_ref().map_or(0, |value| value.len() as u64))
        });
    let raw_records = capture
        .before_raw_records
        .iter()
        .map(|(key, value)| RawRecordDelta {
            key: key.clone(),
            before: value.clone(),
            after: value.clone(),
        })
        .collect::<Vec<_>>();
    let level_dat = capture.before_level_dat.map(|value| LevelDatDelta {
        before: value.clone(),
        after: value,
    });
    let change = MapHistoryChange {
        raw_records,
        level_dat,
    };
    let mut entry = MapHistoryEntry {
        id: capture.id,
        timestamp_secs: capture.timestamp_secs,
        order_micros: capture.order_micros,
        status_micros: capture.order_micros,
        kind: capture.kind,
        label: capture.label,
        message: message.into(),
        world_path: capture.world_path.to_string_lossy().to_string(),
        chunks: capture.chunks.iter().copied().collect(),
        raw_delta_count: change.raw_records.len(),
        raw_delta_bytes,
        stored_bytes: 0,
        stored_object_count: 0,
        reused_object_count: 0,
        storage_format: HISTORY_STORAGE_OBJECT_STORE_V1.to_string(),
        level_dat_changed: change.level_dat.is_some(),
        status: MapHistoryEntryStatus::Success,
        error: None,
    };
    write_history_entry(&capture.history_dir, &mut entry, &change)?;
    prune_history(
        &capture.history_dir,
        HISTORY_MAX_AGE_SECS,
        HISTORY_MAX_BYTES,
    )?;
    Ok(entry)
}

fn collect_chunk_raw_keys(world: &World, chunk: ChunkPos) -> Result<BTreeSet<Vec<u8>>, String> {
    let mut keys = BTreeSet::new();
    let records = world
        .chunk(chunk)
        .map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_chunk_records_failed",
                error = error
            )
            .to_string()
        })?
        .records;
    keys.extend(
        records
            .into_iter()
            .map(|record| record.key.encode().to_vec()),
    );

    let digest_key = ActorDigestKey::new(chunk).storage_key();
    keys.insert(digest_key.to_vec());
    for actor in world.actors(chunk).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_actor_records_failed",
            error = error
        )
        .to_string()
    })? {
        if let Some(uid) = actor.uid {
            keys.insert(uid.storage_key().to_vec());
        }
    }
    Ok(keys)
}

fn open_world_readonly(world_path: &Path) -> Result<World, String> {
    let mut options = bedrock_world::OpenOptions::default();
    options.read_only = true;
    World::open(world_path, options).map_err(|error| {
        t!(
            "MapViewer.history.map_history.open_world_failed",
            error = error
        )
        .to_string()
    })
}

fn write_history_entry(
    history_dir: &Path,
    entry: &mut MapHistoryEntry,
    change: &MapHistoryChange,
) -> Result<(), String> {
    let entry_dir = history_dir.join(&entry.id);
    fs::create_dir_all(&entry_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.create_history_entry_dir_failed",
            error = error
        )
        .to_string()
    })?;
    let mut stats = HistoryStorageStats::default();
    let stored_change = store_history_change(history_dir, change, &mut stats)?;
    let change_json = serde_json::to_vec(&stored_change).map_err(|error| {
        t!(
            "MapViewer.history.map_history.serialize_history_change_failed",
            error = error
        )
        .to_string()
    })?;
    let compressed = zstd::encode_all(change_json.as_slice(), 3).map_err(|error| {
        t!(
            "MapViewer.history.map_history.compress_history_change_failed",
            error = error
        )
        .to_string()
    })?;
    write_atomic(entry_dir.join(HISTORY_DELTA_FILE), &compressed)?;
    entry.stored_bytes = compressed
        .len()
        .try_into()
        .unwrap_or(u64::MAX)
        .saturating_add(stats.stored_bytes);
    entry.stored_object_count = stats.stored_object_count;
    entry.reused_object_count = stats.reused_object_count;
    entry.storage_format = HISTORY_STORAGE_OBJECT_STORE_V1.to_string();
    let entry_json = serde_json::to_vec_pretty(entry).map_err(|error| {
        t!(
            "MapViewer.history.map_history.serialize_history_index_failed",
            error = error
        )
        .to_string()
    })?;
    write_atomic(entry_dir.join(HISTORY_ENTRY_FILE), &entry_json)
}

fn read_history_change(history_dir: &Path, id: &str) -> Result<MapHistoryChange, String> {
    let compressed = fs::read(history_dir.join(id).join(HISTORY_DELTA_FILE)).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_change_failed",
            error = error
        )
        .to_string()
    })?;
    let raw = zstd::decode_all(compressed.as_slice()).map_err(|error| {
        t!(
            "MapViewer.history.map_history.decompress_history_change_failed",
            error = error
        )
        .to_string()
    })?;
    if let Ok(stored_change) = serde_json::from_slice::<MapHistoryStoredChange>(&raw) {
        return load_history_change(history_dir, stored_change);
    }
    serde_json::from_slice::<MapHistoryChange>(&raw).map_err(|error| {
        t!(
            "MapViewer.history.map_history.parse_history_change_failed",
            error = error
        )
        .to_string()
    })
}

fn store_history_change(
    history_dir: &Path,
    change: &MapHistoryChange,
    stats: &mut HistoryStorageStats,
) -> Result<MapHistoryStoredChange, String> {
    let raw_records = change
        .raw_records
        .iter()
        .map(|delta| {
            Ok(StoredRawRecordDelta {
                key: delta.key.clone(),
                before: store_history_optional_value(history_dir, delta.before.as_deref(), stats)?,
                after: store_history_optional_value(history_dir, delta.after.as_deref(), stats)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let level_dat = change
        .level_dat
        .as_ref()
        .map(|delta| {
            Ok::<StoredLevelDatDelta, String>(StoredLevelDatDelta {
                before: store_history_optional_value(history_dir, delta.before.as_deref(), stats)?,
                after: store_history_optional_value(history_dir, delta.after.as_deref(), stats)?,
            })
        })
        .transpose()?;

    Ok(MapHistoryStoredChange {
        storage_format: HISTORY_STORAGE_OBJECT_STORE_V1.to_string(),
        raw_records,
        level_dat,
    })
}

fn load_history_change(
    history_dir: &Path,
    stored_change: MapHistoryStoredChange,
) -> Result<MapHistoryChange, String> {
    let raw_records = stored_change
        .raw_records
        .into_iter()
        .map(|delta| {
            Ok(RawRecordDelta {
                key: delta.key,
                before: load_history_optional_value(history_dir, delta.before)?,
                after: load_history_optional_value(history_dir, delta.after)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let level_dat = stored_change
        .level_dat
        .map(|delta| {
            Ok::<LevelDatDelta, String>(LevelDatDelta {
                before: load_history_optional_value(history_dir, delta.before)?,
                after: load_history_optional_value(history_dir, delta.after)?,
            })
        })
        .transpose()?;

    Ok(MapHistoryChange {
        raw_records,
        level_dat,
    })
}

fn store_history_optional_value(
    history_dir: &Path,
    value: Option<&[u8]>,
    stats: &mut HistoryStorageStats,
) -> Result<Option<StoredHistoryValue>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.len() < HISTORY_OBJECT_MIN_BYTES {
        return Ok(Some(StoredHistoryValue::Inline(value.to_vec())));
    }
    let reference = write_history_object(history_dir, value, stats)?;
    Ok(Some(StoredHistoryValue::Blob(reference)))
}

fn load_history_optional_value(
    history_dir: &Path,
    value: Option<StoredHistoryValue>,
) -> Result<Option<Vec<u8>>, String> {
    match value {
        Some(StoredHistoryValue::Blob(reference)) => {
            read_history_object(history_dir, &reference).map(Some)
        }
        Some(StoredHistoryValue::Inline(value)) => Ok(Some(value)),
        None => Ok(None),
    }
}

fn write_history_object(
    history_dir: &Path,
    value: &[u8],
    stats: &mut HistoryStorageStats,
) -> Result<HistoryBlobRef, String> {
    let sha256 = history_sha256_hex(value);
    let path = history_object_path(history_dir, &sha256);
    if path.exists() {
        stats.reused_object_count = stats.reused_object_count.saturating_add(1);
        return Ok(HistoryBlobRef {
            sha256,
            size: value.len().try_into().unwrap_or(u64::MAX),
        });
    }

    let compressed = zstd::encode_all(value, 3).map_err(|error| {
        t!(
            "MapViewer.history.map_history.compress_history_object_failed",
            error = error
        )
        .to_string()
    })?;
    write_atomic(&path, &compressed)?;
    stats.stored_bytes = stats
        .stored_bytes
        .saturating_add(compressed.len().try_into().unwrap_or(u64::MAX));
    stats.stored_object_count = stats.stored_object_count.saturating_add(1);
    Ok(HistoryBlobRef {
        sha256,
        size: value.len().try_into().unwrap_or(u64::MAX),
    })
}

fn read_history_object(history_dir: &Path, reference: &HistoryBlobRef) -> Result<Vec<u8>, String> {
    let path = history_object_path(history_dir, &reference.sha256);
    let compressed = fs::read(&path).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_object_failed",
            path = path.display().to_string(),
            error = error
        )
        .to_string()
    })?;
    let value = zstd::decode_all(compressed.as_slice()).map_err(|error| {
        t!(
            "MapViewer.history.map_history.decompress_history_object_failed",
            path = path.display().to_string(),
            error = error
        )
        .to_string()
    })?;
    let actual_size: u64 = value.len().try_into().unwrap_or(u64::MAX);
    if actual_size != reference.size {
        return Err(t!(
            "MapViewer.history.map_history.history_object_size_mismatch",
            sha256 = reference.sha256,
            expected = reference.size,
            actual = actual_size
        )
        .to_string());
    }
    let actual_hash = history_sha256_hex(&value);
    if actual_hash != reference.sha256 {
        return Err(t!(
            "MapViewer.history.map_history.history_object_hash_mismatch",
            expected = reference.sha256,
            actual = actual_hash
        )
        .to_string());
    }
    Ok(value)
}

fn history_sha256_hex(value: &[u8]) -> String {
    let digest = sha2::Sha256::digest(value);
    hex::encode(digest)
}

fn history_object_path(history_dir: &Path, sha256: &str) -> PathBuf {
    let shard = sha256.get(..2).unwrap_or("00");
    history_dir
        .join(HISTORY_OBJECT_STORE_DIR)
        .join(shard)
        .join(format!("{sha256}.zst"))
}

fn prune_unreferenced_history_objects(history_dir: &Path) -> Result<(), String> {
    let object_dir = history_dir.join(HISTORY_OBJECT_STORE_DIR);
    if !object_dir.exists() {
        return Ok(());
    }

    let mut referenced = BTreeSet::new();
    for dir_entry in fs::read_dir(history_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_dir_failed",
            error = error
        )
        .to_string()
    })? {
        let dir_entry = dir_entry.map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_dir_entry_failed",
                error = error
            )
            .to_string()
        })?;
        let entry_dir = dir_entry.path();
        if !entry_dir.is_dir() || !entry_dir.join(HISTORY_ENTRY_FILE).exists() {
            continue;
        }
        let delta_path = entry_dir.join(HISTORY_DELTA_FILE);
        let Ok(compressed) = fs::read(delta_path) else {
            continue;
        };
        let Ok(raw) = zstd::decode_all(compressed.as_slice()) else {
            continue;
        };
        let Ok(stored_change) = serde_json::from_slice::<MapHistoryStoredChange>(&raw) else {
            continue;
        };
        collect_stored_change_hashes(&stored_change, &mut referenced);
    }

    remove_unreferenced_history_objects(&object_dir, &referenced)
}

fn collect_stored_change_hashes(
    stored_change: &MapHistoryStoredChange,
    hashes: &mut BTreeSet<String>,
) {
    for delta in &stored_change.raw_records {
        collect_stored_value_hash(delta.before.as_ref(), hashes);
        collect_stored_value_hash(delta.after.as_ref(), hashes);
    }
    if let Some(delta) = &stored_change.level_dat {
        collect_stored_value_hash(delta.before.as_ref(), hashes);
        collect_stored_value_hash(delta.after.as_ref(), hashes);
    }
}

fn collect_stored_value_hash(value: Option<&StoredHistoryValue>, hashes: &mut BTreeSet<String>) {
    if let Some(StoredHistoryValue::Blob(reference)) = value {
        hashes.insert(reference.sha256.clone());
    }
}

fn remove_unreferenced_history_objects(
    object_dir: &Path,
    referenced: &BTreeSet<String>,
) -> Result<(), String> {
    for shard_entry in fs::read_dir(object_dir).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_history_object_dir_failed",
            error = error
        )
        .to_string()
    })? {
        let shard_entry = shard_entry.map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_object_dir_entry_failed",
                error = error
            )
            .to_string()
        })?;
        let shard_path = shard_entry.path();
        if !shard_path.is_dir() {
            continue;
        }
        for object_entry in fs::read_dir(&shard_path).map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_history_object_shard_failed",
                error = error
            )
            .to_string()
        })? {
            let object_entry = object_entry.map_err(|error| {
                t!(
                    "MapViewer.history.map_history.read_history_object_entry_failed",
                    error = error
                )
                .to_string()
            })?;
            let path = object_entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !referenced.contains(stem) {
                fs::remove_file(&path).map_err(|error| {
                    t!(
                        "MapViewer.history.map_history.delete_history_object_failed",
                        path = path.display().to_string(),
                        error = error
                    )
                    .to_string()
                })?;
            }
        }
        if shard_path
            .read_dir()
            .map_err(|error| {
                t!(
                    "MapViewer.history.map_history.read_history_object_shard_failed",
                    error = error
                )
                .to_string()
            })?
            .next()
            .is_none()
        {
            fs::remove_dir(&shard_path).map_err(|error| {
                t!(
                    "MapViewer.history.map_history.delete_history_object_shard_failed",
                    path = shard_path.display().to_string(),
                    error = error
                )
                .to_string()
            })?;
        }
    }
    Ok(())
}

/// Only one transition may be pending per world. The original history delta
/// remains authoritative; this small record never contains a second copy of it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingHistoryStatus {
    entry_id: String,
    from_status: MapHistoryEntryStatus,
    from_order: u64,
    to_status: MapHistoryEntryStatus,
    to_order: u64,
    #[serde(default)]
    applied: bool,
}

impl PendingHistoryStatus {
    fn new(entry: &MapHistoryEntry, direction: HistoryDirection) -> Self {
        Self {
            entry_id: entry.id.clone(),
            from_status: entry.status.clone(),
            from_order: entry.status_micros,
            to_status: match direction {
                HistoryDirection::Undo => MapHistoryEntryStatus::Undone,
                HistoryDirection::Redo => MapHistoryEntryStatus::Success,
            },
            to_order: next_history_order(),
            applied: false,
        }
    }

    fn direction(&self) -> Result<HistoryDirection, String> {
        match (&self.from_status, &self.to_status) {
            (MapHistoryEntryStatus::Success, MapHistoryEntryStatus::Undone) => Ok(HistoryDirection::Undo),
            (MapHistoryEntryStatus::Undone, MapHistoryEntryStatus::Success) => Ok(HistoryDirection::Redo),
            _ => Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string()),
        }
    }
}

fn lock_history_status(history_dir: &Path) -> Result<fs::File, String> {
    let path = history_dir.join(HISTORY_STATUS_LOCK);
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(path).map_err(|error| error.to_string())?;
    file.try_lock().map_err(|error| {
        t!("MapViewer.history.map_history.pending_status_busy", error = error).to_string()
    })?;
    Ok(file)
}

fn save_pending_history(history_dir: &Path, pending: &PendingHistoryStatus) -> Result<(), String> {
    let bytes = serde_json::to_vec(pending).map_err(|error| error.to_string())?;
    write_atomic(history_dir.join(HISTORY_STATUS_PENDING), &bytes)?;
    sync_history_directory(history_dir)
}

// Unix needs the containing directory synced separately from the temp file
// for the journal's rename to become durable. Windows uses the native
// tempfile replacement and flushes file contents before publication.
fn sync_history_directory(history_dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    fs::File::open(history_dir).and_then(|dir| dir.sync_all()).map_err(|error| error.to_string())?;
    #[cfg(not(unix))]
    let _ = history_dir;
    Ok(())
}

fn clear_pending_history(history_dir: &Path) -> Result<(), String> {
    fs::remove_file(history_dir.join(HISTORY_STATUS_PENDING)).map_err(|error| error.to_string())?;
    sync_history_directory(history_dir)
}

fn read_pending_entry(history_dir: &Path, pending: &PendingHistoryStatus) -> Result<(PathBuf, MapHistoryEntry), String> {
    let id = Path::new(&pending.entry_id);
    if !matches!(id.components().next(), Some(std::path::Component::Normal(_))) || id.components().count() != 1 {
        return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
    }
    let path = history_dir.join(id).join(HISTORY_ENTRY_FILE);
    let raw = fs::read(&path).map_err(|error| error.to_string())?;
    let entry = serde_json::from_slice::<MapHistoryEntry>(&raw).map_err(|error| error.to_string())?;
    if entry.id != pending.entry_id {
        return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
    }
    Ok((path, entry))
}

fn publish_pending_status(history_dir: &Path, pending: &PendingHistoryStatus) -> Result<(), String> {
    let (path, mut entry) = read_pending_entry(history_dir, pending)?;
    if entry.status != pending.to_status || entry.status_micros != pending.to_order {
        if entry.status != pending.from_status || entry.status_micros != pending.from_order {
            return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
        }
        entry.status = pending.to_status.clone();
        entry.status_micros = pending.to_order;
        entry.error = None;
        let bytes = serde_json::to_vec_pretty(&entry).map_err(|error| error.to_string())?;
        write_atomic(path, &bytes)?;
    }
    // Keep the durable intent until the new entry metadata is durable, too.
    sync_history_directory(&history_dir.join(&pending.entry_id))?;
    clear_pending_history(history_dir)
}

/// Recover only metadata; never replay world mutation. If the original write
/// was interrupted in the commit window, exact affected bytes distinguish
/// source, target and conflict. A conflicting edit leaves the intent intact.
fn recover_pending_history(world_path: &Path, history_dir: &Path) -> Result<bool, String> {
    let Some(raw) = read_optional_file(history_dir.join(HISTORY_STATUS_PENDING))? else {
        return Ok(false);
    };
    let pending = serde_json::from_slice::<PendingHistoryStatus>(&raw).map_err(|error| error.to_string())?;
    let direction = pending.direction()?;
    let (_, entry) = read_pending_entry(history_dir, &pending)?;
    HISTORY_ORDER.fetch_max(pending.to_order, Ordering::Relaxed);
    if entry.status == pending.to_status && entry.status_micros == pending.to_order {
        publish_pending_status(history_dir, &pending)?;
        return Ok(true);
    }
    if entry.status != pending.from_status || entry.status_micros != pending.from_order {
        return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
    }
    if pending.applied {
        publish_pending_status(history_dir, &pending)?;
        return Ok(true);
    }
    // A later history entry can make byte equality ambiguous. Do not guess.
    if read_history_entries(history_dir)?.iter().any(|other| other.creation_order() > pending.to_order) {
        return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string());
    }
    let change = read_history_change(history_dir, &pending.entry_id)?;
    if change.level_dat.is_some() && !change.raw_records.is_empty() {
        return Err(t!("MapViewer.history.map_history.mixed_level_dat_and_leveldb_unsupported").to_string());
    }
    let world = World::open(world_path, bedrock_world::OpenOptions { read_only: false, ..Default::default() })
        .map_err(|error| error.to_string())?;
    match history_transition_matches(world_path, &world, &change, direction)? {
        (_, true) => publish_pending_status(history_dir, &pending)?,
        (true, false) => clear_pending_history(history_dir)?,
        (false, false) => return Err(t!("MapViewer.history.map_history.pending_status_blocked").to_string()),
    }
    Ok(true)
}

fn history_transition_matches(
    world_path: &Path,
    world: &World,
    change: &MapHistoryChange,
    direction: HistoryDirection,
) -> Result<(bool, bool), String> {
    let mut before = true;
    let mut after = true;
    for delta in &change.raw_records {
        let current = world.storage().get(&delta.key).map_err(|error| error.to_string())?;
        before &= current.as_deref() == delta.before.as_deref();
        after &= current.as_deref() == delta.after.as_deref();
    }
    if let Some(delta) = &change.level_dat {
        let current = read_optional_file(world_path.join("level.dat"))?;
        before &= current == delta.before;
        after &= current == delta.after;
    }
    Ok(match direction {
        HistoryDirection::Undo => (after, before),
        HistoryDirection::Redo => (before, after),
    })
}

fn read_optional_file(path: impl AsRef<Path>) -> Result<Option<Vec<u8>>, String> {
    let path = path.as_ref();
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(t!(
            "MapViewer.history.map_history.read_file_failed",
            path = path.display().to_string(),
            error = error
        )
        .to_string()),
    }
}

fn write_optional_file(path: impl AsRef<Path>, value: Option<&[u8]>) -> Result<(), String> {
    let path = path.as_ref();
    match value {
        Some(bytes) => write_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(t!(
                "MapViewer.history.map_history.delete_file_failed",
                path = path.display().to_string(),
                error = error
            )
            .to_string()),
        },
    }
}

fn write_atomic(path: impl AsRef<Path>, bytes: &[u8]) -> Result<(), String> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            t!(
                "MapViewer.history.map_history.create_dir_failed",
                path = parent.display().to_string(),
                error = error
            )
            .to_string()
        })?;
    }
    let parent = path.parent().ok_or_else(|| "history file has no parent".to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        t!("MapViewer.history.map_history.write_temp_file_failed", path = path.display().to_string(), error = error).to_string()
    })?;
    temp.write_all(bytes).map_err(|error| {
        t!("MapViewer.history.map_history.write_temp_file_failed", path = temp.path().display().to_string(), error = error).to_string()
    })?;
    #[cfg(unix)]
    match fs::metadata(path) {
        Ok(metadata) => temp.as_file().set_permissions(metadata.permissions()).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {},
        Err(error) => return Err(error.to_string()),
    }
    temp.as_file().sync_all().map_err(|error| {
        t!("MapViewer.history.map_history.write_temp_file_failed", path = temp.path().display().to_string(), error = error).to_string()
    })?;
    // persist replaces the destination atomically on supported Windows/Unix
    // filesystems. On failure the old name is untouched and the temp is removed.
    #[cfg(test)]
    if HISTORY_REPLACE_FAILURE.with(|failure| failure.borrow().as_deref() == Some(path)) {
        return Err("injected history replacement failure".to_string());
    }
    temp.persist(path).map_err(|error| {
        t!("MapViewer.history.map_history.commit_file_failed", path = path.display().to_string(), error = error.error).to_string()
    })?;
    Ok(())
}

fn dir_size(path: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    for entry in fs::read_dir(path).map_err(|error| {
        t!(
            "MapViewer.history.map_history.read_dir_failed",
            error = error
        )
        .to_string()
    })? {
        let entry = entry.map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_dir_entry_failed",
                error = error
            )
            .to_string()
        })?;
        let metadata = entry.metadata().map_err(|error| {
            t!(
                "MapViewer.history.map_history.read_file_metadata_failed",
                error = error
            )
            .to_string()
        })?;
        if metadata.is_dir() {
            total = total.saturating_add(dir_size(&entry.path())?);
        } else {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

fn remove_dir_all_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(t!(
            "MapViewer.history.map_history.delete_history_dir_failed",
            path = path.display().to_string(),
            error = error
        )
        .to_string()),
    }
}

fn world_history_id(world_path: &Path) -> String {
    let canonical = world_path
        .canonicalize()
        .unwrap_or_else(|_| world_path.to_path_buf());
    let mut hasher = RenderFingerprint::new();
    canonical.to_string_lossy().hash(&mut hasher);
    canonical
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.hex()
}

fn new_history_id() -> String {
    format!("{}-{}", now_secs(), uuid::Uuid::new_v4())
}

fn next_history_order() -> u64 {
    let micros = UNIX_EPOCH.elapsed().map_or(0, |elapsed| {
        u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
    });
    let previous = HISTORY_ORDER.try_update(Ordering::Relaxed, Ordering::Relaxed,
        |last| Some(micros.max(last.saturating_add(1))))
        .expect("history clock always advances");
    micros.max(previous.saturating_add(1))
}

fn now_secs() -> u64 {
    UNIX_EPOCH.elapsed().map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
thread_local! {
    static HISTORY_REPLACE_FAILURE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::{
        HISTORY_OBJECT_STORE_DIR, MapHistoryCapture, MapHistoryChange, MapHistoryEntryKind,
        RawRecordDelta, build_raw_record_deltas, complete_snapshot, history_applied_change,
        now_secs, prune_history, read_history_change, world_history_id,
    };
    use bedrock_world::{ActorDigestKey, ChunkKey, ChunkPos, ChunkRecordTag, Dimension};
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    fn test_world_path(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }


    // These tests carry explicit history roots, not the user's BMCBL directory.
    const PROBE_KEY: &[u8] = b"bmcbl-history-fixture";
    fn isolated_world() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let sandbox = tempfile::tempdir().unwrap();
        let world_path = sandbox.path().join("world");
        let history = sandbox.path().join("history");
        bedrock_world::world::FlatWorldPlan::parse(1, 1, "stone*1").unwrap()
            .create_new(&world_path, bedrock_world::world::CreateOptions::new("isolated history", 1)).unwrap();
        fs::create_dir(&history).unwrap();
        (sandbox, world_path, history)
    }

    fn set_probe(world_path: &std::path::Path, value: &[u8]) {
        let world = super::World::open(world_path, bedrock_world::OpenOptions { read_only: false, ..Default::default() }).unwrap();
        let mut txn = world.transaction();
        txn.put_raw_key(super::Bytes::copy_from_slice(PROBE_KEY), super::Bytes::copy_from_slice(value));
        txn.commit().unwrap();
    }

    fn get_probe(world_path: &std::path::Path) -> Vec<u8> {
        let world = super::open_world_readonly(world_path).unwrap();
        world.storage().get(PROBE_KEY).unwrap().unwrap().to_vec()
    }

    fn history_fixture(history: &std::path::Path, world: &std::path::Path, change: &MapHistoryChange) -> super::MapHistoryEntry {
        let order = super::next_history_order();
        let mut entry = super::MapHistoryEntry {
            id: super::new_history_id(), timestamp_secs: now_secs(), order_micros: order,
            status_micros: order, kind: MapHistoryEntryKind::RecordSave, label: "isolated".into(),
            message: "fixture".into(), world_path: world.display().to_string(),
            chunks: Vec::new(), raw_delta_count: change.raw_records.len(), raw_delta_bytes: 0,
            stored_bytes: 0, stored_object_count: 0, reused_object_count: 0,
            storage_format: super::HISTORY_STORAGE_OBJECT_STORE_V1.into(),
            level_dat_changed: change.level_dat.is_some(), status: super::MapHistoryEntryStatus::Success,
            error: None,
        };
        super::write_history_entry(history, &mut entry, change).unwrap();
        entry
    }

    fn raw_fixture(history: &std::path::Path, world: &std::path::Path) -> super::MapHistoryEntry {
        set_probe(world, b"new");
        history_fixture(history, world, &MapHistoryChange {
            raw_records: vec![RawRecordDelta {
                key: PROBE_KEY.to_vec(), before: Some(b"old".to_vec()), after: Some(b"new".to_vec())
            }],
            level_dat: None,
        })
    }

    struct ReplacementFailure;
    impl ReplacementFailure {
        fn for_path(path: PathBuf) -> Self {
            super::HISTORY_REPLACE_FAILURE.with(|slot| { *slot.borrow_mut() = Some(path); });
            Self
        }
    }
    impl Drop for ReplacementFailure {
        fn drop(&mut self) {
            super::HISTORY_REPLACE_FAILURE.with(|slot| { slot.borrow_mut().take(); });
        }
    }

    #[test]
    fn history_atomic_replacement_never_removes_old_file_on_failure() {
        let sandbox = tempfile::tempdir().unwrap();
        let path = sandbox.path().join("level.dat");
        let other = sandbox.path().join("level.tmp");
        fs::write(&path, b"original bytes").unwrap();
        fs::write(&other, b"unrelated preexisting temporary file").unwrap();
        let inject = ReplacementFailure::for_path(path.clone());
        assert!(super::write_atomic(&path, b"replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original bytes");
        assert_eq!(fs::read(&other).unwrap(), b"unrelated preexisting temporary file");
        assert_eq!(fs::read_dir(sandbox.path()).unwrap().count(), 2, "failed temp must be cleaned");
        drop(inject);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            // A real Windows handle refuses deleting/replacing this file.
            let handle = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
            assert!(super::write_atomic(&path, b"replacement").is_err());
            assert_eq!(fs::read(&path).unwrap(), b"original bytes");
            drop(handle);
        }
        super::write_atomic(&path, b"replacement").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    fn history_status_failure_reopen_recovers_without_reapplying_undo_or_redo() {
        use super::{HistoryDirection as Direction, MapHistoryEntryStatus as Status};
        let (_sandbox, world, history) = isolated_world();
        let entry = raw_fixture(&history, &world);
        let entry_path = history.join(&entry.id).join(super::HISTORY_ENTRY_FILE);
        let original = fs::read(&entry_path).unwrap();
        let inject = ReplacementFailure::for_path(entry_path.clone());
        let undo = super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).unwrap();
        assert!(undo.history_status_pending);
        assert_eq!(get_probe(&world), b"old");
        assert_eq!(fs::read(&entry_path).unwrap(), original);
        assert!(super::list_history_at(&world, &history).is_err());
        assert!(super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).is_err());
        assert_eq!(get_probe(&world), b"old");
        prune_history(&history, 0, 0).unwrap();
        assert!(entry_path.exists(), "recoverable history must be pinned");
        drop(inject);
        // A retry restores the prior status but never starts another edit.
        assert!(super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).is_err());
        let entries = super::list_history_at(&world, &history).unwrap();
        assert_eq!(entries[0].status, Status::Undone);
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
        assert_eq!(get_probe(&world), b"old");

        let inject = ReplacementFailure::for_path(entry_path.clone());
        let redo = super::apply_history_step(&world, &history, Direction::Redo, &super::CancelFlag::new(), |_| {}).unwrap();
        assert!(redo.history_status_pending);
        assert_eq!(get_probe(&world), b"new");
        drop(inject);
        let entries = super::list_history_at(&world, &history).unwrap();
        assert_eq!(entries[0].status, Status::Success);
        assert_eq!(get_probe(&world), b"new");
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
        // Normal undo/redo remains usable after recovery.
        assert!(!super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).unwrap().history_status_pending);
        assert_eq!(get_probe(&world), b"old");
        assert!(!super::apply_history_step(&world, &history, Direction::Redo, &super::CancelFlag::new(), |_| {}).unwrap().history_status_pending);
        assert_eq!(get_probe(&world), b"new");
    }

    #[test]
    fn history_prepared_intent_recovers_source_target_and_conflict_without_world_writes() {
        use super::{HistoryDirection as Direction, MapHistoryEntryStatus as Status, PendingHistoryStatus};
        let (_sandbox, world, history) = isolated_world();
        let entry = raw_fixture(&history, &world);
        let pending = PendingHistoryStatus::new(&entry, Direction::Undo);
        // Crash just before any world write: source remains authoritative.
        super::save_pending_history(&history, &pending).unwrap();
        let entries = super::list_history_at(&world, &history).unwrap();
        assert_eq!(entries[0].status, Status::Success);
        assert_eq!(get_probe(&world), b"new");
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
        // Unknown changed value: no history status guessed, no mutation on retry.
        super::save_pending_history(&history, &pending).unwrap();
        set_probe(&world, b"external");
        assert!(super::list_history_at(&world, &history).is_err());
        assert!(super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).is_err());
        assert!(history.join(super::HISTORY_STATUS_PENDING).exists());
        assert_eq!(get_probe(&world), b"external");
        // Crash just after actual DB commit: exact target, repair only entry.json.
        set_probe(&world, b"old");
        let entries = super::list_history_at(&world, &history).unwrap();
        assert_eq!(entries[0].status, Status::Undone);
        assert_eq!(entries[0].status_micros, pending.to_order);
        assert_eq!(get_probe(&world), b"old");
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
    }

    #[test]
    fn history_level_dat_replacement_failure_leaves_old_metadata_and_status() {
        use super::{HistoryDirection as Direction, MapHistoryEntryStatus as Status, LevelDatDelta};
        let (_sandbox, world, history) = isolated_world();
        // Both before and after are real Bedrock metadata, not a fake world file.
        let other = tempfile::tempdir().unwrap();
        let other_world = other.path().join("world");
        bedrock_world::world::FlatWorldPlan::parse(1, 1, "stone*1").unwrap()
            .create_new(&other_world, bedrock_world::world::CreateOptions::new("previous history", 2)).unwrap();
        let level = world.join("level.dat");
        let current = fs::read(&level).unwrap();
        let prior = fs::read(other_world.join("level.dat")).unwrap();
        assert_ne!(prior, current);
        let entry = history_fixture(&history, &world, &MapHistoryChange {
            raw_records: Vec::new(), level_dat: Some(LevelDatDelta {before: Some(prior.clone()), after: Some(current.clone())}),
        });
        let inject = ReplacementFailure::for_path(level.clone());
        assert!(super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).is_err());
        assert_eq!(fs::read(&level).unwrap(), current);
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
        assert_eq!(super::list_history_at(&world, &history).unwrap()[0].status, Status::Success);
        drop(inject);
        assert!(!super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).unwrap().history_status_pending);
        assert_eq!(fs::read(&level).unwrap(), prior);
        assert_eq!(super::list_history_at(&world, &history).unwrap()[0].id, entry.id);
        assert!(!super::apply_history_step(&world, &history, Direction::Redo, &super::CancelFlag::new(), |_| {}).unwrap().history_status_pending);
        assert_eq!(fs::read(&level).unwrap(), current);
    }

    #[test]
    fn history_mixed_change_is_rejected_without_preparing_or_writing_world() {
        use super::{HistoryDirection as Direction, MapHistoryEntryStatus as Status, LevelDatDelta};
        let (_sandbox, world, history) = isolated_world();
        set_probe(&world, b"new");
        let level = world.join("level.dat");
        let current = fs::read(&level).unwrap();
        let entry = history_fixture(&history, &world, &MapHistoryChange {
            raw_records: vec![RawRecordDelta {key: PROBE_KEY.to_vec(), before: Some(b"old".to_vec()), after: Some(b"new".to_vec())}],
            level_dat: Some(LevelDatDelta { before: None, after: Some(current.clone()) }),
        });
        let original = fs::read(history.join(&entry.id).join(super::HISTORY_ENTRY_FILE)).unwrap();
        assert!(super::apply_history_step(&world, &history, Direction::Undo, &super::CancelFlag::new(), |_| {}).is_err());
        assert_eq!(get_probe(&world), b"new");
        assert_eq!(fs::read(level).unwrap(), current);
        assert_eq!(fs::read(history.join(&entry.id).join(super::HISTORY_ENTRY_FILE)).unwrap(), original);
        assert_eq!(super::list_history_at(&world, &history).unwrap()[0].status, Status::Success);
        assert!(!history.join(super::HISTORY_STATUS_PENDING).exists());
    }

    #[test]
    fn per_world_history_status_lock_rejects_same_resource_and_allows_other_world() {
        let (_sandbox, world, history) = isolated_world();
        let (_other, _other_world, other_history) = isolated_world();
        let _first = super::lock_history_status(&history).unwrap();
        assert!(super::lock_history_status(&history).is_err());
        assert!(super::list_history_at(&world, &history).is_err());
        let _second = super::lock_history_status(&other_history).unwrap();
    }

    #[test]
    fn world_history_id_is_stable_when_level_dat_changes() {
        let world_path = test_world_path("map-history-id");
        fs::create_dir_all(&world_path).expect("create world");
        fs::write(world_path.join("level.dat"), b"before").expect("write level");
        let before = world_history_id(&world_path);
        fs::write(world_path.join("level.dat"), b"after").expect("write level again");

        assert_eq!(world_history_id(&world_path), before);
    }

    #[test]
    fn raw_record_deltas_represent_create_update_and_delete() {
        let created_key = b"created".to_vec();
        let updated_key = b"updated".to_vec();
        let deleted_key = b"deleted".to_vec();
        let unchanged_key = b"unchanged".to_vec();
        let raw_keys = [
            created_key.clone(),
            updated_key.clone(),
            deleted_key.clone(),
            unchanged_key.clone(),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        let before = [
            (updated_key.clone(), Some(b"old".to_vec())),
            (deleted_key.clone(), Some(b"gone".to_vec())),
            (unchanged_key.clone(), Some(b"same".to_vec())),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();
        let after = [
            (created_key.clone(), Some(b"new".to_vec())),
            (updated_key.clone(), Some(b"fresh".to_vec())),
            (unchanged_key.clone(), Some(b"same".to_vec())),
        ]
        .into_iter()
        .collect::<BTreeMap<_, _>>();

        let (deltas, bytes) = build_raw_record_deltas(&before, &raw_keys, |key| {
            Ok(after.get(key).cloned().unwrap_or(None))
        })
        .expect("build deltas");

        assert!(bytes > 0);
        assert_eq!(deltas.len(), 3);
        assert!(deltas.iter().any(|delta| {
            delta.key == created_key
                && delta.before.is_none()
                && delta.after == Some(b"new".to_vec())
        }));
        assert!(deltas.iter().any(|delta| {
            delta.key == updated_key
                && delta.before == Some(b"old".to_vec())
                && delta.after == Some(b"fresh".to_vec())
        }));
        assert!(deltas.iter().any(|delta| {
            delta.key == deleted_key
                && delta.before == Some(b"gone".to_vec())
                && delta.after.is_none()
        }));
    }

    #[test]
    fn history_applied_change_decodes_raw_delta_chunks() {
        let chunk = ChunkPos {
            x: 12,
            z: -7,
            dimension: Dimension::Nether,
        };
        let digest_chunk = ChunkPos {
            x: -2,
            z: 5,
            dimension: Dimension::Overworld,
        };
        let change = MapHistoryChange {
            raw_records: vec![
                RawRecordDelta {
                    key: ChunkKey::new(chunk, ChunkRecordTag::Data2D)
                        .encode()
                        .to_vec(),
                    before: None,
                    after: Some(vec![1]),
                },
                RawRecordDelta {
                    key: ActorDigestKey::new(digest_chunk).storage_key().to_vec(),
                    before: Some(vec![2]),
                    after: Some(vec![3]),
                },
            ],
            level_dat: None,
        };

        let applied_change = history_applied_change(BTreeSet::new(), &change);

        assert_eq!(
            applied_change.affected_chunks,
            [chunk, digest_chunk].into_iter().collect()
        );
        assert!(!applied_change.refresh_all_tiles);
        assert!(!applied_change.level_dat_changed);
    }

    #[test]
    fn history_applied_change_refreshes_all_tiles_for_unmapped_raw_delta() {
        let change = MapHistoryChange {
            raw_records: vec![RawRecordDelta {
                key: b"~local_player".to_vec(),
                before: Some(vec![1]),
                after: Some(vec![2]),
            }],
            level_dat: None,
        };

        let applied_change = history_applied_change(BTreeSet::new(), &change);

        assert!(applied_change.affected_chunks.is_empty());
        assert!(applied_change.refresh_all_tiles);
    }

    #[test]
    fn restore_protection_point_writes_snapshot_delta() {
        let history_dir = test_world_path("map-history-snapshot");
        let capture = MapHistoryCapture {
            id: "snapshot".to_string(),
            timestamp_secs: now_secs(),
            order_micros: super::next_history_order(),
            kind: MapHistoryEntryKind::RestorePoint,
            label: "protect".to_string(),
            world_path: test_world_path("map-history-snapshot-world"),
            history_dir: history_dir.clone(),
            chunks: BTreeSet::new(),
            raw_keys: [b"k".to_vec()].into_iter().collect(),
            before_raw_records: [(b"k".to_vec(), Some(b"v".to_vec()))].into_iter().collect(),
            before_level_dat: Some(Some(b"level".to_vec())),
        };

        let entry = complete_snapshot(capture, "protect").expect("write snapshot");
        let change = read_history_change(&history_dir, &entry.id).expect("read change");

        assert_eq!(change.raw_records[0].before, Some(b"v".to_vec()));
        assert_eq!(change.raw_records[0].after, Some(b"v".to_vec()));
        assert!(change.level_dat.is_some());
    }

    #[test]
    fn repeated_large_history_values_reuse_object_store_blob() {
        let history_dir = test_world_path("map-history-objects");
        let large_value = vec![7u8; 4096];

        let first_capture = MapHistoryCapture {
            id: "first".to_string(),
            timestamp_secs: now_secs(),
            order_micros: super::next_history_order(),
            kind: MapHistoryEntryKind::RestorePoint,
            label: "first".to_string(),
            world_path: test_world_path("map-history-object-world-1"),
            history_dir: history_dir.clone(),
            chunks: BTreeSet::new(),
            raw_keys: [b"k".to_vec()].into_iter().collect(),
            before_raw_records: [(b"k".to_vec(), Some(large_value.clone()))]
                .into_iter()
                .collect(),
            before_level_dat: None,
        };
        let second_capture = MapHistoryCapture {
            id: "second".to_string(),
            timestamp_secs: now_secs(),
            order_micros: super::next_history_order(),
            kind: MapHistoryEntryKind::RestorePoint,
            label: "second".to_string(),
            world_path: test_world_path("map-history-object-world-2"),
            history_dir: history_dir.clone(),
            chunks: BTreeSet::new(),
            raw_keys: [b"k".to_vec()].into_iter().collect(),
            before_raw_records: [(b"k".to_vec(), Some(large_value.clone()))]
                .into_iter()
                .collect(),
            before_level_dat: None,
        };

        let first = complete_snapshot(first_capture, "first").expect("write first");
        let second = complete_snapshot(second_capture, "second").expect("write second");
        let first_change = read_history_change(&history_dir, &first.id).expect("read first");
        let second_change = read_history_change(&history_dir, &second.id).expect("read second");

        assert_eq!(first.stored_object_count, 1);
        assert!(second.reused_object_count >= 1);
        assert_eq!(
            first_change.raw_records[0].before,
            Some(large_value.clone())
        );
        assert_eq!(second_change.raw_records[0].after, Some(large_value));
    }

    #[test]
    fn prune_history_keeps_referenced_shared_objects() {
        let history_dir = test_world_path("map-history-prune-objects");
        let large_value = vec![3u8; 4096];
        let capture = MapHistoryCapture {
            id: "kept".to_string(),
            timestamp_secs: now_secs(),
            order_micros: super::next_history_order(),
            kind: MapHistoryEntryKind::RestorePoint,
            label: "kept".to_string(),
            world_path: test_world_path("map-history-prune-world"),
            history_dir: history_dir.clone(),
            chunks: BTreeSet::new(),
            raw_keys: [b"k".to_vec()].into_iter().collect(),
            before_raw_records: [(b"k".to_vec(), Some(large_value))].into_iter().collect(),
            before_level_dat: None,
        };
        let entry = complete_snapshot(capture, "kept").expect("write snapshot");

        prune_history(&history_dir, 60, u64::MAX).expect("prune history");
        let change = read_history_change(&history_dir, &entry.id).expect("read kept");

        assert_eq!(change.raw_records.len(), 1);
        assert!(history_dir.join(HISTORY_OBJECT_STORE_DIR).exists());
    }
}
