use super::editor::*;
use super::generator_panel::GeneratorPanelState;
use super::image_generator_panel::ImageGeneratorPanelState;
use super::input::new_field;
use super::map_image_panel::MapImagePanelState;
use super::panels::*;
use super::player_workspace::*;
use super::players::*;
use super::prelude::*;
pub(super) use super::query_cache::MapQueryBudget;
use super::render_support::cpu_chunk_batch_size;
use super::tile_state::*;
use super::viewport::*;
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{ProgressUpdate, TaskFinishStatus};
use crate::ui::components::numeric_field::NumericField;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) const CHUNKS_PER_REGION: u32 = 32;
pub(super) const CHUNKS_PER_TILE: u32 = 8;
pub(super) const TILE_WORLD_BLOCKS: i32 = 128;
pub(super) const UI_BLOCKS_PER_PIXEL: u32 = 1;
pub(super) const UI_PIXELS_PER_BLOCK: u32 = 4;
pub(super) const DEFAULT_TILE_SIZE: f32 = 512.0;
pub(super) const PREFETCH_RADIUS: i32 = 0;
pub(super) const RETAIN_RADIUS: i32 = 1;
pub(super) const INTERACTION_RETAIN_RADIUS: i32 = 3;
pub(super) const DRAG_CANVAS_SYNC_INTERVAL: Duration = Duration::from_millis(16);
pub(super) const VIEWPORT_INTERACTION_IDLE_DELAY: Duration = Duration::from_millis(120);
pub(super) const MAP_MEMORY_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const DRAG_RENDER_IMAGE_EVICTION_DELAY: Duration = Duration::from_millis(120);
pub(super) const DRAG_RENDER_IMAGE_EVICTION_FLUSH_LIMIT: usize = 64;
pub(super) const MAX_TILE_SPAN_PER_AXIS: i32 = 1280;
pub(super) const MAX_VIEWPORT_COMPOSITE_DIMENSION: u32 = 4096;
pub(super) const MIN_VIEWPORT_COMPOSITE_OVERSCAN_PX: f32 = 64.0;
pub(super) const MAX_VIEWPORT_COMPOSITE_OVERSCAN_PX: f32 = 256.0;
pub(super) const DEFAULT_CPU_PERCENT: u8 = 60;
pub(super) const RENDER_PIPELINE_DEPTH: usize = 32;
pub(super) const RENDER_REGION_CACHE_ENTRIES: usize = 32;
pub(super) const MIN_UI_TILE_MEMORY_BUDGET_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_UI_TILE_MEMORY_BUDGET_BYTES: usize = 96 * 1024 * 1024;
pub(super) const MIN_RENDER_MEMORY_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
pub(super) const MAX_RENDER_MEMORY_BUDGET_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MIN_RENDER_STAGING_POOL_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_RENDER_STAGING_POOL_BYTES: usize = 128 * 1024 * 1024;
pub(super) const RENDER_CPU_ENCODE_WORKERS: usize = 1;
pub(super) const RENDER_UI_BATCH_TILES: usize = 24;
// Keep cache probing and cold-tile rendering in separate bounded batches.
pub(super) const MAX_CONCURRENT_RENDER_BATCHES: usize = 2;
pub(super) const RENDER_STREAM_GROUP_TILES: usize = 4;
pub(super) const MIN_VIEWPORT_SCALE: f32 = 0.03125;
pub(super) const MAX_VIEWPORT_SCALE: f32 = 8.0;
pub(super) const TILE_SEAM_BLEED_PX: f32 = 0.0;
pub(super) const TILE_READY_BATCH_LIMIT: usize = 16;
pub(super) const TILE_READY_BATCH_INTERVAL: Duration = Duration::from_millis(33);
pub(super) const FIRST_REVEAL_READY_BATCH_LIMIT: usize = 4;
pub(super) const FIRST_REVEAL_READY_BATCH_INTERVAL: Duration = Duration::from_millis(16);
pub(super) const QUICK_REVEAL_TILE_FRAME_INTERVAL: Duration = Duration::from_millis(8);
pub(super) const FIRST_VISIBLE_BATCH_LIMIT: usize = 4;
pub(super) const OVERVIEW_VISIBLE_TILE_THRESHOLD: usize = 256;
pub(super) const OVERVIEW_VISIBLE_BATCH_LIMIT: usize = 24;
pub(super) const OVERVIEW_FIRST_VISIBLE_BATCH_LIMIT: usize = 16;
pub(super) const VISIBLE_TILE_FOREGROUND_WORK_LIMIT: usize = usize::MAX;
pub(super) const INTERACTION_VISIBLE_TILE_FOREGROUND_WORK_LIMIT: usize = 48;

pub(super) type TileChunkPositions = Arc<[ChunkPos]>;
pub(super) type TileChunkIndex = BTreeMap<(i32, i32), TileChunkPositions>;
pub(super) const DRAG_VISIBLE_BATCH_LIMIT: usize = 16;
pub(super) const VIEWPORT_WORK_REFRESH_INTERVAL: Duration = Duration::from_millis(16);
#[derive(Clone, Default)]
pub(super) struct PhysicalRenderBatchBudget {
    active: Arc<AtomicUsize>,
}

impl PhysicalRenderBatchBudget {
    pub(super) fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn try_acquire(&self, limit: usize) -> Option<PhysicalRenderBatchPermit> {
        self.active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < limit.max(1)).then_some(active.saturating_add(1))
            })
            .ok()?;
        Some(PhysicalRenderBatchPermit {
            active: Arc::clone(&self.active),
        })
    }
}

pub(super) struct PhysicalRenderBatchPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for PhysicalRenderBatchPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) const VIEWPORT_TILE_SYNC_INTERVAL: Duration = Duration::from_millis(80);
pub(super) const VISIBLE_TILE_LOG_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const TILE_MEMORY_TRIM_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const CHUNK_TRANSFER_FINISHED_RETENTION: Duration = Duration::from_secs(6);
pub(super) const MAP_CLICK_DRAG_THRESHOLD_PX: f32 = 4.0;

#[derive(Clone)]
pub struct Init {
    pub version: Option<ManagedVersionEntry>,
    pub world_name: SharedString,
    pub world_path: PathBuf,
    pub initial_mode: RenderMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewerMode {
    Surface,
    Biome,
    Height,
    Layer,
    Cave,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RenderCpuBudget;

impl Default for RenderCpuBudget {
    fn default() -> Self {
        Self
    }
}

impl RenderCpuBudget {
    pub(super) const fn percent(self) -> u8 {
        DEFAULT_CPU_PERCENT
    }

    pub(super) fn available_threads() -> usize {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .max(1)
    }

    pub(super) fn thread_count(self) -> usize {
        let available = Self::available_threads();
        let requested = available
            .saturating_mul(usize::from(self.percent()))
            .saturating_add(99)
            / 100;
        let interactive_cap = available.saturating_sub(1).max(1);
        requested.clamp(1, interactive_cap)
    }

    pub(super) fn tile_batch_size(self) -> usize {
        self.thread_count().saturating_mul(4).clamp(1, 64)
    }

    pub(super) fn render_threading(self, work_items: usize) -> RenderThreadingOptions {
        let threads = RenderThreadingOptions::Auto
            .resolve_for_profile(
                RenderExecutionProfile::Interactive,
                work_items.max(1),
                Some(self.thread_count()),
                1,
            )
            .unwrap_or_else(|_| self.thread_count().min(work_items.max(1)).max(1));
        if threads <= 1 {
            RenderThreadingOptions::Single
        } else {
            RenderThreadingOptions::Fixed(threads)
        }
    }

    pub(super) fn render_cpu_pipeline(self, work_items: usize) -> RenderCpuPipelineOptions {
        let workers = self.thread_count().min(work_items.max(1)).max(1);
        RenderCpuPipelineOptions {
            queue_depth: workers
                .saturating_mul(2)
                .max(work_items.min(RENDER_PIPELINE_DEPTH).max(1)),
            chunk_batch_size: cpu_chunk_batch_size(workers).min(RENDER_STREAM_GROUP_TILES),
            encode_workers: RENDER_CPU_ENCODE_WORKERS,
            max_total_threads: workers,
            max_db_workers: workers,
            max_bake_workers: workers,
            max_compose_workers: workers,
            max_in_flight_regions: workers,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MapViewport {
    pub(super) offset_x: f32,
    pub(super) offset_y: f32,
    pub(super) scale: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) initialized: bool,
}

impl MapViewport {
    pub(super) fn new(window_size: Size<Pixels>) -> Self {
        let width = (window_size.width / px(1.0)).max(1.0);
        let height = (window_size.height / px(1.0)).max(1.0);
        Self {
            offset_x: width / 2.0,
            offset_y: height / 2.0,
            scale: 1.0,
            width,
            height,
            initialized: false,
        }
    }

    pub(super) fn set_size(&mut self, size: Size<Pixels>) -> bool {
        let width = (size.width / px(1.0)).max(1.0);
        let height = (size.height / px(1.0)).max(1.0);
        if (self.width - width).abs() < f32::EPSILON && (self.height - height).abs() < f32::EPSILON
        {
            return false;
        }
        let center_map_x = (self.width * 0.5 - self.offset_x) / self.scale;
        let center_map_z = (self.height * 0.5 - self.offset_y) / self.scale;
        self.width = width;
        self.height = height;
        self.offset_x = self.width * 0.5 - center_map_x * self.scale;
        self.offset_y = self.height * 0.5 - center_map_z * self.scale;
        true
    }

    pub(super) fn center_on_block(&mut self, block_x: i32, block_z: i32, layout: RenderLayout) {
        let map_x = block_to_map_pixel(block_x, layout);
        let map_z = block_to_map_pixel(block_z, layout);
        self.offset_x = self.width / 2.0 - map_x * self.scale;
        self.offset_y = self.height / 2.0 - map_z * self.scale;
        self.initialized = true;
    }

    pub(super) fn zoom_at(&mut self, position: Point<Pixels>, factor: f32) {
        let screen_x = position.x / px(1.0);
        let screen_y = position.y / px(1.0);
        let map_x = (screen_x - self.offset_x) / self.scale;
        let map_y = (screen_y - self.offset_y) / self.scale;
        self.scale = (self.scale * factor).clamp(MIN_VIEWPORT_SCALE, MAX_VIEWPORT_SCALE);
        self.offset_x = screen_x - map_x * self.scale;
        self.offset_y = screen_y - map_y * self.scale;
    }

    pub(super) fn screen_to_block(
        &self,
        position: Point<Pixels>,
        layout: RenderLayout,
    ) -> (i32, i32) {
        let map_x = ((position.x / px(1.0)) - self.offset_x) / self.scale;
        let map_z = ((position.y / px(1.0)) - self.offset_y) / self.scale;
        (
            map_pixel_to_block(map_x, layout),
            map_pixel_to_block(map_z, layout),
        )
    }

    pub(super) fn center_tile(&self, layout: RenderLayout) -> (i32, i32) {
        let tile_size = layout_tile_size(layout);
        let map_x = (self.width / 2.0 - self.offset_x) / self.scale;
        let map_z = (self.height / 2.0 - self.offset_y) / self.scale;
        (
            (map_x / tile_size).floor() as i32,
            (map_z / tile_size).floor() as i32,
        )
    }

    pub(super) fn screen_to_tile(
        &self,
        position: Point<Pixels>,
        layout: RenderLayout,
    ) -> (i32, i32) {
        let tile_size = layout_tile_size(layout);
        let map_x = ((position.x / px(1.0)) - self.offset_x) / self.scale;
        let map_z = ((position.y / px(1.0)) - self.offset_y) / self.scale;
        (
            (map_x / tile_size).floor() as i32,
            (map_z / tile_size).floor() as i32,
        )
    }

    pub(super) fn center_block(&self, layout: RenderLayout) -> (i32, i32) {
        let map_x = (self.width / 2.0 - self.offset_x) / self.scale;
        let map_z = (self.height / 2.0 - self.offset_y) / self.scale;
        (
            map_pixel_to_block(map_x, layout),
            map_pixel_to_block(map_z, layout),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DragState {
    pub(super) start: Point<Pixels>,
    pub(super) offset_x: f32,
    pub(super) offset_y: f32,
    pub(super) moved: bool,
}

impl DragState {
    /// A mouse-up may arrive without its last move on a busy renderer. Both
    /// events must resolve against the original anchor, not the last frame.
    pub(super) fn offset_at(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let dx = (position.x - self.start.x) / px(1.);
        let dy = (position.y - self.start.y) / px(1.);
        (self.moved || dx.hypot(dy) > MAP_CLICK_DRAG_THRESHOLD_PX)
            .then_some((self.offset_x + dx, self.offset_y + dy))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PastePreviewAutoPan {
    pub(super) velocity_x: f32,
    pub(super) velocity_y: f32,
    pub(super) local_position: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PointerCaptureRelease {
    pub(super) map_drag: bool,
    pub(super) right_selection: bool,
    pub(super) preview_3d_drag: bool,
    pub(super) dock_drag: bool,
}

impl PointerCaptureRelease {
    pub(super) const fn changed(self) -> bool {
        self.map_drag || self.right_selection || self.preview_3d_drag || self.dock_drag
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CanvasPointerMoveAction {
    UpdateMapPointer,
    UpdateRightSelection,
    Ignore,
    ReleaseStaleCaptures,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ContextMenuState {
    pub(super) position: Point<Pixels>,
    pub(super) block_x: i32,
    pub(super) block_z: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Marker {
    pub(super) x: i32,
    pub(super) z: i32,
    pub(super) label: SharedString,
    pub(super) player_id: Option<PlayerId>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OverlayOptions {
    pub(super) load_risk: bool,
    pub(super) axis: bool,
    pub(super) dense_grid: bool,
    pub(super) ruler: bool,
    pub(super) players: bool,
    pub(super) slime_chunks: bool,
    pub(super) entities: bool,
    pub(super) block_entities: bool,
    pub(super) pending_ticks: bool,
    pub(super) villages: bool,
    pub(super) hardcoded_spawn_areas: bool,
}

impl Default for OverlayOptions {
    fn default() -> Self {
        Self {
            load_risk: false,
            axis: true,
            dense_grid: true,
            ruler: true,
            players: false,
            slime_chunks: false,
            entities: false,
            block_entities: false,
            pending_ticks: false,
            villages: false,
            hardcoded_spawn_areas: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SlimeFarmSearchMode {
    Quad2x2,
    Rectangle2x3,
    Square3x3,
    LargestConnected,
}

impl Default for SlimeFarmSearchMode {
    fn default() -> Self {
        Self::Quad2x2
    }
}

impl SlimeFarmSearchMode {
    pub(super) const fn query_mode(self) -> SlimeFarmQueryMode {
        match self {
            Self::Quad2x2 => SlimeFarmQueryMode::Quad2x2,
            Self::Rectangle2x3 => SlimeFarmQueryMode::Rectangle2x3,
            Self::Square3x3 => SlimeFarmQueryMode::Square3x3,
            Self::LargestConnected => SlimeFarmQueryMode::LargestConnected,
        }
    }

    pub(super) const fn cache_tag(self) -> u64 {
        match self {
            Self::Quad2x2 => 11,
            Self::Rectangle2x3 => 12,
            Self::Square3x3 => 13,
            Self::LargestConnected => 14,
        }
    }

    pub(super) const fn is_exact_template(self) -> bool {
        !matches!(self, Self::LargestConnected)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SlimeFarmScopeMode {
    Auto,
    Viewport,
    Selection,
    SelectedPlayer,
}

impl Default for SlimeFarmScopeMode {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AdvancedSlimeScanPreset {
    Nearby,
    Regional,
    Comprehensive,
}

impl AdvancedSlimeScanPreset {
    pub(super) const fn radius_chunks(self) -> i32 {
        match self {
            Self::Nearby => 64,
            Self::Regional => 128,
            Self::Comprehensive => 256,
        }
    }

    pub(super) const fn radius_blocks(self) -> i32 {
        self.radius_chunks().saturating_mul(16)
    }

    pub(super) const fn max_results(self) -> usize {
        match self {
            Self::Nearby => 12,
            Self::Regional => 24,
            Self::Comprehensive => 48,
        }
    }

    pub(super) const fn query_chunk_count(self) -> usize {
        let edge = self.radius_chunks().saturating_mul(2).saturating_add(1) as usize;
        edge.saturating_mul(edge)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AdvancedSlimeScanAnchor {
    ViewportCenter,
    SelectionCenter,
    SelectedPlayer,
    WorldOrigin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AdvancedSlimeScanRequest {
    pub(super) bounds: SlimeChunkBounds,
    pub(super) preset: AdvancedSlimeScanPreset,
    pub(super) anchor: AdvancedSlimeScanAnchor,
    pub(super) max_results: usize,
}

#[derive(Clone)]
pub(super) struct AdvancedSlimeScanDialogState {
    pub(super) anchor: AdvancedSlimeScanAnchor,
    pub(super) preset: AdvancedSlimeScanPreset,
    pub(super) mode: SlimeFarmSearchMode,
    pub(super) dismiss: crate::ui::components::modal::DismissHandle,
}

#[derive(Clone, Debug)]
pub(super) enum ProfessionalDetail {
    BlockTip {
        title: SharedString,
        json: SharedString,
    },
    Chunk {
        title: SharedString,
        json: SharedString,
    },
    Selection {
        title: SharedString,
        json: SharedString,
    },
    Editor {
        target: EditTarget,
        title: SharedString,
        sections: Vec<EditSection>,
        json: SharedString,
    },
}

impl ProfessionalDetail {
    pub(super) fn title(&self) -> SharedString {
        match self {
            Self::BlockTip { title, .. }
            | Self::Chunk { title, .. }
            | Self::Selection { title, .. }
            | Self::Editor { title, .. } => title.clone(),
        }
    }

    pub(super) fn json(&self) -> SharedString {
        match self {
            Self::BlockTip { json, .. }
            | Self::Chunk { json, .. }
            | Self::Selection { json, .. }
            | Self::Editor { json, .. } => json.clone(),
        }
    }

    pub(super) fn editor_sections(&self) -> Option<&[EditSection]> {
        match self {
            Self::Editor { sections, .. } => Some(sections),
            Self::BlockTip { .. } | Self::Chunk { .. } | Self::Selection { .. } => None,
        }
    }

    pub(super) fn edit_target(&self) -> Option<EditTarget> {
        match self {
            Self::Editor { target, .. } => Some(target.clone()),
            Self::BlockTip { .. } | Self::Chunk { .. } | Self::Selection { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum EditTarget {
    SavedData(MapItemId),
    GlobalRecord {
        kind: GlobalRecordKind,
        source: Option<Bytes>,
    },
    TickQueues {
        chunk: ChunkPos,
        pending: Option<Bytes>,
        random: Option<Bytes>,
    },
    Player(PlayerId),
    HsaChunk {
        chunk: ChunkPos,
        source: Option<Bytes>,
    },
    BlockEntities {
        chunk: ChunkPos,
        source: Option<Bytes>,
    },
    BlockEntityAt {
        chunk: ChunkPos,
        block: BlockPos,
    },
    Actors(ChunkPos),
    Actor {
        chunk: ChunkPos,
        unique_id: i64,
    },
    HeightMap {
        chunk: ChunkPos,
        version: Option<ChunkVersion>,
    },
    BiomeStorage {
        chunk: ChunkPos,
        version: Option<ChunkVersion>,
    },
}

impl EditTarget {
    pub(super) fn operation_label(&self) -> String {
        match self {
            Self::SavedData(id) => format!("edit map item {}", id.as_str()),
            Self::GlobalRecord { kind, .. } => {
                format!("edit global record {}", global_kind_label(kind))
            }
            Self::TickQueues { chunk, .. } => t!(
                "MapViewer.core.model.edit_tick_queues",
                chunk_x = chunk.x,
                chunk_z = chunk.z
            )
            .to_string(),
            Self::Player(id) => format!("edit player {}", player_id_label(id)),
            Self::HsaChunk { chunk: pos, .. } => format!("edit HSA chunk {},{}", pos.x, pos.z),
            Self::BlockEntities { chunk: pos, .. } => {
                format!("edit block entities chunk {},{}", pos.x, pos.z)
            }
            Self::BlockEntityAt { block, .. } => {
                format!("edit block entity {},{},{}", block.x, block.y, block.z)
            }
            Self::Actors(pos) => format!("edit actors chunk {},{}", pos.x, pos.z),
            Self::Actor { chunk, unique_id } => {
                format!("edit actor {unique_id} in chunk {},{}", chunk.x, chunk.z)
            }
            Self::HeightMap { chunk: pos, .. } => {
                format!("edit heightmap chunk {},{}", pos.x, pos.z)
            }
            Self::BiomeStorage { chunk: pos, .. } => {
                format!("edit biome storage chunk {},{}", pos.x, pos.z)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct EditSection {
    pub(super) title: SharedString,
    pub(super) rows: Vec<EditRow>,
}

#[derive(Clone, Debug)]
pub(super) struct EditRow {
    pub(super) label: SharedString,
    pub(super) value: SharedString,
    pub(super) editable: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PendingEditConfirmation {
    pub(super) target: EditTarget,
    pub(super) action: EditAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EditAction {
    Save,
    Delete,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum PasteRotation {
    NoRotation,
    Clockwise90,
    Rotate180,
    CounterClockwise90,
}

impl PasteRotation {
    pub(super) const ALL: [Self; 4] = [
        Self::NoRotation,
        Self::Clockwise90,
        Self::Rotate180,
        Self::CounterClockwise90,
    ];

    pub(super) fn label(self) -> SharedString {
        match self {
            Self::NoRotation => t!("MapViewer.core.model.paste_rotation_none"),
            Self::Clockwise90 => t!("MapViewer.core.model.paste_rotation_clockwise_90"),
            Self::Rotate180 => t!("MapViewer.core.model.paste_rotation_180"),
            Self::CounterClockwise90 => {
                t!("MapViewer.core.model.paste_rotation_counter_clockwise_90")
            }
        }
    }

    pub(super) const fn rotate_delta(self, delta_x: i32, delta_z: i32) -> (i32, i32) {
        match self {
            Self::NoRotation => (delta_x, delta_z),
            Self::Clockwise90 => (delta_z.saturating_neg(), delta_x),
            Self::Rotate180 => (delta_x.saturating_neg(), delta_z.saturating_neg()),
            Self::CounterClockwise90 => (delta_z, delta_x.saturating_neg()),
        }
    }

    pub(super) const fn rotate_clockwise(self) -> Self {
        match self {
            Self::NoRotation => Self::Clockwise90,
            Self::Clockwise90 => Self::Rotate180,
            Self::Rotate180 => Self::CounterClockwise90,
            Self::CounterClockwise90 => Self::NoRotation,
        }
    }

    pub(super) const fn rotate_counter_clockwise(self) -> Self {
        match self {
            Self::NoRotation => Self::CounterClockwise90,
            Self::CounterClockwise90 => Self::Rotate180,
            Self::Rotate180 => Self::Clockwise90,
            Self::Clockwise90 => Self::NoRotation,
        }
    }

    pub(super) const fn is_default(self) -> bool {
        matches!(self, Self::NoRotation)
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub(super) struct PasteTransform {
    pub(super) rotation: PasteRotation,
    pub(super) mirror_x: bool,
    pub(super) mirror_z: bool,
}

impl PasteTransform {
    pub(super) const fn from_rotation(rotation: PasteRotation) -> Self {
        Self {
            rotation,
            mirror_x: false,
            mirror_z: false,
        }
    }

    pub(super) const fn is_default(self) -> bool {
        self.rotation.is_default() && !self.mirror_x && !self.mirror_z
    }

    pub(super) const fn transform_chunk_delta(self, delta_x: i32, delta_z: i32) -> (i32, i32) {
        let delta_x = if self.mirror_x {
            delta_x.saturating_neg()
        } else {
            delta_x
        };
        let delta_z = if self.mirror_z {
            delta_z.saturating_neg()
        } else {
            delta_z
        };
        self.rotation.rotate_delta(delta_x, delta_z)
    }

    pub(super) const fn rotate_clockwise(self) -> Self {
        Self {
            rotation: self.rotation.rotate_clockwise(),
            ..self
        }
    }

    pub(super) const fn rotate_counter_clockwise(self) -> Self {
        Self {
            rotation: self.rotation.rotate_counter_clockwise(),
            ..self
        }
    }

    pub(super) const fn toggle_mirror_x(self) -> Self {
        Self {
            mirror_x: !self.mirror_x,
            ..self
        }
    }

    pub(super) const fn toggle_mirror_z(self) -> Self {
        Self {
            mirror_z: !self.mirror_z,
            ..self
        }
    }

    pub(super) fn label(self) -> String {
        let mut parts = Vec::new();
        if !self.rotation.is_default() {
            parts.push(self.rotation.label().to_string());
        }
        if self.mirror_x {
            parts.push(t!("MapViewer.core.model.paste_mirror_x").to_string());
        }
        if self.mirror_z {
            parts.push(t!("MapViewer.core.model.paste_mirror_z").to_string());
        }
        if parts.is_empty() {
            t!("MapViewer.core.model.paste_transform_identity").to_string()
        } else {
            parts.join(" · ")
        }
    }
}

impl From<PasteRotation> for PasteTransform {
    fn from(rotation: PasteRotation) -> Self {
        Self::from_rotation(rotation)
    }
}

impl Default for PasteRotation {
    fn default() -> Self {
        Self::NoRotation
    }
}

pub(super) fn snapped_paste_rotation(display_degrees: f32) -> PasteRotation {
    let normalized = display_degrees.rem_euclid(360.0);
    if normalized < 45.0 || normalized > 315.0 {
        PasteRotation::NoRotation
    } else if normalized < 135.0 {
        PasteRotation::Clockwise90
    } else if normalized < 225.0 {
        PasteRotation::Rotate180
    } else {
        PasteRotation::CounterClockwise90
    }
}

pub(super) const fn paste_rotation_degrees(rotation: PasteRotation) -> f32 {
    match rotation {
        PasteRotation::NoRotation => 0.0,
        PasteRotation::Clockwise90 => 90.0,
        PasteRotation::Rotate180 => 180.0,
        PasteRotation::CounterClockwise90 => 270.0,
    }
}

pub(super) fn paste_rotation_radians(rotation: PasteRotation) -> f32 {
    paste_rotation_degrees(rotation).to_radians()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QuickWriteAction {
    DeleteCurrentChunk(ChunkPos),
    ResetCurrentChunk(ChunkPos),
    DeleteCurrentChunkBlockEntities(ChunkPos),
    DeleteCurrentChunkActors(ChunkPos),
    PasteCopiedChunk {
        source: ChunkPos,
        target: ChunkPos,
        transform: PasteTransform,
    },
    PasteCopiedChunks {
        source_anchor: ChunkPos,
        target_anchor: ChunkPos,
        chunk_count: usize,
        transform: PasteTransform,
    },
    PasteImportedStructure {
        source_anchor: ChunkPos,
        target_anchor: ChunkPos,
        chunk_count: usize,
        transform: PasteTransform,
    },
}

impl QuickWriteAction {
    pub(super) fn label(&self) -> String {
        match self {
            Self::DeleteCurrentChunk(chunk) => t!(
                "MapViewer.core.model.delete_current_chunk",
                chunk_x = chunk.x,
                chunk_z = chunk.z
            )
            .to_string(),
            Self::ResetCurrentChunk(chunk) => t!(
                "MapViewer.core.model.reset_current_chunk",
                chunk_x = chunk.x,
                chunk_z = chunk.z
            )
            .to_string(),
            Self::DeleteCurrentChunkBlockEntities(chunk) => t!(
                "MapViewer.core.model.delete_current_chunk_block_entities",
                chunk_x = chunk.x,
                chunk_z = chunk.z
            )
            .to_string(),
            Self::DeleteCurrentChunkActors(chunk) => t!(
                "MapViewer.core.model.delete_current_chunk_actors",
                chunk_x = chunk.x,
                chunk_z = chunk.z
            )
            .to_string(),
            Self::PasteCopiedChunk {
                source,
                target,
                transform,
            } => {
                if transform.is_default() {
                    t!(
                        "MapViewer.core.model.paste_copied_chunk",
                        source_x = source.x,
                        source_z = source.z,
                        target_x = target.x,
                        target_z = target.z
                    )
                    .to_string()
                } else {
                    t!(
                        "MapViewer.core.model.paste_copied_chunk_transformed",
                        source_x = source.x,
                        source_z = source.z,
                        target_x = target.x,
                        target_z = target.z,
                        transform = transform.label()
                    )
                    .to_string()
                }
            }
            Self::PasteCopiedChunks {
                source_anchor,
                target_anchor,
                chunk_count,
                transform,
            } => {
                if transform.is_default() {
                    t!(
                        "MapViewer.core.model.paste_copied_chunks",
                        chunk_count = chunk_count,
                        source_x = source_anchor.x,
                        source_z = source_anchor.z,
                        target_x = target_anchor.x,
                        target_z = target_anchor.z
                    )
                    .to_string()
                } else {
                    t!(
                        "MapViewer.core.model.paste_copied_chunks_transformed",
                        chunk_count = chunk_count,
                        source_x = source_anchor.x,
                        source_z = source_anchor.z,
                        target_x = target_anchor.x,
                        target_z = target_anchor.z,
                        transform = transform.label()
                    )
                    .to_string()
                }
            }
            Self::PasteImportedStructure {
                source_anchor,
                target_anchor,
                chunk_count,
                transform,
            } => {
                if transform.is_default() {
                    t!(
                        "MapViewer.core.model.paste_imported_structure",
                        chunk_count = chunk_count,
                        source_x = source_anchor.x,
                        source_z = source_anchor.z,
                        target_x = target_anchor.x,
                        target_z = target_anchor.z
                    )
                    .to_string()
                } else {
                    t!(
                        "MapViewer.core.model.paste_imported_structure_transformed",
                        chunk_count = chunk_count,
                        source_x = source_anchor.x,
                        source_z = source_anchor.z,
                        target_x = target_anchor.x,
                        target_z = target_anchor.z,
                        transform = transform.label()
                    )
                    .to_string()
                }
            }
        }
    }

    pub(super) const fn chunk(&self) -> ChunkPos {
        match self {
            Self::DeleteCurrentChunk(chunk)
            | Self::ResetCurrentChunk(chunk)
            | Self::DeleteCurrentChunkBlockEntities(chunk)
            | Self::DeleteCurrentChunkActors(chunk) => *chunk,
            Self::PasteCopiedChunk { target, .. }
            | Self::PasteCopiedChunks {
                target_anchor: target,
                ..
            }
            | Self::PasteImportedStructure {
                target_anchor: target,
                ..
            } => *target,
        }
    }

    pub(super) const fn progress_seed(&self) -> Option<(TransferPhase, usize)> {
        match self {
            Self::DeleteCurrentChunk(_) => Some((TransferPhase::DELETE_CHUNKS, 1)),
            Self::ResetCurrentChunk(_) => Some((TransferPhase::RESET_CHUNK, 1)),
            Self::DeleteCurrentChunkBlockEntities(_) => {
                Some((TransferPhase::DELETE_BLOCK_ENTITIES, 1))
            }
            Self::DeleteCurrentChunkActors(_) => Some((TransferPhase::DELETE_ACTORS, 1)),
            Self::PasteCopiedChunks { chunk_count, .. } => {
                Some((TransferPhase::PASTE_CHUNKS, *chunk_count))
            }
            Self::PasteImportedStructure { chunk_count, .. } => {
                Some((TransferPhase::PASTE_STRUCTURE, *chunk_count))
            }
            Self::PasteCopiedChunk { .. } => Some((TransferPhase::PASTE_CHUNKS, 1)),
        }
    }

    pub(super) const fn prioritizes_tile_refresh(&self) -> bool {
        matches!(
            self,
            Self::DeleteCurrentChunk(_)
                | Self::ResetCurrentChunk(_)
                | Self::PasteCopiedChunk { .. }
                | Self::PasteCopiedChunks { .. }
                | Self::PasteImportedStructure { .. }
        )
    }

    pub(super) const fn reuses_known_tile_index_after_write(&self) -> bool {
        matches!(
            self,
            Self::DeleteCurrentChunkBlockEntities(_) | Self::DeleteCurrentChunkActors(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChunkTransferProgress {
    pub(super) phase: TransferPhase,
    pub(super) completed: usize,
    pub(super) total: usize,
}

impl ChunkTransferProgress {
    pub(super) fn label(&self) -> SharedString {
        SharedString::from(format!(
            "{} {}/{}",
            self.phase.label(),
            self.completed,
            self.total
        ))
    }

    pub(super) fn ratio(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.completed as f32 / self.total as f32).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChunkTransferTaskProgressSync {
    phase: Option<TransferPhase>,
    completed: usize,
}

impl ChunkTransferTaskProgressSync {
    pub(super) fn next_delta(
        &mut self,
        progress: &ChunkTransferProgress,
    ) -> (bool, u64, Option<u64>) {
        let phase_changed = self.phase != Some(progress.phase);
        let total = progress.total.max(1);
        let completed = progress.completed.min(total);
        let delta = if phase_changed {
            completed
        } else {
            completed.saturating_sub(self.completed)
        };
        self.phase = Some(progress.phase);
        self.completed = completed;
        (
            phase_changed,
            task_progress_units(delta),
            Some(task_progress_units(total)),
        )
    }
}

pub(super) const MAP_OPERATION_CANCELLED_MESSAGE: &str = "地图操作已取消";

pub(super) fn sync_map_operation_task_progress(
    task_id: &str,
    progress_sync: &mut ChunkTransferTaskProgressSync,
    progress: &ChunkTransferProgress,
    stage: TaskStage,
) {
    let (reset, delta, total) = progress_sync.next_delta(progress);
    if reset {
        task_manager::reset_progress(task_id, total, Some(stage.clone()));
    }
    let mut update = ProgressUpdate::advance(delta).stage(stage);
    if let Some(total) = total {
        update = update.total(total);
    }
    task_manager::update_progress(task_id, update);
}

pub(super) fn map_operation_cancelled(cancel: &CancelFlag, task_id: &str) -> bool {
    cancel.is_cancelled() || task_manager::is_cancelled(task_id)
}

pub(super) fn check_map_operation_cancelled(
    cancel: &CancelFlag,
    task_id: &str,
) -> Result<(), String> {
    if map_operation_cancelled(cancel, task_id) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    Ok(())
}

/// Locale-independent cancellation check for messages that cross worker
/// boundaries. Cancellation wording of every shipped locale counts as cancel.
pub(super) fn is_cancelled_message(message: &str) -> bool {
    message.contains("取消")
        || message.contains("キャンセル")
        || message.contains("취소")
        || message.to_ascii_lowercase().contains("cancel")
}

/// Locale-independent detection of "tile has no renderable chunks" errors.
pub(super) fn is_no_renderable_chunks_message(message: &str) -> bool {
    message.contains("没有可渲染区块")
        || message.contains("沒有可渲染區塊")
        || message.contains("no renderable chunks")
        || message.contains("レンダリング可能なチャンクがありません")
        || message.contains("렌더링 가능한 청크가 없습니다")
}

pub(super) fn is_map_operation_cancelled_error(error: &str) -> bool {
    // Cancellation travels as an error string because map operations run on
    // blocking workers. Match the cancel wording of every shipped locale so a
    // localized cancel message still maps to the `cancelled` task status.
    let error_lower = error.to_ascii_lowercase();
    error.contains("已取消")
        || error.contains("取消")
        || error_lower.contains("cancel")
        || error.contains("キャンセル")
        || error.contains("취소")
}

pub(super) fn map_operation_status_for_result<T>(
    result: &Result<T, String>,
    cancel: &CancelFlag,
    task_id: &str,
) -> TaskFinishStatus {
    if result.is_ok() {
        TaskFinishStatus::Completed
    } else if map_operation_cancelled(cancel, task_id)
        || result
            .as_ref()
            .err()
            .is_some_and(|error| is_map_operation_cancelled_error(error))
    {
        TaskFinishStatus::Cancelled
    } else {
        TaskFinishStatus::Error
    }
}

pub(super) fn task_progress_units(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[derive(Clone, Debug)]
pub(super) struct CopiedChunk {
    pub(super) chunk: ChunkPos,
    pub(super) records: Vec<ChunkRecord>,
    pub(super) block_entities: Vec<BlockEntity>,
    pub(super) hardcoded_spawn_areas: Vec<HardcodedSpawnArea>,
}

#[derive(Clone, Debug)]
pub(super) struct CopiedChunkData {
    pub(super) source: ChunkPos,
    pub(super) chunks: Vec<CopiedChunk>,
}

impl CopiedChunkData {
    pub(super) fn from_single_chunk(
        source: ChunkPos,
        records: Vec<ChunkRecord>,
        block_entities: Vec<BlockEntity>,
        hardcoded_spawn_areas: Vec<HardcodedSpawnArea>,
    ) -> Self {
        Self {
            source,
            chunks: vec![CopiedChunk {
                chunk: source,
                records,
                block_entities,
                hardcoded_spawn_areas,
            }],
        }
    }

    pub(super) const fn anchor_chunk(&self) -> ChunkPos {
        self.source
    }

    pub(super) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }
}

#[derive(Clone, Debug)]
pub(super) struct ImportedStructureData {
    pub(super) structure: Arc<bedrock_world::structure::McStructureFile>,
    pub(super) source_anchor: ChunkPos,
    pub(super) origin_y: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PastePreview {
    pub(super) source_anchor: ChunkPos,
    pub(super) target_anchor: ChunkPos,
    pub(super) rotation: PasteRotation,
    pub(super) transform: PasteTransform,
    pub(super) display_degrees: f32,
    pub(super) drag: Option<PastePreviewDrag>,
    pub(super) targets: Vec<ChunkPos>,
    pub(super) tools_expanded: bool,
    pub(super) auto_pan: Option<PastePreviewAutoPan>,
    pub(super) write_progress: Option<PastePreviewWriteProgress>,
}

impl PastePreview {
    pub(super) const fn is_writing(&self) -> bool {
        self.write_progress.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PastePreviewWriteProgress {
    pub(super) completed: usize,
    pub(super) total: usize,
    pub(super) awaiting_tile_refresh: bool,
}

pub(super) struct PendingPasteTaskCompletion {
    pub(super) task_id: String,
    pub(super) message: String,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum PastePreviewDrag {
    Move,
}

#[derive(Clone)]
pub(super) struct PastePreviewImage {
    pub(super) target: ChunkPos,
    pub(super) image: Arc<RenderImage>,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone)]
pub(super) struct MapFrameGridPreview {
    pub(super) controls: Option<MapFrameControls>,
    pub(super) min_block_x: i32,
    pub(super) min_block_z: i32,
    pub(super) columns: u32,
    pub(super) rows: u32,
    /// Reuse an already-generated bitmap, rather than allocating for each canvas frame.
    pub(super) image: Option<Arc<RenderImage>>,
}

impl PartialEq for MapFrameGridPreview {
    fn eq(&self, other: &Self) -> bool {
        self.controls == other.controls
            && self.min_block_x == other.min_block_x
            && self.min_block_z == other.min_block_z
            && self.columns == other.columns
            && self.rows == other.rows
            && match (&self.image, &other.image) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            }
    }
}

impl Eq for MapFrameGridPreview {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct MapFrameControls {
    pub(super) transform: PasteTransform,
    pub(super) tools_expanded: bool,
}

#[derive(Clone)]
pub(super) struct CopiedChunkPreviewImage {
    pub(super) chunk: ChunkPos,
    pub(super) image: Arc<RenderImage>,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl std::fmt::Debug for CopiedChunkPreviewImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopiedChunkPreviewImage")
            .field("chunk", &self.chunk)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Debug, Default)]
pub(super) struct ProfessionalQueryState {
    pub(super) overlay_bounds: Option<SlimeChunkBounds>,
    pub(super) overlays: Option<RegionOverlayQuery>,
    pub(super) overlay_paint: Option<Arc<ProfessionalOverlayPaintCache>>,
    /// Entity currently hit by a right-click on the map overlay.
    pub(super) entity_context_target: Option<EntityContextTarget>,
    /// True only after the current overlay scope was validated against LevelDB.
    /// A fast disk-cache preview is intentionally provisional.
    pub(super) overlay_complete: bool,
    pub(super) entity_avatar_pool: Arc<BTreeMap<String, Arc<RenderImage>>>,
    pub(super) overlay_loading: bool,
    pub(super) overlay_generation: u64,
    pub(super) overlay_cancel: Option<CancelFlag>,
    pub(super) map_info_invalidation_generation: u64,
    pub(super) pending_overlay_refresh: bool,
    pub(super) last_overlay_request_bounds: Option<SlimeChunkBounds>,
    pub(super) last_overlay_request_options: Option<RegionOverlayQueryOptions>,
    pub(super) village_index: Option<Arc<VillageOverlayIndex>>,
    pub(super) village_index_loading: bool,
    pub(super) village_index_generation: u64,
    pub(super) village_index_cancel: Option<CancelFlag>,
    pub(super) slime_overlay_runs: Option<Arc<SlimeOverlayRunCache>>,
    pub(super) slime_overlay_runs_loading: bool,
    pub(super) slime_overlay_runs_generation: u64,
    pub(super) slime_overlay_runs_cancel: Option<CancelFlag>,
    pub(super) slime_overlay_runs_request_bounds: Option<SlimeChunkBounds>,
    pub(super) slime_farm_candidates: Option<SlimeFarmCandidateCache>,
    pub(super) slime_farm_candidates_loading: bool,
    pub(super) slime_farm_candidates_generation: u64,
    pub(super) slime_farm_candidates_cancel: Option<CancelFlag>,
    pub(super) slime_farm_candidates_request_bounds: Option<SlimeChunkBounds>,
    pub(super) slime_farm_candidates_request_mode: Option<SlimeFarmSearchMode>,
    pub(super) slime_farm_candidates_request_max_results: Option<usize>,
    pub(super) selection: Option<ChunkSelection>,
    pub(super) volume_selection: Option<super::world3d::World3dSelection>,
    pub(super) highlighted_slime_candidate: Option<SlimeFarmCandidate>,
    pub(super) selection_stats: Option<SelectionStats>,
    pub(super) detail: Option<ProfessionalDetail>,
    pub(super) detail_generation: u64,
    pub(super) pending_edit_confirmation: Option<PendingEditConfirmation>,
    pub(super) copied_chunk: Option<CopiedChunkData>,
    pub(super) imported_region_package: bool,
    pub(super) imported_structure: Option<ImportedStructureData>,
    pub(super) copied_chunk_preview_images: BTreeMap<ChunkPos, CopiedChunkPreviewImage>,
    pub(super) paste_preview: Option<PastePreview>,
    pub(super) chunk_transfer_progress: Option<ChunkTransferProgress>,
    pub(super) last_chunk_transfer_progress: Option<ChunkTransferProgress>,
    pub(super) last_chunk_transfer_finished_at: Option<Instant>,
    pub(super) edit_loading: bool,
    /// The current world mutation task; stays owned until its terminal snapshot arrives.
    pub(super) active_write_task_id: Option<String>,
    pub(super) edit_generation: u64,
}

impl ProfessionalQueryState {
    pub(super) fn reset_for_dimension_change(&mut self) {
        let entity_avatar_pool = self.entity_avatar_pool.clone();
        // Clipboard content belongs to the document; only its placement is local
        // to the currently displayed dimension.
        let copied_chunk = self.copied_chunk.take();
        let imported_structure = self.imported_structure.take();
        let imported_region_package = self.imported_region_package;
        let copied_chunk_preview_images = std::mem::take(&mut self.copied_chunk_preview_images);
        *self = Self {
            entity_avatar_pool,
            copied_chunk,
            imported_structure,
            imported_region_package,
            copied_chunk_preview_images,
            ..Self::default()
        };
    }
}

#[derive(Clone, Debug)]
pub(super) struct PlayerSummary {
    pub(super) id: PlayerId,
    pub(super) label: SharedString,
    pub(super) quality: PlayerRecordQuality,
}

#[derive(Clone, Debug)]
pub(super) struct PlayerDetail {
    pub(super) id: PlayerId,
    pub(super) unique_id: Option<i64>,
    pub(super) position: Option<[f64; 3]>,
    pub(super) dimension_id: Option<i32>,
    pub(super) item_count: usize,
    pub(super) items: Arc<[PlayerInventoryEntry]>,
    pub(super) nbt: NbtTag,
    pub(super) json: SharedString,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PlayerPanelState {
    pub(super) players: Vec<PlayerSummary>,
    pub(super) selected: Option<PlayerId>,
    pub(super) detail: Option<PlayerDetail>,
    pub(super) loading: bool,
    pub(super) saving: bool,
    pub(super) generation: u64,
    pub(super) error: Option<SharedString>,
    pub(super) pending_save_confirmation: Option<PlayerQuickEdit>,
    pub(super) context_target: Option<PlayerId>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PlayerQuickEdit {
    MoveToMapCenter,
    SetDimension(Dimension),
    ClearInventory,
}

impl PlayerQuickEdit {
    pub(super) fn label(&self) -> String {
        match self {
            Self::MoveToMapCenter => {
                t!("MapViewer.core.model.move_player_to_map_center").to_string()
            }
            Self::SetDimension(dimension) => t!(
                "MapViewer.core.model.set_player_dimension",
                dimension = dimension_label(*dimension)
            )
            .to_string(),
            Self::ClearInventory => t!("MapViewer.core.model.clear_player_inventory").to_string(),
        }
    }

    pub(super) fn localized_label(&self, _i18n: &I18n) -> SharedString {
        match self {
            Self::MoveToMapCenter => t!("MapViewer.move_player_to_center"),
            Self::SetDimension(dimension) => t!(
                "MapViewer.set_dimension",
                dimension = dimension_label(*dimension)
            ),
            Self::ClearInventory => t!("MapViewer.clear_player_inventory"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ProfessionalOverlayPaintCache {
    pub(super) chunk_loads: Vec<crate::core::minecraft::map::load_risk::ChunkLoad>,
    pub(super) entity_cache_summary: EntityCacheSummary,
    pub(super) hardcoded_spawn_rects: Vec<BlockOverlayRect>,
    pub(super) village_rects: Vec<ChunkOverlayRect>,
    pub(super) entity_points: Vec<EntityOverlayPoint>,
    pub(super) block_entity_points: Vec<BlockOverlayPoint>,
    pub(super) pending_tick_chunk_markers: Vec<ChunkOverlayMarker>,
}

impl ProfessionalOverlayPaintCache {
    pub(super) fn from_map_info_snapshot(
        snapshot: &OverlaySnapshot,
        villages: &[VillageOverlay],
    ) -> Self {
        let mut cache = Self {
            chunk_loads: crate::core::minecraft::map::load_risk::from_snapshot(snapshot),
            entity_cache_summary: EntityCacheSummary {
                cached_tile_count: snapshot.cached_tile_count,
                rebuilt_tile_count: snapshot.rebuilt_tile_count,
                requested_tile_count: snapshot.requested_tile_count,
                source_fingerprints_validated: snapshot.source_fingerprints_validated,
            },
            hardcoded_spawn_rects: snapshot
                .hardcoded_spawn_areas
                .iter()
                .map(|area| BlockOverlayRect {
                    min_block_x: area.min_block_x,
                    min_block_z: area.min_block_z,
                    max_block_x: area.max_block_x,
                    max_block_z: area.max_block_z,
                })
                .collect(),
            village_rects: villages
                .iter()
                .filter_map(|village| village.bounds)
                .map(|bounds| ChunkOverlayRect {
                    min_chunk_x: bounds.min_chunk_x,
                    min_chunk_z: bounds.min_chunk_z,
                    max_chunk_x: bounds.max_chunk_x,
                    max_chunk_z: bounds.max_chunk_z,
                })
                .collect(),
            entity_points: Vec::with_capacity(snapshot.entities.len()),
            block_entity_points: Vec::with_capacity(snapshot.block_entities.len()),
            pending_tick_chunk_markers: snapshot
                .pending_tick_counts
                .iter()
                .map(|marker| ChunkOverlayMarker {
                    chunk_x: marker.chunk_x,
                    chunk_z: marker.chunk_z,
                    count: marker.count as usize,
                })
                .collect(),
        };
        for (entity_index, entity) in snapshot.entities.iter().enumerate() {
            cache.entity_points.push(EntityOverlayPoint {
                block_x: entity.block_x,
                block_y: entity.block_y,
                block_z: entity.block_z,
                source_chunk: ChunkPos {
                    x: entity.source_chunk_x,
                    z: entity.source_chunk_z,
                    dimension: Dimension::from_id(entity.dimension_id),
                },
                unique_id: entity.unique_id,
                identifier: entity.identifier.clone(),
                avatar_key: entity
                    .identifier
                    .as_deref()
                    .and_then(normalize_entity_avatar_key),
                cache_status: snapshot
                    .entity_cache_statuses
                    .get(entity_index)
                    .copied()
                    .unwrap_or_default(),
            });
        }
        for entity in &snapshot.block_entities {
            cache.block_entity_points.push(BlockOverlayPoint {
                block_x: entity.block_x as f32,
                block_z: entity.block_z as f32,
            });
        }
        cache
    }

    pub(super) fn from_query(query: &RegionOverlayQuery) -> Self {
        let mut pending_tick_chunks = BTreeMap::<(i32, i32), usize>::new();
        let mut cache = Self {
            chunk_loads: crate::core::minecraft::map::load_risk::from_query(query),
            entity_cache_summary: EntityCacheSummary::default(),
            hardcoded_spawn_rects: query
                .hardcoded_spawn_areas
                .iter()
                .map(|area| BlockOverlayRect {
                    min_block_x: area.area.min[0],
                    min_block_z: area.area.min[2],
                    max_block_x: area.area.max[0].saturating_add(1),
                    max_block_z: area.area.max[2].saturating_add(1),
                })
                .collect(),
            village_rects: query
                .villages
                .iter()
                .filter_map(|village| village.bounds)
                .map(|bounds| ChunkOverlayRect {
                    min_chunk_x: bounds.min_chunk_x,
                    min_chunk_z: bounds.min_chunk_z,
                    max_chunk_x: bounds.max_chunk_x,
                    max_chunk_z: bounds.max_chunk_z,
                })
                .collect(),
            entity_points: Vec::with_capacity(query.entities.len()),
            block_entity_points: Vec::with_capacity(query.block_entities.len()),
            pending_tick_chunk_markers: Vec::new(),
        };
        for entity in &query.entities {
            cache.entity_points.push(EntityOverlayPoint {
                block_x: entity.position[0] as f32,
                block_y: entity.position[1] as f32,
                block_z: entity.position[2] as f32,
                source_chunk: entity.chunk,
                unique_id: entity.unique_id,
                identifier: entity.identifier.clone(),
                avatar_key: entity
                    .identifier
                    .as_deref()
                    .and_then(normalize_entity_avatar_key),
                cache_status: EntityCacheStatus::DirectQuery,
            });
        }
        for block_entity in &query.block_entities {
            cache.block_entity_points.push(BlockOverlayPoint {
                block_x: block_entity.position[0] as f32,
                block_z: block_entity.position[2] as f32,
            });
        }
        for pending_tick in &query.pending_ticks {
            let count =
                crate::core::minecraft::map::load_risk::pending_tick_count(&pending_tick.tick);
            if count == 0 {
                continue;
            }
            *pending_tick_chunks
                .entry((pending_tick.chunk.x, pending_tick.chunk.z))
                .or_default() += count as usize;
        }
        cache.pending_tick_chunk_markers = pending_tick_chunks
            .into_iter()
            .map(|((chunk_x, chunk_z), count)| ChunkOverlayMarker {
                chunk_x,
                chunk_z,
                count,
            })
            .collect();
        cache
    }
}

pub(super) fn normalize_entity_avatar_key(identifier: &str) -> Option<String> {
    let identifier = identifier.trim().trim_start_matches('+');
    if identifier.is_empty() {
        return None;
    }
    let identifier = identifier.split(['<', '[']).next().unwrap_or(identifier);
    let identifier = identifier.strip_suffix(".name").unwrap_or(identifier);
    let identifier = identifier.rsplit(':').next().unwrap_or(identifier);
    let identifier = identifier.strip_prefix("entity.").unwrap_or(identifier);
    let identifier = identifier.strip_prefix("minecraft.").unwrap_or(identifier);
    let identifier = identifier.strip_prefix("minecraft_").unwrap_or(identifier);
    Some(identifier.to_ascii_lowercase().replace('-', "_"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EntityCacheSummary {
    pub(super) cached_tile_count: usize,
    pub(super) rebuilt_tile_count: usize,
    pub(super) requested_tile_count: usize,
    pub(super) source_fingerprints_validated: bool,
}

pub(super) const fn entity_cache_status_label(status: EntityCacheStatus) -> &'static str {
    match status {
        EntityCacheStatus::UnvalidatedCacheHit => "缓存预览（未校验）",
        EntityCacheStatus::ValidatedCacheHit => "缓存命中（源指纹有效）",
        EntityCacheStatus::Rebuilt => "缓存失效后实时重建",
        EntityCacheStatus::DirectQuery => "直接读取 LevelDB",
        EntityCacheStatus::Unknown => "来源未知",
    }
}

pub(super) const fn entity_cache_short_label(status: EntityCacheStatus) -> &'static str {
    match status {
        EntityCacheStatus::UnvalidatedCacheHit => "cache:preview",
        EntityCacheStatus::ValidatedCacheHit => "cache:hit",
        EntityCacheStatus::Rebuilt => "cache:rebuilt",
        EntityCacheStatus::DirectQuery => "db:direct",
        EntityCacheStatus::Unknown => "cache:unknown",
    }
}

pub(super) const fn entity_cache_freshness_label(status: EntityCacheStatus) -> &'static str {
    match status {
        EntityCacheStatus::UnvalidatedCacheHit => "快速缓存预览，后台待校验源指纹",
        EntityCacheStatus::ValidatedCacheHit | EntityCacheStatus::Rebuilt => {
            "无固定 TTL，每次按 LevelDB 源指纹判定时效"
        }
        EntityCacheStatus::DirectQuery => "实时读取，不经过持久实体缓存",
        EntityCacheStatus::Unknown => "缓存时效未知",
    }
}

pub(super) fn entity_avatar_key_in_pool<T>(
    identifier: &str,
    avatar_pool: &BTreeMap<String, T>,
) -> Option<String> {
    let avatar_key = normalize_entity_avatar_key(identifier)?;
    if avatar_pool.contains_key(&avatar_key) {
        return Some(avatar_key);
    }
    entity_avatar_alias(&avatar_key)
        .filter(|alias| avatar_pool.contains_key(*alias))
        .map(ToString::to_string)
}

fn entity_avatar_alias(identifier: &str) -> Option<&'static str> {
    match identifier {
        "experience_orb" => Some("xp_orb"),
        "experience_bottle" => Some("xp_bottle"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BlockOverlayRect {
    pub(super) min_block_x: i32,
    pub(super) min_block_z: i32,
    pub(super) max_block_x: i32,
    pub(super) max_block_z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChunkOverlayRect {
    pub(super) min_chunk_x: i32,
    pub(super) min_chunk_z: i32,
    pub(super) max_chunk_x: i32,
    pub(super) max_chunk_z: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BlockOverlayPoint {
    pub(super) block_x: f32,
    pub(super) block_z: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EntityContextTarget {
    pub(super) source_chunk: ChunkPos,
    pub(super) unique_id: Option<i64>,
    pub(super) identifier: Option<String>,
    pub(super) position: [f32; 3],
    pub(super) cache_status: EntityCacheStatus,
    pub(super) cache_summary: EntityCacheSummary,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct EntityOverlayPoint {
    pub(super) block_x: f32,
    pub(super) block_y: f32,
    pub(super) block_z: f32,
    pub(super) source_chunk: ChunkPos,
    pub(super) unique_id: Option<i64>,
    pub(super) identifier: Option<String>,
    pub(super) avatar_key: Option<String>,
    pub(super) cache_status: EntityCacheStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChunkOverlayMarker {
    pub(super) chunk_x: i32,
    pub(super) chunk_z: i32,
    pub(super) count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SlimeOverlayRunCache {
    pub(super) bounds: SlimeChunkBounds,
    pub(super) runs: Vec<ChunkOverlayRect>,
}

impl SlimeOverlayRunCache {
    pub(super) fn build(bounds: SlimeChunkBounds) -> Option<Self> {
        const MAX_EXACT_SLIME_CHUNKS: usize = 1_000_000;
        if bounds.dimension != Dimension::Overworld || bounds.chunk_count() > MAX_EXACT_SLIME_CHUNKS
        {
            return Some(Self {
                bounds,
                runs: Vec::new(),
            });
        }
        let mut runs = Vec::new();
        for chunk_z in bounds.min_chunk_z..=bounds.max_chunk_z {
            let mut run_start = None;
            for chunk_x in bounds.min_chunk_x..=bounds.max_chunk_x {
                let is_slime = is_slime_chunk(ChunkPos {
                    x: chunk_x,
                    z: chunk_z,
                    dimension: bounds.dimension,
                });
                match (run_start, is_slime) {
                    (None, true) => run_start = Some(chunk_x),
                    (Some(start), false) => {
                        runs.push(ChunkOverlayRect {
                            min_chunk_x: start,
                            min_chunk_z: chunk_z,
                            max_chunk_x: chunk_x.saturating_sub(1),
                            max_chunk_z: chunk_z,
                        });
                        run_start = None;
                    }
                    _ => {}
                }
            }
            if let Some(start) = run_start {
                runs.push(ChunkOverlayRect {
                    min_chunk_x: start,
                    min_chunk_z: chunk_z,
                    max_chunk_x: bounds.max_chunk_x,
                    max_chunk_z: chunk_z,
                });
            }
        }
        Some(Self { bounds, runs })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SlimeFarmCandidateCache {
    pub(super) bounds: SlimeChunkBounds,
    pub(super) mode: SlimeFarmSearchMode,
    pub(super) max_results: usize,
    pub(super) candidates: Vec<SlimeFarmCandidate>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ToolbarState {
    pub(super) expanded: bool,
    pub(super) diagnostics_open: bool,
}

impl Default for ToolbarState {
    fn default() -> Self {
        Self {
            expanded: false,
            diagnostics_open: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum InputField {
    CenterX,
    CenterZ,
    ZoomPercent,
    DimensionId,
    SelectionMinY,
    SelectionMaxY,
    PasteOriginY,
}

#[derive(Clone, Debug, Default)]
pub(super) struct InputValidationState {
    pub(super) invalid_field: Option<InputField>,
    pub(super) message: Option<SharedString>,
}

pub(super) struct InputFields {
    pub(super) center_x: Entity<InputState>,
    pub(super) center_z: Entity<InputState>,
    pub(super) zoom_percent: Entity<InputState>,
    pub(super) dimension_id: Entity<InputState>,
    pub(super) selection_min_y: Entity<InputState>,
    pub(super) selection_max_y: Entity<InputState>,
    pub(super) paste_origin_y: Entity<InputState>,
    pub(super) height_fill_block: Entity<super::block_picker::MaterialPicker>,
    pub(super) focused_field: Option<InputField>,
    pub(super) dirty_fields: BTreeSet<InputField>,
    pub(super) validation: InputValidationState,
}

impl InputFields {
    pub(super) fn new(window: &mut Window, focus:FocusHandle, cx: &mut Context<View>) -> Self {
        Self {
            center_x: new_field(window, cx, "X"),
            center_z: new_field(window, cx, "Z"),
            zoom_percent: new_field(window, cx, "Zoom %"),
            dimension_id: new_field(window, cx, "Dim ID"),
            selection_min_y: new_field(window, cx, "Y min"),
            selection_max_y: new_field(window, cx, "Y max"),
            paste_origin_y: new_field(window, cx, "Paste Y"),
            height_fill_block: cx.new(|cx| super::block_picker::MaterialPicker::new(focus,false,window,cx)),
            focused_field: None,
            dirty_fields: BTreeSet::new(),
            validation: InputValidationState::default(),
        }
    }

    pub(super) fn entity(&self, field: InputField) -> &Entity<InputState> {
        match field {
            InputField::CenterX => &self.center_x,
            InputField::CenterZ => &self.center_z,
            InputField::ZoomPercent => &self.zoom_percent,
            InputField::DimensionId => &self.dimension_id,
            InputField::SelectionMinY => &self.selection_min_y,
            InputField::SelectionMaxY => &self.selection_max_y,
            InputField::PasteOriginY => &self.paste_origin_y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameStats {
    pub(super) window_started_at: Instant,
    pub(super) frames_in_window: u32,
    pub(super) fps: f32,
}

impl Default for FrameStats {
    fn default() -> Self {
        Self {
            window_started_at: Instant::now(),
            frames_in_window: 0,
            fps: 0.0,
        }
    }
}

impl FrameStats {
    pub(super) fn record_frame(&mut self) {
        self.frames_in_window = self.frames_in_window.saturating_add(1);
        let elapsed = self.window_started_at.elapsed();
        if elapsed >= Duration::from_millis(500) {
            self.fps = self.frames_in_window as f32 / elapsed.as_secs_f32().max(0.001);
            self.frames_in_window = 0;
            self.window_started_at = Instant::now();
        }
    }
}
pub(super) enum TileRenderEvent {
    ReadyBatch {
        tiles: Vec<ReadyTile>,
    },
    Empty {
        coord: (i32, i32),
        message: String,
    },
    Failed {
        coord: (i32, i32),
        message: String,
    },
    Complete {
        requested_tiles: Vec<(i32, i32)>,
        diagnostics: RenderDiagnostics,
        stats: RenderPipelineStats,
    },
}

pub(super) enum Preview3dLoadEvent {
    Chunk {
        mesh: Arc<Preview3dMesh>,
        status: Preview3dBuildStatus,
    },
    Complete(Result<Arc<Preview3dMesh>, String>),
}

#[derive(Clone, PartialEq)]
pub(super) struct MapCanvasSnapshotKey {
    pub(super) selecting: bool,
    pub(super) viewport: MapViewport,
    pub(super) layout: RenderLayout,
    pub(super) colors: ThemeColors,
    pub(super) dragging: bool,
    pub(super) overlays: OverlayOptions,
    pub(super) tile_generation: u64,
    pub(super) overlay_generation: u64,
    pub(super) overlay_paint_ptr: Option<usize>,
    pub(super) entity_avatar_pool_ptr: usize,
    pub(super) slime_runs_ptr: Option<usize>,
    pub(super) selection: Option<ChunkSelection>,
    pub(super) paste_preview: Option<PastePreview>,
    pub(super) paste_controls_inset_top: f32,
    pub(super) map_frame_preview: Option<MapFrameGridPreview>,
    pub(super) paste_preview_images_generation: u64,
    pub(super) highlighted_slime_candidate: Option<SlimeFarmCandidate>,
    pub(super) markers_generation: u64,
}

#[derive(Clone, PartialEq)]
pub(super) struct TileLayerSnapshotKey {
    pub(super) viewport: MapViewport,
    pub(super) layout: RenderLayout,
    pub(super) colors: ThemeColors,
    pub(super) dragging: bool,
    pub(super) overlays: OverlayOptions,
    pub(super) tile_generation: u64,
}

/// Numeric parameter editable by keyboard, bounded on explicit commit.
#[derive(Clone, Copy)]
pub(super) enum ImportNumericAxis {
    MapColumns,
    MapRows,
    ImageWidth,
    ImageHeight,
    ObjSize,
}

pub struct View {
    pub(super) owner_window: AnyWindowHandle,
    pub(super) version: Option<ManagedVersionEntry>,
    pub(super) world_name: SharedString,
    pub(super) studio: WeakEntity<super::studio::Studio>,
    pub(super) document_active: bool,
    pub(super) world_path: PathBuf,
    pub(super) mode: ViewerMode,
    pub(super) dimension: Dimension,
    pub(super) custom_dimension_id: i32,
    pub(super) y_layer: i32,
    pub(super) active_layout: RenderLayout,
    pub(super) render_texture_layout: RenderLayout,
    pub(super) viewport: MapViewport,
    /// Post-layout world canvas bounds inside import-placement workspaces.
    /// Never infer this rectangle from the whole window or the toolbars' heights.
    pub(super) import_canvas_bounds: Option<Bounds<Pixels>>,
    pub(super) window_width: f32,
    pub(super) window_height: f32,
    pub(super) cpu_budget: RenderCpuBudget,
    pub(super) render_backend: RenderBackend,
    pub(super) render_gpu_backend: RenderGpuBackend,
    pub(super) overlay_options: OverlayOptions,
    pub(super) slime_farm_search_mode: SlimeFarmSearchMode,
    pub(super) slime_farm_scope_mode: SlimeFarmScopeMode,
    pub(super) advanced_slime_scan: Option<AdvancedSlimeScanRequest>,
    pub(super) advanced_slime_scan_dialog: Option<AdvancedSlimeScanDialogState>,
    pub(super) professional: ProfessionalQueryState,
    pub(super) history: MapHistoryState,
    pub(super) players: PlayerPanelState,
    pub(super) player_workspace: PlayerWorkspaceState,
    pub(super) player_item_catalog: Arc<PlayerCatalog>,
    pub(super) player_item_catalog_loading: bool,
    pub(super) player_item_catalog_loaded: bool,
    pub(super) preview_3d: Preview3dState,
    pub(super) world3d: super::world3d::World3dMapLink,
    pub(super) generator: GeneratorPanelState,
    pub(super) image_generator: ImageGeneratorPanelState,
    pub(super) map_image: MapImagePanelState,
    /// Persistent edit buffers for numeric import parameters.
    pub(super) num_map_columns: NumericField,
    pub(super) num_map_rows: NumericField,
    pub(super) num_image_width: NumericField,
    pub(super) num_image_height: NumericField,
    pub(super) num_obj_size: NumericField,
    pub(super) map_focus_handle: FocusHandle,
    pub(super) preview_3d_focus_handle: FocusHandle,
    pub(super) toolbar_state: ToolbarState,
    pub(super) input_fields: InputFields,
    pub(super) ui_state: MapViewerUiState,
    pub(super) top_bar_view: Entity<MapTopBarView>,
    pub(super) tool_stripe_view: Entity<MapToolStripeView>,
    pub(super) menu_overlay_view: Entity<MapMenuOverlayView>,
    pub(super) canvas_view: Entity<MapCanvasView>,
    pub(super) editor_document: EditorDocument<EditTarget>,
    pub(super) editor_state: Entity<CodeEditorState>,
    pub(super) db_tree: DbTreeState,
    pub(super) task_snapshots: FxHashMap<Arc<str>, Arc<TaskSnapshot>>,
    pub(super) pending_paste_task_completion: Option<PendingPasteTaskCompletion>,
    pub(super) task_updates_task: Option<Task<anyhow::Result<()>>>,
    pub(super) frame_stats: FrameStats,
    pub(super) tile_reveal_state: TileRevealState,
    pub(super) available_tiles: BTreeSet<(i32, i32)>,
    pub(super) tile_chunk_index: TileChunkIndex,
    pub(super) tile_occupancy_index: Option<Arc<bedrock_map_render::cache::occupancy::Index>>,
    pub(super) chunk_bounds: Option<ChunkBounds>,
    pub(super) tile_manager: RegionManager,
    pub(super) canvas_tile_snapshot: Arc<TilePaintSnapshot>,
    pub(super) canvas_tile_generation: u64,
    pub(super) paste_preview_images: Arc<Vec<PastePreviewImage>>,
    pub(super) paste_preview_images_generation: u64,
    pub(super) last_synced_canvas_snapshot_key: Option<MapCanvasSnapshotKey>,
    pub(super) last_synced_tile_layer_snapshot_key: Option<TileLayerSnapshotKey>,
    pub(super) render_session: Option<Arc<MapRenderSession>>,
    pub(super) markers: BTreeMap<Dimension, Arc<Vec<Marker>>>,
    pub(super) markers_generation: u64,
    pub(super) context_menu: Option<ContextMenuState>,
    pub(super) drag: Option<DragState>,
    pub(super) map_tool: super::selection::MapTool,
    pub(super) right_selection_drag: Option<RightSelectionDrag>,
    pub(super) hover_block_x: i32,
    pub(super) hover_block_z: i32,
    pub(super) hover_label: SharedString,
    pub(super) recenter_on_next_metadata: bool,
    pub(super) pending_center_block: Option<(i32, i32)>,
    pub(super) bypass_cache_active: bool,
    pub(super) metadata_loading: bool,
    pub(super) metadata_index_ready: bool,
    pub(super) session_loading: bool,
    pub(super) render_batch_active: bool,
    pub(super) request_id: u64,
    pub(super) metadata_generation: u64,
    pub(super) session_generation: u64,
    pub(super) render_generation: u64,
    pub(super) metadata_cancel: Option<RenderTaskControl>,
    pub(super) render_cancels: BTreeMap<u64, RenderCancelFlag>,
    pub(super) active_render_tiles: ActiveRenderTiles,
    pub(super) active_render_center_tiles: BTreeMap<u64, (i32, i32)>,
    pub(super) active_render_request_tiles: BTreeMap<u64, Vec<(i32, i32)>>,
    pub(super) pending_viewport_refresh: bool,
    pub(super) viewport_work_refresh_scheduled: bool,
    pub(super) viewport_idle_generation: u64,
    pub(super) viewport_idle_task: Option<Task<anyhow::Result<()>>>,
    pub(super) physical_render_batches: PhysicalRenderBatchBudget,
    pub(super) map_query_budget: MapQueryBudget,
    pub(super) last_viewport_interaction: Option<Instant>,
    pub(super) last_viewport_tile_sync: Option<Instant>,
    pub(super) last_drag_canvas_snapshot_sync: Option<Instant>,
    pub(super) pending_interaction_ready_tiles: Vec<(i32, i32)>,
    pub(super) last_interaction_ready_flush: Option<Instant>,
    pub(super) last_visible_tile_log: Option<Instant>,
    pub(super) last_tile_memory_trim: Option<Instant>,
    pub(super) last_memory_snapshot_record: Option<Instant>,
    pub(super) pending_image_evictions: Vec<(Instant, Arc<RenderImage>)>,
    pub(super) image_eviction_generation: u64,
    pub(super) visible_tile_order: super::viewport_tiles::VisibleTileOrder,
    pub(super) last_visible_tile_signature: Option<ViewportTileSignature>,
    pub(super) tile_work_generation: u64,
    pub(super) viewport_composite_signature: Option<ViewportCompositeSignature>,
    pub(super) viewport_composite_request_id: Option<u64>,
    pub(super) viewport_zoom_transition: bool,
    pub(super) last_ready_status_update: Option<Instant>,
    pub(super) status: SharedString,
    pub(super) diagnostics: RenderDiagnostics,
    pub(super) render_stats: RenderPipelineStats,
    pub(super) refresh_rendered_tiles: usize,
    pub(super) partial_refreshed_chunks: usize,
    pub(super) cold_rendered_tiles: usize,
    pub(super) last_queue_distance_squared: i64,
    pub(super) last_visible_error: Option<SharedString>,
    pub(super) _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ViewportTileSignature {
    pub(super) visible_bounds: TileBounds,
    pub(super) prefetch_radius: i32,
    pub(super) retain_filter: Option<RetainedTileFilter>,
    pub(super) center: (i32, i32),
    pub(super) metadata_loading: bool,
    pub(super) metadata_index_ready: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ViewportCompositeSignature {
    pub(super) viewport: MapViewport,
    pub(super) layout: RenderLayout,
    pub(super) render_generation: u64,
    pub(super) visible: Vec<(i32, i32)>,
    pub(super) center: (i32, i32),
    pub(super) chunk_bounds_key: Option<(i32, i32, i32, i32)>,
}

pub(super) fn viewer_mode(mode: RenderMode) -> ViewerMode {
    match mode {
        RenderMode::SurfaceBlocks => ViewerMode::Surface,
        RenderMode::Biome { .. } | RenderMode::RawBiomeLayer { .. } => ViewerMode::Biome,
        RenderMode::HeightMap | RenderMode::RawHeightMap => ViewerMode::Height,
        RenderMode::LayerBlocks { .. } => ViewerMode::Layer,
        RenderMode::CaveSlice { .. } => ViewerMode::Cave,
    }
}
