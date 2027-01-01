//! Background chunk streaming, textured meshing and probe construction for the 3D editor.
//!
//! LevelDB reads, block-state decoding and material resolution happen on this worker.
//! GPU-capable sections publish compact voxel cells and face templates directly,
//! without first constructing and encoding a full CPU triangle mesh. The UI receives
//! immutable section deltas and never blocks on world I/O.

use super::frame_display::{FrameDisplay, ITEM_MATERIAL_PREFIX, MAP_MATERIAL_PREFIX};
use super::types::{
    ChunkServiceCommand, ChunkServiceEvent, ChunkServiceInfo, ChunkServiceStatus, PROBE_FLAG_FLUID,
    PROBE_FLAG_SOLID, ProbingSubChunk, WORLD3D_MAX_VIEW_RADIUS, World3dChunkCompletion,
    World3dChunkMesh, World3dChunkPayload, World3dChunkProbe,
};
use bedrock_block_model::banner_art::BannerArt;
use bedrock_block_model::obj::material_texture_name;
use bedrock_block_model::resource_pack::vanilla_roots_for_packages;
use bedrock_block_model::{
    MATERIAL_SLOT_SEPARATOR, ObjResolvedTexture, ObjTextureResolver,
};
use bedrock_world::{ChunkPos, Dimension};
use bedrock_world::block::BlockState;
use bedrock_world::chunk::{ChunkVersion, SubChunkFormat};
use bedrock_world::map_item::MapItemId;
use bedrock_world::surface::ChunkData;
use bedrock_world::surface::{
    BiomeDataRequirement, CancelFlag, ChunkDataRequest, ChunkLoadOptions, ChunkLoadPriority,
    ChunkLoadStats, ReadSubchunks, WorldPipelineOptions, WorldThreadingOptions,
};
use bedrock_world::world::{OpenOptions, World};
use bedrock_world::{SlimeChunkBounds, SubChunkDecodeMode};
use gpui_3d::{AlphaMode, Material, Mesh, MeshId, MeshPart, TextureAsset, Vec2, Vec3, Vertex};
use image::RgbaImage;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError, channel,
    sync_channel,
};
#[cfg(debug_assertions)]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
pub(super) mod material_audit;
mod mesh_assets;
mod pbr;
mod texture_alpha;
mod water;
use texture_alpha::{TextureAlphaContent, texture_alpha_content};
use mesh_assets::MeshAssets;
mod gpu_cubes;
mod lighting;
mod occluders;
mod prefetch;
mod visibility_index;
use prefetch::{BatchWait, IDLE_READ_INTERVAL, IdleChunkReads, PendingChunkBatch};
use visibility_index::VisibilityIndex;

const LOAD_BATCH_CHUNKS: usize = 16;
// Keep wide LevelDB read batches, but publish CPU mesh/texture work in small
// camera-priority waves. Commands are observed between waves, so a rapid view
// turn never forces finishing all 16 old-camera mesh builds.
const STREAM_MESH_BATCH_CHUNKS: usize = 4;
const MAX_PENDING_MESH_EVENTS: usize = 16;
const CACHE_HYSTERESIS_CHUNKS: i32 = 2;
const MESH_BAND_BLOCKS: i32 = 64;
const MESH_BAND_HEIGHT: f64 = MESH_BAND_BLOCKS as f64;
const TERRAIN_REFERENCE_Y: i32 = 64;
const TEXTURE_MAX_DIMENSION: u32 = 4096;
const CHUNK_MESH_ID_SALT: u64 = 0x574f_524c_4433_444d;
const MATERIAL_INDEX_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum VisibilityRefresh {
    Verify,
    IfDue,
}

fn material_index_flush_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= MATERIAL_INDEX_FLUSH_INTERVAL)
}

#[cfg(test)]
#[test]
fn material_index_flush_coalesces_status_updates() {
    let first = Instant::now();
    assert!(material_index_flush_due(None, first));
    assert!(!material_index_flush_due(
        Some(first),
        first + MATERIAL_INDEX_FLUSH_INTERVAL - Duration::from_millis(1)
    ));
    assert!(material_index_flush_due(
        Some(first),
        first + MATERIAL_INDEX_FLUSH_INTERVAL
    ));
}

mod texture_mips;
#[cfg(test)]
use texture_mips::downsample_texture;
use texture_mips::{mipmapped_data_texture, mipmapped_texture};

fn texture_storage_bytes(texture: &TextureAsset) -> usize {
    (0..texture.mip_level_count())
        .filter_map(|level| texture.mip_pixels(level))
        .map(<[u8]>::len)
        .sum()
}

/// Configuration for one 3D editor chunk worker.
pub struct ChunkServiceConfig {
    pub world_path: PathBuf,
    pub world_name: String,
    pub dimension: Dimension,
    pub package_roots: Vec<PathBuf>,
    pub view_radius: i32,
}

#[derive(Default)]
struct PendingViews {
    views: VecDeque<ChunkServiceCommand>,
    can_replace_last: bool,
}

/// UI-side handle of the background chunk worker.
pub struct ChunkServiceHandle {
    commands: Sender<ChunkServiceCommand>,
    pending_views: Arc<Mutex<PendingViews>>,
    events: Option<Receiver<ChunkServiceEvent>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ChunkServiceHandle {
    /// Queues a command; pending camera views are replaced by the newest one.
    pub fn send(&self, command: ChunkServiceCommand) -> bool {
        let mut pending = self
            .pending_views
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if matches!(command, ChunkServiceCommand::SetView { .. }) {
            if pending.can_replace_last {
                if let Some(last) = pending.views.back_mut() {
                    *last = command;
                    return true;
                }
            }
            pending.views.push_back(command);
            pending.can_replace_last = true;
            if self
                .commands
                .send(ChunkServiceCommand::ViewUpdated)
                .is_err()
            {
                pending.views.pop_back();
                return false;
            }
            true
        } else {
            pending.can_replace_last = false;
            self.commands.send(command).is_ok()
        }
    }

    /// Pops one pending worker event without blocking.
    pub fn try_recv(&self) -> Option<ChunkServiceEvent> {
        self.events.as_ref()?.try_recv().ok()
    }

    /// Requests worker shutdown. The worker exits after the current chunk.
    pub fn shutdown(&mut self) {
        let _ = self.commands.send(ChunkServiceCommand::Shutdown);
        // Release a worker blocked on a full event queue before detaching it.
        drop(self.events.take());
        if let Some(thread) = self.thread.take() {
            // The worker checks the shutdown command between chunks; joining here would
            // block the UI thread. Detach instead and let the process reclaim it.
            drop(thread);
        }
    }
}

impl Drop for ChunkServiceHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the background worker. World opening happens on the worker thread.
pub fn spawn_chunk_service(config: ChunkServiceConfig) -> Result<ChunkServiceHandle, String> {
    let (command_tx, command_rx) = channel();
    let (event_tx, event_rx) = sync_channel(MAX_PENDING_MESH_EVENTS);
    let pending_views = Arc::new(Mutex::new(PendingViews::default()));
    let worker_views = Arc::clone(&pending_views);
    let thread = std::thread::Builder::new()
        .name(format!(
            "world3d-stream-{}",
            sanitize_thread_name(&config.world_name)
        ))
        .stack_size(8 * 1024 * 1024)
        .spawn(move || run_worker(config, command_rx, event_tx, worker_views))
        .map_err(|error| format!("启动 3D 区块线程失败：{error}"))?;
    Ok(ChunkServiceHandle {
        commands: command_tx,
        pending_views,
        events: Some(event_rx),
        thread: Some(thread),
    })
}

fn sanitize_thread_name(name: &str) -> String {
    name.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .take(24)
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct ViewState {
    generation: u64,
    dimension: Dimension,
    camera: [f64; 3],
    forward_xz: [f32; 2],
    forward_y: f32,
    radius: i32,
    view_distance: f32,
}

impl ViewState {
    fn terrain_focus(self) -> Option<(i32, i32)> {
        // This estimate only orders requests. Real geometry, the active
        // radius and portal visibility still decide what gets rendered.
        let height_above_terrain = self.camera[1] - f64::from(TERRAIN_REFERENCE_Y);
        let [fx, fz] = self.forward_xz.map(f64::from);
        if height_above_terrain <= 16.0
            || self.forward_y >= 0.0
            || fx * fx + fz * fz < 0.0625
        {
            return None;
        }
        let distance = (height_above_terrain / f64::from(-self.forward_y).max(0.125))
            .min(f64::from(self.radius) * 12.0);
        let x = ((self.camera[0] + fx * distance) / 16.0).floor() as i32;
        let z = ((self.camera[2] + fz * distance) / 16.0).floor() as i32;
        Some((x, z))
    }

    fn focus_radius(self) -> i32 {
        (self.radius / 3).clamp(2, 8)
    }
}

#[derive(Default)]
struct ChunkCursor {
    ring: i32,
    offset: usize,
    ring_positions: Vec<(i32, i32)>,
    // World coordinates not yet visited after moving a completed disk.
    entering: Vec<ChunkPos>,
}

impl ChunkCursor {
    fn shift(&mut self, view: ViewState, from: (i32, i32), to: (i32, i32)) {
        let r = view.radius;
        if self.ring <= r || from.0.abs_diff(to.0).max(from.1.abs_diff(to.1)) > r as u32 {
            // The previous disk was not enumerated, or the camera teleported.
            *self = Self::default();
            return;
        }
        self.entering.retain(|&p| inside_view(p, view.dimension, to.0, to.1, r));
        // Subtract the two circular scanlines. Unconsumed entries from the
        // previous disk are disjoint from the new strips, even on reversal.
        let width = |dz: i32| (r * r - dz * dz).isqrt();
        for dz in -r..=r {
            let z = to.1 + dz;
            let (left, right) = (to.0 - width(dz), to.0 + width(dz));
            let mut push = |x| self.entering.push(ChunkPos { x, z, dimension: view.dimension });
            let old_dz = z - from.1;
            if old_dz.abs() > r {
                (left..=right).for_each(push);
            } else {
                let half = width(old_dz);
                (left..=right.min(from.0 - half - 1)).for_each(&mut push);
                (left.max(from.0 + half + 1)..=right).for_each(push);
            }
        }
        self.order_entering(view);
    }

    fn order_entering(&mut self, view: ViewState) {
        self.entering
            .sort_unstable_by_key(|&p| std::cmp::Reverse(renderable_dirty_priority(p, view)));
    }

    /// Re-rank only the unconsumed part of the current ring. Changing yaw
    /// must not restart DB reads or revisit already considered columns.
    fn reprioritize_remaining(&mut self, forward_xz: [f32; 2]) {
        self.ring_positions[self.offset..].sort_by(|&(ax, az), &(bx, bz)| {
            let a = ax as f32 * forward_xz[0] + az as f32 * forward_xz[1];
            let b = bx as f32 * forward_xz[0] + bz as f32 * forward_xz[1];
            b.total_cmp(&a).then_with(|| (ax, az).cmp(&(bx, bz)))
        });
    }

    fn next(
        &mut self,
        dimension: Dimension,
        center_x: i32,
        center_z: i32,
        radius: i32,
        forward_xz: [f32; 2],
    ) -> Option<ChunkPos> {
        if self.ring > radius {
            return self.entering.pop();
        }
        Some(self.next_in_ring(dimension, center_x, center_z, radius, forward_xz))
    }

    fn next_in_ring(
        &mut self,
        dimension: Dimension,
        center_x: i32,
        center_z: i32,
        radius: i32,
        forward_xz: [f32; 2],
    ) -> ChunkPos {
        if self.ring_positions.is_empty() {
            let r = self.ring;
            if r == 0 {
                self.ring_positions.push((0, 0));
            } else {
                for dx in -r..=r {
                    self.ring_positions.push((dx, -r));
                    self.ring_positions.push((dx, r));
                }
                for dz in (-r + 1)..r {
                    self.ring_positions.push((-r, dz));
                    self.ring_positions.push((r, dz));
                }
                self.ring_positions.retain(|&(dx, dz)| {
                    super::chunk_range::contains(i64::from(dx), i64::from(dz), radius)
                });
                self.ring_positions.sort_by(|&(ax, az), &(bx, bz)| {
                    let a = ax as f32 * forward_xz[0] + az as f32 * forward_xz[1];
                    let b = bx as f32 * forward_xz[0] + bz as f32 * forward_xz[1];
                    b.total_cmp(&a).then_with(|| (ax, az).cmp(&(bx, bz)))
                });
            }
        }
        let (dx, dz) = self.ring_positions[self.offset];
        self.offset += 1;
        if self.offset == self.ring_positions.len() {
            self.ring += 1;
            self.offset = 0;
            self.ring_positions.clear();
        }
        ChunkPos {
            x: center_x + dx,
            z: center_z + dz,
            dimension,
        }
    }
}

#[cfg(test)]
fn desired_chunk_positions(
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
) -> BTreeSet<ChunkPos> {
    let mut positions = BTreeSet::new();
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            if !super::chunk_range::contains(i64::from(dx), i64::from(dz), radius) {
                continue;
            }
            positions.insert(ChunkPos {
                x: center_x + dx,
                z: center_z + dz,
                dimension,
            });
        }
    }
    positions
}

fn inside_cache_hysteresis(
    pos: ChunkPos,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
) -> bool {
    let margin = (radius / 4).clamp(1, CACHE_HYSTERESIS_CHUNKS);
    inside_view(
        pos,
        dimension,
        center_x,
        center_z,
        radius.saturating_add(margin),
    )
}

#[inline]
fn mesh_direction_distance_priority(
    pos: ChunkPos,
    center: (i32, i32),
    forward_xz: [f32; 2],
) -> (bool, i64) {
    let dx = i64::from(pos.x) - i64::from(center.0);
    let dz = i64::from(pos.z) - i64::from(center.1);
    let distance_sq = dx * dx + dz * dz;
    let dot = dx as f32 * forward_xz[0] + dz as f32 * forward_xz[1];
    // Equivalent to dot >= 0.25 * sqrt(distance_sq), without a sqrt
    // for every dirty column/sort key.
    let ahead = dot >= 0.0 && dot * dot >= distance_sq as f32 * 0.0625;
    (!ahead, distance_sq)
}

/// Only a column whose *every known render band* is certified unreachable
/// may skip the entire expensive neighbor hydration/model/mesh wave. An empty
/// candidate set must never be considered hidden (unknown geometry is open).
fn fully_hidden_mesh_columns(
    candidates: &BTreeSet<(ChunkPos, i32)>,
    hidden: &BTreeSet<(ChunkPos, i32)>,
) -> HashSet<ChunkPos> {
    let mut all_hidden = HashMap::<ChunkPos, bool>::new();
    for &(pos, band) in candidates {
        let value = all_hidden.entry(pos).or_insert(true);
        *value &= hidden.contains(&(pos, band));
    }
    all_hidden
        .into_iter()
        .filter_map(|(pos, skip)| skip.then_some(pos))
        .collect()
}

fn mesh_target_priority(
    pos: ChunkPos,
    loaded: &std::collections::HashSet<ChunkPos>,
    center: (i32, i32),
    forward_xz: [f32; 2],
) -> (bool, bool, i64) {
    let (behind, distance_sq) = mesh_direction_distance_priority(pos, center, forward_xz);
    (!loaded.contains(&pos), behind, distance_sq)
}

#[inline]
fn lazy_meshing_disabled() -> bool {
    #[cfg(debug_assertions)]
    {
        static DISABLED: OnceLock<bool> = OnceLock::new();
        *DISABLED.get_or_init(|| std::env::var_os("BMCBL_WORLD3D_DISABLE_LAZY_MESH").is_some())
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

#[inline]
pub(super) fn portal_culling_disabled() -> bool {
    #[cfg(debug_assertions)]
    {
        static DISABLED: OnceLock<bool> = OnceLock::new();
        *DISABLED
            .get_or_init(|| std::env::var_os("BMCBL_WORLD3D_DISABLE_PORTAL_VISIBILITY").is_some())
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Background columns in the rear hemisphere can defer expensive
/// block-model expansion, texture resolution and GPU Section allocation.
/// A generous 4-column near field is always built eagerly. The 120-degree
/// rear cone is deliberately smaller than a full rear half-space so FOV,
/// pitch changes and seam visibility cannot cause obvious near-camera holes.
/// Cached decoded probes remain available for picking and world queries.
fn lazy_mesh_column(pos: ChunkPos, view: ViewState) -> bool {
    if lazy_meshing_disabled() {
        return false;
    }
    if pos.dimension != view.dimension {
        return false;
    }
    let dx = f64::from(pos.x) * 16.0 + 8.0 - view.camera[0];
    let dz = f64::from(pos.z) * 16.0 + 8.0 - view.camera[2];
    let distance_sq = dx * dx + dz * dz;
    if distance_sq < (5.0 * 16.0_f64).powi(2) {
        return false;
    }
    let [fx, fz] = view.forward_xz;
    let forward_length_sq = f64::from(fx) * f64::from(fx) + f64::from(fz) * f64::from(fz);
    if forward_length_sq < 0.25 {
        // Looking nearly vertically: don't skip columns based on yaw.
        return false;
    }
    let dot = dx * f64::from(fx) + dz * f64::from(fz);
    // Compare the squared cosine only on the rear side of the camera.
    // Avoid two square roots and a division on every candidate.
    dot < 0.0 && dot * dot > distance_sq * forward_length_sq * 0.3025
}

/// Conservative Section-sphere rejection *before* model or vertex generation.
/// Portal reachability answers whether a cave connects to outside air; this
/// separate test answers whether the camera can see any part of a 64-block
/// render band. The generous 75-degree half-cone and 48-block inflated sphere
/// include the normal viewport and one-cell seams. Never reject the near
/// interaction region, or a view with an invalid/zero forward vector.
/// No GPU depth/Hi-Z query or CPU readback is involved.
fn frustum_hidden_band(pos: ChunkPos, band: i32, view: ViewState) -> bool {
    if pos.dimension != view.dimension {
        return false;
    }
    let delta = [
        f64::from(pos.x) * 16.0 + 8.0 - view.camera[0],
        f64::from(band) * MESH_BAND_HEIGHT + 32.0 - view.camera[1],
        f64::from(pos.z) * 16.0 + 8.0 - view.camera[2],
    ];
    let distance_sq = delta.iter().map(|d| d * d).sum::<f64>();
    if distance_sq < (8.0 * 16.0_f64).powi(2) {
        return false;
    }
    let forward = [
        f64::from(view.forward_xz[0]),
        f64::from(view.forward_y),
        f64::from(view.forward_xz[1]),
    ];
    let forward_sq = forward.iter().map(|d| d * d).sum::<f64>();
    if !distance_sq.is_finite() || !forward_sq.is_finite() || forward_sq < 0.25 {
        return false;
    }
    const RADIUS: f64 = 48.0;
    const COS_HALF_CONE: f64 = 0.258_819_045_102_520_74; // cos(75 degrees)
    let distance = distance_sq.sqrt();
    let dot = delta.iter().zip(forward).map(|(d, f)| d * f).sum::<f64>() / forward_sq.sqrt();
    dot + RADIUS < (distance - RADIUS) * COS_HALF_CONE
}

fn frustum_hidden_bands(
    candidates: &BTreeSet<(ChunkPos, i32)>,
    view: ViewState,
) -> BTreeSet<(ChunkPos, i32)> {
    candidates
        .iter()
        .copied()
        .filter(|&(pos, band)| frustum_hidden_band(pos, band, view))
        .collect()
}

fn section_priority(pos: ChunkPos, section_y: i32, view: ViewState) -> (bool, u64) {
    let dx = f64::from(pos.x) * 16.0 + 8.0 - view.camera[0];
    let dy = f64::from(section_y) * MESH_BAND_HEIGHT + MESH_BAND_HEIGHT * 0.5 - view.camera[1];
    let dz = f64::from(pos.z) * 16.0 + 8.0 - view.camera[2];
    let distance_sq = dx * dx + dy * dy + dz * dz;
    let forward = dx * f64::from(view.forward_xz[0])
        + dy * f64::from(view.forward_y)
        + dz * f64::from(view.forward_xz[1]);
    (
        distance_sq > MESH_BAND_HEIGHT * MESH_BAND_HEIGHT && forward < 0.0,
        distance_sq as u64,
    )
}

fn coarse_lod_for_view(
    pos: ChunkPos,
    view: ViewState,
    detail_distance: i32,
    was_coarse: bool,
) -> bool {
    if view.dimension != Dimension::Overworld
        || view.camera[1] < f64::from(TERRAIN_REFERENCE_Y)
        || detail_distance == i32::MAX
    {
        return false;
    }
    // Compare the nearest point on the column, not the far corner. A
    // three-chunk gap keeps a small reversal from immediately rebuilding it.
    let dx = ((f64::from(pos.x) * 16. + 8. - view.camera[0]).abs() - 8.).max(0.);
    let dz = ((f64::from(pos.z) * 16. + 8. - view.camera[2]).abs() - 8.).max(0.);
    let limit = f64::from(detail_distance) + if was_coarse { 0. } else { 48. };
    dx * dx + dz * dz > limit * limit
}

fn partition_section_faces(
    pos: ChunkPos,
    faces: Vec<bedrock_scene::stream::StreamFace>,
    view: ViewState,
) -> Vec<(i32, Vec<bedrock_scene::stream::StreamFace>)> {
    let mut sections = BTreeMap::<i32, Vec<bedrock_scene::stream::StreamFace>>::new();
    for face in faces {
        sections.entry(face_band_y(&face)).or_default().push(face);
    }
    let mut sections = sections.into_iter().collect::<Vec<_>>();
    sections.sort_by_key(|(section_y, _)| section_priority(pos, *section_y, view));
    sections
}

/// Ordinary cube face/AO samples reach one cell across horizontal boundaries.
fn edit_cube_targets(pos: ChunkPos, min: [i32; 3], max: [i32; 3]) -> Option<Vec<ChunkPos>> {
    if (0..3).any(|i| min[i] > max[i]) || [min, max].iter().any(|p|
        p[0].div_euclid(16) != pos.x || p[2].div_euclid(16) != pos.z) { return None; }
    let mut targets = Vec::with_capacity(4);
    for z in min[2].saturating_sub(1).div_euclid(16)..=max[2].saturating_add(1).div_euclid(16) {
        for x in min[0].saturating_sub(1).div_euclid(16)..=max[0].saturating_add(1).div_euclid(16) {
            targets.push(ChunkPos { x, z, ..pos });
        }
    }
    Some(targets)
}

fn edit_height_bands(min: i32, max: i32) -> (i32, i32) {
    // One-cell face/AO halo plus the upper face's integer boundary.
    (min.saturating_sub(2).div_euclid(MESH_BAND_BLOCKS),
     max.saturating_add(2).div_euclid(MESH_BAND_BLOCKS))
}

#[cfg(test)]
#[test]
fn local_edit_material_matches_full_scene_across_an_edge_and_height_boundary() {
    use bedrock_world::world::{FlatWorldPlan, CreateOptions};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("band-oracle");
    FlatWorldPlan::parse(5, 5, "stone*1").unwrap()
        .create_new(&path, CreateOptions::new("band oracle", 1)).unwrap();
    let dim = Dimension::Overworld;
    let write = |xyz: [i32; 3], name: &str| {
        let world = World::open(&path, OpenOptions { read_only: false, ..Default::default() }).unwrap();
        bedrock_world::editor::set_block_state(&world, dim, bedrock_world::BlockPos {
            x: xyz[0], y: xyz[1], z: xyz[2] }, BlockState { name: name.into(),
            states: Default::default(), version: Some(18_168_865) },
            &bedrock_world::WriteGuard::confirmed(path.clone(), "band oracle")).unwrap();
    };
    let pos = ChunkPos { dimension: dim, x: 0, z: 0 };
    let edge = [15, 63, 8];
    for xyz in [edge, [16,64,8], [8,145,8]] { write(xyz, "minecraft:stone"); }
    let mut worker = Worker::new(&ChunkServiceConfig { world_path: path.clone(),
        world_name: "band oracle".into(), dimension: dim, package_roots: Vec::new(), view_radius: 64 },
        World::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap());
    worker.view = ViewState { generation: 1, dimension: dim, camera: [8.,96.,8.],
        forward_xz: [0., -1.], forward_y: -0.5, radius:64, view_distance:1024. };
    // A column deferred by an earlier visibility snapshot can become
    // reachable when the last neighbour arrives, with no new SetView.
    let ahead = ChunkPos { z: -3, ..pos };
    worker.deferred_db_reads.insert(ahead);
    worker.index_hidden_columns.insert(ahead);
    worker.reconcile_visibility();
    assert!(worker.urgent_chunks.remove(&ahead));
    assert!(!worker.deferred_db_reads.contains(&ahead));
    let coords: Vec<_> = (-2..=2).flat_map(|z| (-2..=2).map(move |x| ChunkPos {x,z,..pos})).collect();
    for (p, chunk) in worker.load_batch(&coords).chunks { worker.cache.insert(p, chunk.unwrap().unwrap()); }
    let (tx, rx) = sync_channel(512);
    let hold = || rx.try_iter().filter_map(|e| match e {
        ChunkServiceEvent::Chunk(payload) => Some(payload.mesh), _ => None }).collect::<Vec<_>>();
    worker.mesh_targets(&tx,&coords,MeshTargetScope::ChangedOnly);
    let mut held = hold();
    let east = ChunkPos {x:1,..pos};
    let meshes = |w: &Worker| w.published_sections.iter().filter_map(|(&(p,y),m)|
        (p == pos || p == east).then(|| ((p,y),m.upgrade().unwrap()))).collect::<BTreeMap<_,_>>();
    let before = meshes(&worker);
    assert!(before.contains_key(&(pos,2)));
    worker.mark_bands_changed(pos, (0, 0));
    assert_eq!(worker.mesh_deltas[&pos], [(0, 0)]);
    worker.dirty_meshes.remove(&pos);
    worker.mesh_targets(&tx, &[pos], MeshTargetScope::ChangedOnly);
    held.extend(hold());
    assert!(Arc::ptr_eq(&before[&(pos, 2)], &meshes(&worker)[&(pos, 2)]));
    assert!(worker.last_reused_sections > 0 && worker.mesh_deltas.is_empty());
    worker.mark_bands_changed(pos, (0, 0));
    worker.mark_geometry_changed(pos);
    worker.mark_bands_changed(pos, (2, 2));
    assert!(!worker.mesh_deltas.contains_key(&pos));
    worker.dirty_meshes.remove(&pos);
    assert!(worker.boundary_pairs.contains(&(pos.min(east), pos.max(east))),
        "co-meshed neighbors are resident even while temporarily owned by the builder");
    write(edge,"minecraft:dirt");
    worker.refresh_edit_reader().unwrap();
    assert!(worker.try_local_edit(&tx,pos,edge,edge), "certified ordinary cube change");
    held.extend(hold());
    let partial = meshes(&worker);
    assert!(Arc::ptr_eq(&before[&(pos,2)], &partial[&(pos,2)]));
    assert!(worker.last_reused_sections > 0);
    assert_eq!(worker.last_mesh_targets,2);
    assert_eq!(worker.cache[&pos].probe.block_at(edge[0],edge[1],edge[2]).unwrap().state.name, "minecraft:dirt");
    eprintln!("edit oracle: {} columns, {} retained sections", worker.last_mesh_targets,worker.last_reused_sections);
    worker.mesh_targets(&tx, &[pos, east], MeshTargetScope::ChangedOnly);
    held.extend(hold());
    let full = meshes(&worker);
    assert!(partial.keys().eq(full.keys()));
    for (key, actual) in &partial { assert!(same_chunk_render_geometry(actual,&full[key]), "mesh {key:?}"); }
    worker.lighting = super::rendering::LightingMode::Vanilla;
    assert!(!worker.try_local_edit(&tx,pos,edge,edge));
    worker.lighting = super::rendering::LightingMode::NightVision;
    write(edge,"minecraft:air");
    worker.refresh_edit_reader().unwrap();
    assert!(!worker.try_local_edit(&tx,pos,edge,edge), "changed portal occupancy needs normal publication");
    drop(held);
}

#[cfg(test)]
#[test]
fn local_edit_reader_sees_committed_wal_and_undo_without_reopening_window() {
    use bedrock_world::world::{FlatWorldPlan, CreateOptions};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("edit-world");
    FlatWorldPlan::parse(1, 1, "stone*1").unwrap()
        .create_new(&path, CreateOptions::new("edit test", 1)).unwrap();
    let reader = World::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap();
    let config = ChunkServiceConfig { world_path: path.clone(), world_name: "edit".into(),
        dimension: Dimension::Overworld, package_roots: Vec::new(), view_radius: 1 };
    let mut worker = Worker::new(&config, reader);
    let pos = ChunkPos { dimension: Dimension::Overworld, x: 0, z: 0 };
    let at = |worker: &mut Worker| worker.load_chunk(pos).unwrap().unwrap().probe
        .block_at(8,-64,8).unwrap().state.name.clone();
    assert_eq!(at(&mut worker),"minecraft:stone");
    for (before, after) in [("minecraft:stone","minecraft:dirt"),("minecraft:dirt","minecraft:stone")] {
        let writable = World::open(&path, OpenOptions { read_only: false, ..Default::default() }).unwrap();
        bedrock_world::editor::set_block_state(&writable, pos.dimension,
            bedrock_world::BlockPos { x:8,y:-64,z:8 }, BlockState { name: after.to_owned(),
            states: Default::default(), version: Some(18_168_865) },
            &bedrock_world::WriteGuard::confirmed(path.clone(), "test edit")).unwrap();
        drop(writable);
        assert_eq!(at(&mut worker), before, "the old reader is a pinned snapshot");
        worker.refresh_edit_reader().unwrap();
        assert_eq!(at(&mut worker), after);
    }
}

#[cfg(test)]
#[test]
fn local_edit_halo_preserves_negative_borders_and_band_edges() {
    let p = ChunkPos { x: -1, z: 0, dimension: Dimension::Overworld };
    let columns = |x, y, z| edit_cube_targets(p, [x,y,z], [x,y,z]).unwrap();
    assert_eq!(columns(-8,-32,7), vec![p]);
    assert_eq!(columns(-16,-64,7).len(), 2);
    let corner = columns(-1,63,15);
    assert_eq!(corner.len(), 4);
    assert!(corner.iter().any(|p| p.x == 0 && p.z == 1));
    assert_eq!(edit_height_bands(-32,-32), (-1,-1));
    assert_eq!(edit_height_bands(-64,-64), (-2,-1));
    assert_eq!(edit_height_bands(63,64), (0,1));
    assert!(edit_cube_targets(p, [-1,0,0], [0,0,0]).is_none());
}

fn neighbor_affected_bands(min_y: i32, max_y: i32) -> (i32, i32) {
    (
        (min_y - 15).div_euclid(MESH_BAND_BLOCKS),
        (max_y + 15).div_euclid(MESH_BAND_BLOCKS),
    )
}

/// Partial model snapshots are valid only while their omitted cave bands
/// remain certified hidden. A newly visible target or adjacent seam request
/// must restore its full decoded model set from the retained World.
fn unexpanded_rehydration_required(
    pos: ChunkPos,
    is_target: bool,
    unexpanded: &BTreeSet<i32>,
    deferred: &BTreeSet<(ChunkPos, i32)>,
) -> bool {
    !unexpanded.is_empty()
        && (!is_target
            || unexpanded
                .iter()
                .any(|&band| !deferred.contains(&(pos, band))))
}

// A deferred column still owns real neighbor geometry. It may skip its own
// GPU mesh, but must provide a full voxel/boundary mask while an adjacent
// target is meshed; otherwise internal seam faces become visible until the
// delayed column is eventually promoted.
fn mesh_neighbor_hydration_required(is_target: bool, has_blocks: bool, has_boundary: bool) -> bool {
    !has_blocks && (is_target || !has_boundary)
}

const CHUNK_NEIGHBOR_OFFSETS: [(i32, i32); 8] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeshCoordinateSpace {
    World,
    TemplateLocal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeshTargetScope {
    ChangedOnly,
    WithNeighbors,
}

fn mesh_target_positions(
    changed: &[ChunkPos],
    scope: MeshTargetScope,
    affects: impl Fn(&ChunkPos, &ChunkPos) -> bool,
) -> BTreeSet<ChunkPos> {
    let mut targets = BTreeSet::new();
    for pos in changed {
        targets.insert(*pos);
        if scope == MeshTargetScope::WithNeighbors {
            for (dx, dz) in CHUNK_NEIGHBOR_OFFSETS {
                let neighbor = ChunkPos {
                    x: pos.x + dx,
                    z: pos.z + dz,
                    dimension: pos.dimension,
                };
                if affects(pos, &neighbor) {
                    targets.insert(neighbor);
                }
            }
        }
    }
    targets
}

/// Canonical unordered boundary edge. A completed pair is refreshed once rather
/// than permanently suppressing all future neighbour updates for either column.
fn record_boundary_pair(
    pairs: &mut BTreeSet<(ChunkPos, ChunkPos)>,
    a: ChunkPos,
    b: ChunkPos,
) -> bool {
    pairs.insert(if a <= b { (a, b) } else { (b, a) })
}

fn forget_boundary_pairs(pairs: &mut BTreeSet<(ChunkPos, ChunkPos)>, pos: ChunkPos) {
    // A column has at most four shared edges. Remove those directly instead
    // of scanning every active edge on each streaming unload (quadratic churn).
    for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
        let (Some(x), Some(z)) = (pos.x.checked_add(dx), pos.z.checked_add(dz)) else {
            continue;
        };
        let neighbour = ChunkPos { x, z, ..pos };
        let key = if pos <= neighbour {
            (pos, neighbour)
        } else {
            (neighbour, pos)
        };
        pairs.remove(&key);
    }
}

fn forget_published_sections(
    published: &mut BTreeMap<(ChunkPos, i32), Weak<World3dChunkMesh>>,
    pos: ChunkPos,
    keep: &[i32],
) {
    let stale = published
        .range((pos, i32::MIN)..=(pos, i32::MAX))
        .filter_map(|(key, _)| (!keep.contains(&key.1)).then_some(*key))
        .collect::<Vec<_>>();
    for key in stale {
        published.remove(&key);
    }
}

fn retain_deferred_sections(
    pos: ChunkPos,
    deferred: &BTreeSet<(ChunkPos, i32)>,
    published: &BTreeMap<(ChunkPos, i32), Weak<World3dChunkMesh>>,
    complete: &mut Vec<i32>,
    retained: &mut Vec<Arc<World3dChunkMesh>>,
) -> usize {
    let previous = retained.len();
    for key in deferred.range((pos, i32::MIN)..=(pos, i32::MAX)) {
        if !complete.contains(&key.1)
            && let Some(mesh) = published.get(key).and_then(Weak::upgrade)
        {
            complete.push(key.1);
            retained.push(mesh);
        }
    }
    retained.len() - previous
}

/// Render state also includes Hi-Z occluder boxes. A change in those boxes
/// needs a new Scene snapshot but does NOT require re-uploading the same voxel
/// mesh to the GPU. Keep the two comparisons separate.
fn same_chunk_render_geometry(left: &World3dChunkMesh, right: &World3dChunkMesh) -> bool {
    left.occluders == right.occluders && same_chunk_mesh_contents(left, right)
}

fn same_chunk_mesh_contents(left: &World3dChunkMesh, right: &World3dChunkMesh) -> bool {
    left.pos == right.pos
        && left.section_y == right.section_y
        && left.origin == right.origin
        && left.faces == right.faces
        && left.triangles == right.triangles
        && left.missing_texture_faces == right.missing_texture_faces
        // A fresh Material::new() has a different ID even when its shader
        // parameters and all texture bindings are bit-for-bit identical.
        // Treat only actual visual changes as Section-content invalidation.
        && left.materials.len() == right.materials.len()
        && left.materials.iter().zip(right.materials.iter())
            .all(|(a, b)| a.render_content_eq(b))
        && left.textures.iter().map(|texture| texture.id())
            .eq(right.textures.iter().map(|texture| texture.id()))
        && left.mesh.same_voxel_quad_geometry(&right.mesh)
}

/// Preserve the existing MeshId/generation and native GPU geometry even if
/// the Section's Hi-Z boxes changed after a neighbouring column was loaded.
/// New scene occluders still flow through the ordinary Section update.
fn reuse_section_gpu_mesh(
    previous: &World3dChunkMesh,
    updated: &mut Arc<World3dChunkMesh>,
) -> bool {
    if !same_chunk_mesh_contents(previous, updated) {
        return false;
    }
    let resident = Arc::make_mut(updated);
    resident.mesh = Arc::clone(&previous.mesh);
    // Reuse immutable MaterialId snapshots as well: otherwise the newly
    // allocated IDs would dirty DrawParams on every unchanged remesh.
    resident.materials = Arc::clone(&previous.materials);
    true
}

/// Select only the nearest K visible columns from a potentially large
/// backlog. The original code cloned and sorted the entire visible set even
/// when the caller could submit only a handful of Sections per batch.
///
/// A max-heap keeps O(K) temporary records and O(N log K) CPU work. Tie
/// ordering follows ChunkPos's BTreeSet order, preserving deterministic
/// center-first publication and the exact result of a stable full sort.
fn nearest_view_positions(
    positions: impl IntoIterator<Item = ChunkPos>,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
    limit: usize,
) -> Vec<ChunkPos> {
    if limit == 0 {
        return Vec::new();
    }
    let mut nearest = std::collections::BinaryHeap::with_capacity(limit);
    for pos in positions {
        if !inside_view(pos, dimension, center_x, center_z, radius) {
            continue;
        }
        let dx = i64::from(pos.x) - i64::from(center_x);
        let dz = i64::from(pos.z) - i64::from(center_z);
        let key = (dx * dx + dz * dz, pos);
        if nearest.len() < limit {
            nearest.push(key);
        } else if nearest.peek().is_some_and(|&worst| key < worst) {
            nearest.pop();
            nearest.push(key);
        }
    }
    nearest
        .into_sorted_vec()
        .into_iter()
        .map(|(_, pos)| pos)
        .collect()
}

fn take_visible_dirty_meshes(
    dirty: &mut BTreeSet<ChunkPos>,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
    limit: usize,
) -> Vec<ChunkPos> {
    let visible = nearest_view_positions(
        dirty.iter().copied(),
        dimension,
        center_x,
        center_z,
        radius,
        limit,
    );
    for pos in &visible {
        dirty.remove(pos);
    }
    visible
}

fn visible_dirty_meshes(
    dirty: &BTreeSet<ChunkPos>,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
) -> Vec<ChunkPos> {
    let mut visible = dirty
        .iter()
        .copied()
        .filter(|pos| inside_view(*pos, dimension, center_x, center_z, radius))
        .collect::<Vec<_>>();
    visible.sort_by_key(|pos| {
        let dx = i64::from(pos.x) - i64::from(center_x);
        let dz = i64::from(pos.z) - i64::from(center_z);
        dx * dx + dz * dz
    });
    visible
}

/// A dirty rear Section remains dirty until the camera makes it relevant.
/// This mirrors JE's visible-first dirty rebuild queue: the underlying
/// immutable world/Probe is never discarded, and the old resident GPU mesh
/// stays valid as a fallback until the replacement is ready.
/// Streaming priority: immediate camera neighborhood, then four-column
/// radial groups ordered by the camera forward cone. Unlike a global
/// forward-first sort, a remote forward chunk cannot starve a nearby side
/// column after a fast turn. The key is deterministic and cheap to recompute
/// when the camera changes; no persistent stale priority queue is required.
fn renderable_dirty_priority(pos: ChunkPos, view: ViewState) -> (u8, i64, u8, i64, ChunkPos) {
    let center_x = (view.camera[0] / 16.0).floor() as i32;
    let center_z = (view.camera[2] / 16.0).floor() as i32;
    let dx = i64::from(pos.x) - i64::from(center_x);
    let dz = i64::from(pos.z) - i64::from(center_z);
    let distance_sq = dx * dx + dz * dz;
    let ring = dx.abs().max(dz.abs());
    // The inner four-column neighborhood is always distance-first, even
    // behind the camera: teleports, turns and noclip must not expose holes.
    if ring <= 4 {
        return (0, 0, 0, distance_sq, pos);
    }
    let fx = view.forward_xz[0];
    let fz = view.forward_xz[1];
    let dot = dx as f32 * fx + dz as f32 * fz;
    let radius_sq = distance_sq as f32;
    let direction = if fx * fx + fz * fz < 0.25 {
        1
    } else if dot >= 0.0 && dot * dot >= radius_sq * 0.0625 {
        0
    } else if dot < 0.0 && dot * dot > radius_sq * 0.3025 {
        2
    } else {
        1
    };
    (1, (ring - 5) / 4, direction, distance_sq, pos)
}

#[cfg(test)]
fn renderable_dirty_meshes(dirty: &BTreeSet<ChunkPos>, view: ViewState) -> Vec<ChunkPos> {
    let center_x = (view.camera[0] / 16.0).floor() as i32;
    let center_z = (view.camera[2] / 16.0).floor() as i32;
    let mut ready = dirty
        .iter()
        .copied()
        .filter(|pos| inside_view(*pos, view.dimension, center_x, center_z, view.radius))
        .filter(|pos| !lazy_mesh_column(*pos, view))
        .collect::<Vec<_>>();
    ready.sort_by_key(|pos| renderable_dirty_priority(*pos, view));
    ready
}

fn take_renderable_dirty_meshes(
    dirty: &mut BTreeSet<ChunkPos>,
    view: ViewState,
    limit: usize,
    first_mesh_if_ready: impl Fn(ChunkPos) -> Option<bool>,
) -> Vec<ChunkPos> {
    if limit == 0 {
        return Vec::new();
    }
    let center_x = (view.camera[0] / 16.0).floor() as i32;
    let center_z = (view.camera[2] / 16.0).floor() as i32;
    let focus = view.terrain_focus();
    // Select a bounded wave in O(N log K). Within a distance group,
    // give holes a mesh before refining already displayed neighbours.
    let mut nearest = std::collections::BinaryHeap::with_capacity(limit);
    for pos in dirty.iter().copied() {
        if !inside_view(pos, view.dimension, center_x, center_z, view.radius)
            || lazy_mesh_column(pos, view)
        {
            continue;
        }
        let (near, ring, heading, distance, _) = renderable_dirty_priority(pos, view);
        let Some(first) = first_mesh_if_ready(pos) else { continue };
        let mut key = (near + 2, ring, !first, heading, distance, pos);
        if first {
            if pos.x == center_x && pos.z == center_z {
                key = (0, 0, false, 0, distance, pos);
            } else if let Some((x, z)) = focus
                && inside_view(pos, view.dimension, x, z, view.focus_radius())
            {
                let dx = i64::from(pos.x) - i64::from(x);
                let dz = i64::from(pos.z) - i64::from(z);
                key = (
                    1,
                    (dx * dx + dz * dz).min(distance),
                    false,
                    0,
                    distance,
                    pos,
                );
            } else if distance <= 16 && focus.is_some() {
                // Interleave holes near the moving camera with the focus
                // rings rather than waiting behind the entire focus disk.
                key = (1, distance, false, 0, distance, pos);
            }
        }
        if nearest.len() < limit {
            nearest.push(key);
        } else if nearest.peek().is_some_and(|&worst| key < worst) {
            nearest.pop();
            nearest.push(key);
        }
    }
    let ready = nearest
        .into_sorted_vec()
        .into_iter()
        .map(|(_, _, _, _, _, pos)| pos)
        .collect::<Vec<_>>();
    for pos in &ready {
        dirty.remove(pos);
    }
    ready
}

/// Feedback from the previous mesh/upload wave. A slow GPU owner or complex
/// transparent model reduces the next CPU wave, without reducing frame rate
/// or allowing the dirty queue to stall completely.
fn interleaved_mesh_wave_size(face_ms: u64, convert_ms: u64, send_wait_ms: u64) -> usize {
    let work = face_ms
        .saturating_add(convert_ms)
        .saturating_add(send_wait_ms);
    if work >= 16 {
        1
    } else if work >= 8 {
        2
    } else {
        STREAM_MESH_BATCH_CHUNKS
    }
}

fn send_mesh_event(tx: &SyncSender<ChunkServiceEvent>, event: ChunkServiceEvent) -> Duration {
    let Err(TrySendError::Full(event)) = tx.try_send(event) else {
        return Duration::ZERO;
    };
    let started = Instant::now();
    let _ = tx.send(event);
    started.elapsed()
}

fn retain_urgent_chunks(urgent: &mut BTreeSet<ChunkPos>, view: ViewState) {
    let center_x = (view.camera[0] / 16.0).floor() as i32;
    let center_z = (view.camera[2] / 16.0).floor() as i32;
    urgent.retain(|pos| {
        inside_cache_hysteresis(*pos, view.dimension, center_x, center_z, view.radius)
    });
}

fn take_visible_urgent_chunks(
    urgent: &mut BTreeSet<ChunkPos>,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
    limit: usize,
) -> Vec<ChunkPos> {
    let visible = nearest_view_positions(
        urgent.iter().copied(),
        dimension,
        center_x,
        center_z,
        radius,
        limit,
    );
    for pos in &visible {
        urgent.remove(pos);
    }
    visible
}

#[cfg(test)]
mod view_tests {
    use super::{
        ChunkCursor, ChunkServiceEvent, ChunkServiceHandle, ViewState, cached_texture_source,
        chunk_mesh_id, coarse_lod_for_view, desired_chunk_positions, downsample_texture,
        face_band_y, face_vertex_color, forget_published_sections, frustum_hidden_band,
        fully_hidden_mesh_columns, grass_block_side_texture_keys, inside_cache_hysteresis,
        FaceColorOptions, MeshTargetScope,
        inside_view, intern_face_materials, is_full_grass_block_side_material,
        mesh_target_positions, mesh_target_priority, mipmapped_texture, partition_section_faces,
        premesh_opaque_terrain, same_chunk_render_geometry, section_priority,
        skip_premesh_subchunk, surrounded_chunk_candidates, take_visible_dirty_meshes,
        take_visible_urgent_chunks, unexpanded_rehydration_required, visible_dirty_meshes,
    };
    use bedrock_block_model::{ObjResolvedTexture, ResourceFile};
    use bedrock_world::{ChunkPos, Dimension};
    use gpui_3d::TextureColorSpace;
    use image::{Rgba, RgbaImage};
    use std::collections::BTreeSet;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::mpsc::{channel, sync_channel};
    use std::time::Duration;

    #[test]
    fn sealed_columns_skip_db_rehydration_but_partial_or_unknown_do_not() {
        let pos = |x| ChunkPos {
            x,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let candidates = BTreeSet::from([
            (pos(0), 0),
            (pos(0), 1),
            (pos(1), 0),
            (pos(1), 1),
            (pos(2), 0),
        ]);
        let hidden = BTreeSet::from([(pos(0), 0), (pos(0), 1), (pos(1), 1)]);
        assert_eq!(
            fully_hidden_mesh_columns(&candidates, &hidden),
            HashSet::from([pos(0)])
        );
        assert!(!fully_hidden_mesh_columns(&candidates, &hidden).contains(&pos(3)));
        assert!(fully_hidden_mesh_columns(&candidates, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn conservative_frustum_rejects_far_back_and_above_before_meshing() {
        let pos = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 32,
            view_distance: 528.0,
        };
        assert!(!frustum_hidden_band(pos(0, 0), 1, view));
        assert!(!frustum_hidden_band(pos(0, 18), 1, view));
        assert!(frustum_hidden_band(pos(0, -18), 1, view));
        assert!(frustum_hidden_band(pos(18, 0), 1, view));
        // The 48-block section sphere deliberately preserves moderately
        // elevated geometry. Only very distant vertical bands are rejected.
        assert!(frustum_hidden_band(pos(0, 18), 30, view));
        let looking_up = super::ViewState {
            forward_xz: [0.0, 0.0],
            forward_y: 1.0,
            ..view
        };
        assert!(!frustum_hidden_band(pos(0, 0), 11, looking_up));
    }

    #[test]
    fn packed_palette_premesh_only_certifies_known_opaque_terrain() {
        for name in [
            "minecraft:stone",
            "minecraft:deepslate",
            "minecraft:iron_ore",
            "minecraft:grass_block",
            "minecraft:bedrock",
        ] {
            assert!(premesh_opaque_terrain(name), "{name}");
        }
        for name in [
            "minecraft:air",
            "minecraft:water",
            "minecraft:glass",
            "minecraft:oak_stairs",
            "minecraft:oak_leaves",
            "minecraft:grass",
            "custom:stone",
        ] {
            assert!(!premesh_opaque_terrain(name), "{name}");
        }
    }

    #[test]
    fn hidden_band_expansion_keeps_only_neighbor_height_halos() {
        let hidden = BTreeSet::from([-1, 0, 1]);
        assert!(!skip_premesh_subchunk(-4, &hidden));
        assert!(skip_premesh_subchunk(-3, &hidden));
        assert!(skip_premesh_subchunk(1, &hidden));
        assert!(!skip_premesh_subchunk(7, &hidden));
        assert!(!skip_premesh_subchunk(8, &hidden));
    }

    #[test]
    fn promoted_underground_bands_force_complete_rehydration() {
        let pos = ChunkPos {
            x: -3,
            z: 7,
            dimension: Dimension::Overworld,
        };
        let missing = BTreeSet::from([0, 1]);
        let mut deferred = BTreeSet::from([(pos, 0), (pos, 1)]);
        assert!(!unexpanded_rehydration_required(
            pos, true, &missing, &deferred
        ));
        assert!(unexpanded_rehydration_required(
            pos, false, &missing, &deferred
        ));
        deferred.remove(&(pos, 0));
        assert!(unexpanded_rehydration_required(
            pos, true, &missing, &deferred
        ));
        assert!(!unexpanded_rehydration_required(
            pos,
            true,
            &BTreeSet::new(),
            &deferred
        ));
    }

    #[test]
    fn deferred_neighbor_without_boundary_must_restore_seam_occupancy() {
        use super::mesh_neighbor_hydration_required;
        // A deferred chunk may be absent from the GPU draw set, but it must
        // still suppress the covered side faces of adjacent loaded chunks.
        assert!(mesh_neighbor_hydration_required(false, false, false));
        assert!(mesh_neighbor_hydration_required(true, false, true));
        assert!(!mesh_neighbor_hydration_required(false, false, true));
        assert!(!mesh_neighbor_hydration_required(false, true, false));
        assert!(!mesh_neighbor_hydration_required(true, true, false));
    }

    #[test]
    fn rear_metadata_batch_omits_unused_biomes_and_block_entity_nbt() {
        let view = ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [1.0, 0.0],
            forward_y: 0.0,
            radius: 16,
            view_distance: 320.0,
        };
        let rear = [
            ChunkPos {
                x: -12,
                z: 0,
                dimension: view.dimension,
            },
            ChunkPos {
                x: -13,
                z: 0,
                dimension: view.dimension,
            },
        ];
        let foreground = ChunkPos {
            x: 12,
            z: 0,
            dimension: view.dimension,
        };
        let full = super::ChunkLoadOptions {
            data_request: super::ChunkDataRequest::new()
                .full_3d_indices()
                .biome(super::BiomeDataRequirement::All)
                .block_entities(),
            ..Default::default()
        };
        let lean = super::request_for_stream_batch(full.clone(), &rear, Some(view));
        assert_eq!(lean.data_request.subchunks, full.data_request.subchunks);
        assert_eq!(lean.data_request.biome, super::BiomeDataRequirement::None);
        assert!(!lean.data_request.block_entities);
        let mixed =
            super::request_for_stream_batch(full.clone(), &[rear[0], foreground], Some(view));
        assert_eq!(mixed.data_request, full.data_request);
        assert_eq!(
            super::request_for_stream_batch(full.clone(), &rear, None).data_request,
            full.data_request
        );
        assert_eq!(
            super::request_for_stream_batch(full.clone(), &[], Some(view)).data_request,
            full.data_request
        );
    }

    #[test]
    fn dirty_mesh_priority_uses_near_first_then_forward_within_radial_band() {
        let at = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [1.0, 0.0],
            forward_y: 0.0,
            radius: 16,
            view_distance: 320.0,
        };
        assert!(
            super::renderable_dirty_priority(at(-3, 0), view)
                < super::renderable_dirty_priority(at(7, 0), view)
        );
        assert!(
            super::renderable_dirty_priority(at(7, 0), view)
                < super::renderable_dirty_priority(at(0, 7), view)
        );
        // Compare across distance groups: far forward work cannot block
        // much closer peripheral work.
        assert!(
            super::renderable_dirty_priority(at(0, 5), view)
                < super::renderable_dirty_priority(at(15, 0), view)
        );
        let mut dirty = BTreeSet::from([at(-3, 0), at(0, 7), at(7, 0)]);
        let mut waiting = dirty.clone();
        let ready = super::take_renderable_dirty_meshes(&mut waiting, view, 3, |pos| {
            (pos != at(-3, 0)).then_some(true)
        });
        assert_eq!(ready, [at(7, 0), at(0, 7)]);
        assert_eq!(waiting, BTreeSet::from([at(-3, 0)]));
        let waves = super::take_renderable_dirty_meshes(&mut dirty, view, 2, |_| Some(true));
        assert_eq!(waves, [at(-3, 0), at(7, 0)]);
        assert_eq!(dirty, BTreeSet::from([at(0, 7)]));
    }

    #[test]
    fn changing_heading_reorders_only_unconsumed_ring_positions() {
        let mut cursor = super::ChunkCursor::default();
        // First chunk is always the origin. The next call begins ring 1.
        let origin = cursor
            .next(Dimension::Overworld, 0, 0, 3, [1.0, 0.0])
            .unwrap();
        assert_eq!((origin.x, origin.z), (0, 0));
        let first = cursor
            .next(Dimension::Overworld, 0, 0, 3, [1.0, 0.0])
            .unwrap();
        assert_eq!(first.x, 1);
        cursor.reprioritize_remaining([-1.0, 0.0]);
        let second = cursor
            .next(Dimension::Overworld, 0, 0, 3, [-1.0, 0.0])
            .unwrap();
        assert_eq!(second.x, -1);
        assert_ne!(first, second);
        let mut positions = BTreeSet::from([origin, first, second]);
        for _ in 0..6 {
            positions.insert(
                cursor
                    .next(Dimension::Overworld, 0, 0, 3, [-1.0, 0.0])
                    .unwrap(),
            );
        }
        assert_eq!(
            positions.len(),
            9,
            "heading change cannot duplicate ring positions"
        );
    }

    #[test]
    fn slow_uploads_admit_one_mesh_per_interleaved_wave() {
        assert_eq!(super::interleaved_mesh_wave_size(0, 0, 0), 4);
        assert_eq!(super::interleaved_mesh_wave_size(3, 5, 0), 2);
        assert_eq!(super::interleaved_mesh_wave_size(9, 6, 2), 1);
        assert_eq!(super::interleaved_mesh_wave_size(0, 0, 30), 1);
    }

    #[test]
    fn first_meshes_share_priority_across_read_batches_and_precede_seam_rebuilds() {
        let at = |x| ChunkPos { x, z: 0, dimension: Dimension::Overworld };
        let view = super::ViewState {
            generation: 2,
            dimension: Dimension::Overworld,
            camera: [8.0, 144.0, 8.0],
            forward_xz: [1.0, 0.0],
            forward_y: 0.0,
            radius: 32,
            view_distance: 512.0,
        };
        let mut queued = BTreeSet::from([at(0), at(3), at(6)]);
        let needs_first_mesh = |pos| Some(pos != at(0));
        assert_eq!(
            super::take_renderable_dirty_meshes(&mut queued, view, 1, needs_first_mesh),
            [at(3)],
        );
        queued.insert(at(4)); // Another read finishes after the camera update.
        assert_eq!(
            super::take_renderable_dirty_meshes(&mut queued, view, 2, needs_first_mesh),
            [at(4), at(0)],
        );
        assert_eq!(queued, BTreeSet::from([at(6)]));
    }

    #[test]
    fn first_mesh_at_camera_precedes_terrain_focus_after_moving() {
        let pos = |x, z| ChunkPos { x, z, dimension: Dimension::Overworld };
        let view = ViewState {
            generation: 2,
            dimension: Dimension::Overworld,
            camera: [104.0, 144.0, 8.0],
            forward_xz: [0.0, -0.8],
            forward_y: -0.6,
            radius: 32,
            view_distance: 512.0,
        };
        let (x, z) = view.terrain_focus().expect("camera points toward distant terrain");
        let focus = pos(x, z);
        let camera = pos(6, 0);
        let near = pos(6, 2);
        let prior_camera = pos(0, 0);
        let mut queued = BTreeSet::from([focus, near, camera, prior_camera]);
        assert_eq!(
            super::take_renderable_dirty_meshes(&mut queued, view, 4, |_| Some(true)),
            [camera, focus, near, prior_camera],
        );
    }

    #[test]
    fn boundary_pairs_are_order_independent_and_rearm_after_unload() {
        let chunk = |x| ChunkPos {
            x,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let (left, middle, right) = (chunk(0), chunk(1), chunk(2));
        let mut pairs = BTreeSet::new();
        assert!(super::record_boundary_pair(&mut pairs, left, middle));
        assert!(!super::record_boundary_pair(&mut pairs, middle, left));
        // A different neighbour of the already processed middle column is new.
        assert!(super::record_boundary_pair(&mut pairs, middle, right));
        assert_eq!(pairs.len(), 2);
        super::forget_boundary_pairs(&mut pairs, middle);
        assert!(pairs.is_empty());
        assert!(super::record_boundary_pair(&mut pairs, left, middle));
    }

    #[test]
    fn published_sections_reuse_exact_meshes_and_forget_deleted_sections() {
        use gpui_3d::{Material, Mesh, MeshPart, Vec2, Vec3, Vertex};
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let quad =
            [Vec3::ZERO, Vec3::X, Vec3::new(1.0, 0.0, 1.0), Vec3::Z].map(|position| Vertex {
                position,
                normal: Vec3::Y,
                uv: Vec2::ZERO,
                color: [1.0; 4],
            });
        let material = Arc::new(Material::new());
        let build = |section_y, vertices| {
            Arc::new(super::World3dChunkMesh {
                occluders: Arc::from([]),
                pos,
                section_y,
                origin: [0; 3],
                mesh: Arc::new(
                    Mesh::from_voxel_quads_without_raycast([vertices], [MeshPart::new(0, 6, 0)])
                        .unwrap(),
                ),
                materials: Arc::from([material.clone()]),
                textures: Arc::from([]),
                triangles: 2,
                faces: 1,
                missing_texture_faces: 0,
            })
        };
        let original = build(0, quad);
        let same = build(0, quad);
        let mut changed_quad = quad;
        changed_quad[0].position.y = 1.0;
        let changed = build(0, changed_quad);
        assert!(same_chunk_render_geometry(&original, &same));
        assert!(!same_chunk_render_geometry(&original, &changed));
        let mut changed_material = (*same).clone();
        changed_material.materials = Arc::from([Arc::new(Material::new())]);
        assert!(
            same_chunk_render_geometry(&original, &changed_material),
            "new MaterialId alone must not invalidate resident GPU geometry"
        );
        let mut truly_changed = Material::new();
        truly_changed.base_color = [0.25, 0.5, 0.75, 1.0];
        changed_material.materials = Arc::from([Arc::new(truly_changed)]);
        assert!(!same_chunk_render_geometry(&original, &changed_material));
        let mut changed_occlusion = (*same).clone();
        changed_occlusion.occluders = Arc::from([gpui_3d::Occluder {
            bounds: gpui_3d::Aabb::new(Vec3::ZERO, Vec3::new(1.0, 1.0, 1.0)).unwrap(),
            faces: 63,
        }]);
        assert!(!same_chunk_render_geometry(&original, &changed_occlusion));
        assert!(super::same_chunk_mesh_contents(
            &original,
            &changed_occlusion
        ));
        let mut update = Arc::new(changed_occlusion);
        assert!(super::reuse_section_gpu_mesh(&original, &mut update));
        assert!(Arc::ptr_eq(&update.mesh, &original.mesh));
        assert!(Arc::ptr_eq(&update.materials, &original.materials));
        assert_ne!(update.occluders, original.occluders);
        let other = build(1, quad);
        let mut published = std::collections::BTreeMap::from([
            ((pos, 0), Arc::downgrade(&original)),
            ((pos, 1), Arc::downgrade(&other)),
        ]);
        forget_published_sections(&mut published, pos, &[1]);
        assert!(!published.contains_key(&(pos, 0)));
        assert!(published.contains_key(&(pos, 1)));

        published.insert((pos, 0), Arc::downgrade(&original));
        let mut complete = Vec::new();
        let mut retained = Vec::new();
        assert_eq!(
            super::retain_deferred_sections(
                pos,
                &BTreeSet::from([(pos, 0), (pos, 2)]),
                &published,
                &mut complete,
                &mut retained,
            ),
            1,
        );
        assert_eq!(complete, [0]);
        assert!(Arc::ptr_eq(&retained[0], &original));
        forget_published_sections(&mut published, pos, &complete);
        assert!(published.contains_key(&(pos, 0)));
        assert!(!published.contains_key(&(pos, 1)));
    }

    #[test]
    fn neighbor_height_ranges_include_both_sides_of_band_boundaries() {
        assert_eq!(super::neighbor_affected_bands(63, 63), (0, 1));
        assert_eq!(super::neighbor_affected_bands(64, 64), (0, 1));
        assert_eq!(super::neighbor_affected_bands(-64, -64), (-2, -1));
        assert_eq!(super::neighbor_affected_bands(-1, -1), (-1, 0));
        assert_eq!(super::neighbor_affected_bands(0, 0), (-1, 0));
    }

    #[test]
    fn dirty_remesh_does_not_expand_to_unchanged_neighbors() {
        let pos = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let cached = BTreeSet::from([pos(0, 0), pos(1, 0), pos(0, 1), pos(1, 1)]);
        let changed = [pos(0, 0)];
        assert_eq!(
            mesh_target_positions(&changed, MeshTargetScope::ChangedOnly, |_, p| cached
                .contains(p)),
            BTreeSet::from(changed)
        );
        assert_eq!(
            mesh_target_positions(&changed, MeshTargetScope::WithNeighbors, |_, p| cached
                .contains(p)),
            cached
        );
    }

    #[test]
    fn remote_edit_requests_are_evicted_without_losing_nearby_priority() {
        let pos = |x, dimension| ChunkPos { x, z: 0, dimension };
        let nearby = pos(1, Dimension::Overworld);
        let mut urgent = BTreeSet::from([
            nearby,
            pos(2, Dimension::Overworld),
            pos(100, Dimension::Overworld),
            pos(0, Dimension::Nether),
        ]);
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [0.5, 96.0, 0.5],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 1,
            view_distance: 320.0,
        };
        super::retain_urgent_chunks(&mut urgent, view);
        assert_eq!(
            urgent,
            BTreeSet::from([nearby, pos(2, Dimension::Overworld)])
        );
        assert_eq!(
            super::take_visible_urgent_chunks(&mut urgent, view.dimension, 0, 0, 1, 16),
            [nearby]
        );
    }

    #[test]
    fn mesh_targets_show_new_camera_facing_chunks_before_neighbor_remeshes() {
        let at = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let loaded = HashSet::from([at(0, 2), at(0, -1)]);
        let mut targets = [at(1, 0), at(0, -1), at(0, 2)];
        targets.sort_by_key(|pos| mesh_target_priority(*pos, &loaded, (0, 0), [0.0, 1.0]));
        assert_eq!(targets, [at(0, 2), at(0, -1), at(1, 0)]);
    }

    #[test]
    fn db_reads_are_deferred_only_outside_the_near_and_forward_cones() {
        let pos = |z| ChunkPos {
            x: 0,
            z,
            dimension: Dimension::Overworld,
        };
        let mut view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 90.0, 8.0],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 32,
            view_distance: 528.0,
        };
        assert!(!super::lazy_mesh_column(pos(-2), view));
        assert!(!super::lazy_mesh_column(pos(12), view));
        assert!(super::lazy_mesh_column(pos(-12), view));
        view.forward_xz = [0.0, -1.0];
        assert!(!super::lazy_mesh_column(pos(-12), view));
        assert!(super::lazy_mesh_column(pos(12), view));
        view.forward_xz = [0.0, 0.0]; // Looking vertically, yaw proves nothing.
        assert!(!super::lazy_mesh_column(pos(-12), view));
    }

    #[test]
    fn rear_dirty_rebuilds_wait_for_camera_without_losing_dirty_state() {
        let pos = |z| ChunkPos {
            x: 0,
            z,
            dimension: Dimension::Overworld,
        };
        let mut dirty = BTreeSet::from([pos(-8), pos(-1), pos(2)]);
        let mut view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 10,
            view_distance: 320.0,
        };
        let visible = super::take_renderable_dirty_meshes(&mut dirty, view, 8, |_| Some(true));
        assert!(visible.contains(&pos(-1)) && visible.contains(&pos(2)));
        if std::env::var_os("BMCBL_WORLD3D_DISABLE_LAZY_MESH").is_none() {
            assert_eq!(dirty, BTreeSet::from([pos(-8)]));
        }
        view.forward_xz = [0.0, -1.0];
        assert!(
            super::renderable_dirty_meshes(&dirty, view).contains(&pos(-8)) || dirty.is_empty()
        );
    }

    #[test]
    fn bounded_nearest_queue_matches_full_sorted_visible_columns() {
        let dimension = Dimension::Overworld;
        let mut positions = BTreeSet::new();
        for x in -28..=28 {
            for z in -28..=28 {
                if (x * 17 + z * 13) % 7 != 0 {
                    positions.insert(ChunkPos { x, z, dimension });
                }
            }
        }
        let sorted = visible_dirty_meshes(&positions, dimension, 2, -3, 20);
        for limit in [0, 1, 3, 8, 32, 256, 2048] {
            let expected = &sorted[..limit.min(sorted.len())];
            let mut dirty = positions.clone();
            let actual = take_visible_dirty_meshes(&mut dirty, dimension, 2, -3, 20, limit);
            assert_eq!(actual, expected);
            assert!(actual.iter().all(|p| !dirty.contains(p)));

            let mut urgent = positions.clone();
            let selected = take_visible_urgent_chunks(&mut urgent, dimension, 2, -3, 20, limit);
            assert_eq!(selected, expected);
            assert!(selected.iter().all(|p| !urgent.contains(p)));
        }
    }

    #[test]
    fn deferred_mesh_candidates_do_not_enter_the_sorted_rebuild_queue() {
        let pos = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 12,
            view_distance: 320.0,
        };
        let dirty = BTreeSet::from([pos(0, -8), pos(0, -6), pos(0, 3), pos(0, 7)]);
        let candidates = super::renderable_dirty_meshes(&dirty, view);
        assert_eq!(candidates.first(), Some(&pos(0, 3)));
        assert!(candidates.contains(&pos(0, 7)));
        if std::env::var_os("BMCBL_WORLD3D_DISABLE_LAZY_MESH").is_none() {
            assert!(!candidates.contains(&pos(0, -8)));
            assert!(!candidates.contains(&pos(0, -6)));
        }
        // The dirty source set is retained until the camera turns around.
        assert_eq!(dirty.len(), 4);
    }

    #[test]
    fn lazy_mesh_only_defers_distant_rear_columns_and_recovers_on_turn() {
        let pos = |x, z| ChunkPos {
            x,
            z,
            dimension: Dimension::Overworld,
        };
        let ahead = pos(0, 7);
        let rear = pos(0, -7);
        let near = pos(0, -2);
        let mut view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [0.0, 1.0],
            forward_y: 0.0,
            radius: 8,
            view_distance: 320.0,
        };
        assert!(!super::lazy_mesh_column(ahead, view));
        assert!(!super::lazy_mesh_column(near, view));
        if std::env::var_os("BMCBL_WORLD3D_DISABLE_LAZY_MESH").is_none() {
            assert!(super::lazy_mesh_column(rear, view));
        }
        view.forward_xz = [0.0, -1.0];
        assert!(!super::lazy_mesh_column(rear, view));
        view.forward_xz = [0.0, 0.0];
        assert!(!super::lazy_mesh_column(rear, view));
        view.forward_xz = [0.0, 1.0];
        assert!(!super::lazy_mesh_column(pos(7, 0), view));
    }

    #[test]
    fn section_priority_favors_visible_height_before_distant_hidden_height() {
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 170.0, 8.0],
            forward_xz: [0.0, 0.0],
            forward_y: -1.0,
            radius: 8,
            view_distance: 320.0,
        };
        assert!(section_priority(pos, 1, view) < section_priority(pos, 4, view));
    }

    #[test]
    fn surface_lod_tracks_zoom_and_has_a_return_margin() {
        let mut view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 96.0, 8.0],
            forward_xz: [1.0, 0.0],
            forward_y: 0.0,
            radius: 64,
            view_distance: 1040.0,
        };
        let pos = ChunkPos {
            x: 20,
            z: 0,
            dimension: view.dimension,
        };
        assert!(coarse_lod_for_view(pos, view, 256, false));
        assert!(!coarse_lod_for_view(pos, view, 512, true));
        view.camera[0] += 16.;
        assert!(coarse_lod_for_view(pos, view, 256, true));
        assert!(!coarse_lod_for_view(pos, view, 256, false));
        view.camera[1] = 45.;
        assert!(!coarse_lod_for_view(pos, view, 128, true));
    }

    #[test]
    fn section_partition_preserves_faces_and_prioritizes_camera_height() {
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let view = super::ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8.0, 170.0, 8.0],
            forward_xz: [0.0, 0.0],
            forward_y: -1.0,
            radius: 8,
            view_distance: 320.0,
        };
        let face_at = |y: f64| bedrock_scene::stream::StreamFace {
            ambient_light: [1.0; 4],
            corners: [[0.0, y, 0.0]; 4],
            color: [1.0; 4],
            shade: 1.0,
            normal: [0, 1, 0],
            material: Arc::from("test"),
            uv: None,
            pass: bedrock_scene::stream::StreamPass::Opaque,
        };
        let sections = partition_section_faces(
            pos,
            vec![face_at(280.0), face_at(100.0), face_at(105.0)],
            view,
        );
        assert_eq!(sections.iter().map(|(y, _)| *y).collect::<Vec<_>>(), [1, 4]);
        assert_eq!(
            sections.iter().map(|(_, faces)| faces.len()).sum::<usize>(),
            3
        );
    }

    #[test]
    fn cube_and_detail_faces_do_not_share_sidedness() {
        use bedrock_scene::stream::StreamPass;
        for pass in [
            StreamPass::Opaque,
            StreamPass::Glass,
            StreamPass::DetailGlass,
        ] {
            assert!(!super::face_double_sided(pass));
        }
        for pass in [
            StreamPass::DetailOpaque,
            StreamPass::Water,
            StreamPass::Lava,
        ] {
            assert!(super::face_double_sided(pass));
        }
        let cube = super::MaterialSlotKey {
            water: false,
            glass: false,
            texture: None,
            normal: None,
            mer: None,
            alpha_mode: 0,
            double_sided: false,
            base_color_bits: [0; 3],
        };
        let detail = super::MaterialSlotKey {
            double_sided: true,
            ..cube
        };
        assert!(cube != detail);
        assert_eq!(HashSet::from([cube, detail]).len(), 2);
    }

    #[test]
    fn dry_plant_masks_are_tinted_by_their_biome_colour() {
        // `leaf_litter` ships as a pure grayscale mask (chroma 0 on every pixel), so the vertex
        // colour has to carry the dry-foliage biome tint; without it the layer rendered grey.
        assert!(super::material_uses_tint("minecraft_leaf_litter"));
        assert!(super::material_uses_tint("minecraft_leaf_litter__mat_default"));
        // `deadbush` and the dry grasses are already coloured art, so they must stay untinted.
        assert!(!super::material_uses_tint("minecraft_deadbush"));
        assert!(!super::material_uses_tint("minecraft_short_dry_grass"));
        assert!(!super::material_uses_tint("minecraft_tall_dry_grass"));
    }

    #[test]
    fn missing_textures_do_not_make_ordinary_blocks_translucent() {
        use super::TextureAlphaContent;
        use gpui_3d::AlphaMode;
        use bedrock_scene::stream::StreamPass;
        for pass in [
            StreamPass::Opaque,
            StreamPass::DetailOpaque,
            StreamPass::Lava,
        ] {
            assert_eq!(
                super::alpha_mode_for_pass(pass, TextureAlphaContent::Unknown),
                AlphaMode::Opaque
            );
            assert_eq!(
                super::alpha_mode_for_pass(pass, TextureAlphaContent::Opaque),
                AlphaMode::Opaque
            );
            assert_eq!(
                super::alpha_mode_for_pass(pass, TextureAlphaContent::Binary),
                AlphaMode::Mask
            );
            // Authored partial coverage (portal, slime) must remain blended.
            assert_eq!(
                super::alpha_mode_for_pass(pass, TextureAlphaContent::Partial),
                AlphaMode::Blend
            );
        }
        for pass in [
            StreamPass::Glass,
            StreamPass::DetailGlass,
            StreamPass::Water,
        ] {
            assert_eq!(
                super::alpha_mode_for_pass(pass, TextureAlphaContent::Unknown),
                AlphaMode::Blend
            );
        }
    }

    #[test]
    fn resolved_texture_path_is_reused_after_asset_eviction() {
        let mut cache = HashMap::new();
        let key = ("minecraft_stone".to_owned(), [0, 1, 0]);
        let mut resolutions = 0;
        let resolve = || {
            resolutions += 1;
            Some(ObjResolvedTexture {
                source_path: ResourceFile::file(PathBuf::from("stone.png")),
                relative_path: "stone.png".to_owned(),
                pack_root: PathBuf::new(),
            })
        };
        let first = cached_texture_source(&mut cache, &key, resolve).unwrap();
        let second = cached_texture_source(&mut cache, &key, || {
            resolutions += 1;
            None
        })
        .unwrap();
        assert_eq!(resolutions, 1);
        assert_eq!(first.relative_path, second.relative_path);
    }

    #[test]
    fn shutdown_releases_a_worker_blocked_by_pending_mesh_events() {
        let (commands, _command_rx) = channel();
        let (events, event_rx) = sync_channel(1);
        events
            .send(ChunkServiceEvent::Fatal {
                error: String::new(),
            })
            .unwrap();
        let (finished_tx, finished_rx) = channel();
        let worker = std::thread::spawn(move || {
            let result = events.send(ChunkServiceEvent::Fatal {
                error: String::new(),
            });
            let _ = finished_tx.send(result.is_err());
        });
        let mut handle = ChunkServiceHandle {
            commands,
            pending_views: Arc::new(Mutex::new(super::PendingViews::default())),
            events: Some(event_rx),
            thread: None,
        };
        handle.shutdown();
        assert_eq!(finished_rx.recv_timeout(Duration::from_secs(1)), Ok(true));
        worker.join().unwrap();
    }

    #[test]
    fn rapid_camera_updates_keep_only_the_latest_pending_view() {
        let (commands, command_rx) = channel();
        let handle = ChunkServiceHandle {
            commands,
            pending_views: Arc::new(Mutex::new(super::PendingViews::default())),
            events: None,
            thread: None,
        };
        for generation in 1..=100 {
            assert!(handle.send(super::ChunkServiceCommand::SetView {
                generation,
                dimension: Dimension::Overworld,
                detail_distance: i32::MAX,
                camera: [generation as f64, 96.0, 0.0],
                forward_xz: [0.0, -1.0],
                forward_y: 0.0,
                radius: 32,
                view_distance: 528.0,
            }));
        }
        assert!(matches!(
            command_rx.try_recv(),
            Ok(super::ChunkServiceCommand::ViewUpdated)
        ));
        assert!(command_rx.try_recv().is_err());
        let latest = handle.pending_views.lock().unwrap().views.pop_front();
        assert!(matches!(
            latest,
            Some(super::ChunkServiceCommand::SetView {
                generation: 100,
                camera: [100.0, 96.0, 0.0],
                ..
            })
        ));
    }

    #[test]
    fn edit_invalidation_keeps_views_on_both_sides_in_order() {
        let (commands, command_rx) = channel();
        let handle = ChunkServiceHandle {
            commands,
            pending_views: Arc::new(Mutex::new(super::PendingViews::default())),
            events: None,
            thread: None,
        };
        for generation in 1..=2 {
            if generation == 2 {
                assert!(handle.send(super::ChunkServiceCommand::Invalidate {
                    generation: 1,
                    chunks: Vec::new(),
                    extent: None,
                }));
            }
            assert!(handle.send(super::ChunkServiceCommand::SetView {
                generation,
                dimension: Dimension::Overworld,
                camera: [0.0, 96.0, 0.0],
                forward_xz: [0.0, -1.0],
                forward_y: 0.0,
                radius: 8,
                view_distance: 320.0,
                detail_distance: i32::MAX,
            }));
        }
        assert!(matches!(
            command_rx.try_recv(),
            Ok(super::ChunkServiceCommand::ViewUpdated)
        ));
        assert!(matches!(
            command_rx.try_recv(),
            Ok(super::ChunkServiceCommand::Invalidate { generation: 1, .. })
        ));
        assert!(matches!(
            command_rx.try_recv(),
            Ok(super::ChunkServiceCommand::ViewUpdated)
        ));
        let mut pending = handle.pending_views.lock().unwrap();
        for generation in 1..=2 {
            assert!(
                matches!(pending.views.pop_front(), Some(super::ChunkServiceCommand::SetView { generation: view_generation, .. }) if view_generation == generation)
            );
        }
        assert!(pending.views.is_empty());
    }

    #[test]
    fn evicted_neighbor_is_remeshed_when_it_enters_view() {
        let pos = ChunkPos {
            x: 10,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut dirty = BTreeSet::from([pos]);
        assert!(take_visible_dirty_meshes(&mut dirty, Dimension::Overworld, 0, 0, 8, 8).is_empty());
        assert!(dirty.contains(&pos));
        assert_eq!(
            take_visible_dirty_meshes(&mut dirty, Dimension::Overworld, 2, 0, 8, 8),
            vec![pos]
        );
        assert!(dirty.is_empty());
    }

    #[test]
    fn dirty_remesh_batch_keeps_farther_chunks_pending() {
        let at = |x| ChunkPos {
            x,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut dirty = BTreeSet::from([at(-7), at(1), at(3)]);
        assert_eq!(
            take_visible_dirty_meshes(&mut dirty, Dimension::Overworld, 0, 0, 8, 2),
            vec![at(1), at(3)]
        );
        assert_eq!(dirty, BTreeSet::from([at(-7)]));
    }

    #[test]
    fn dirty_order_snapshot_preserves_unprocessed_and_offscreen_work() {
        let at = |x| ChunkPos {
            x,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut dirty = BTreeSet::from([at(-7), at(1), at(3), at(20)]);
        let ordered = visible_dirty_meshes(&dirty, Dimension::Overworld, 0, 0, 8);
        assert_eq!(ordered, [at(1), at(3), at(-7)]);
        assert_eq!(dirty.len(), 4);
        for pos in &ordered[..2] {
            dirty.remove(pos);
        }
        assert_eq!(dirty, BTreeSet::from([at(-7), at(20)]));
    }

    #[test]
    #[ignore = "CPU dirty-queue timing; does not open a world or window"]
    fn profile_dirty_batch_order() {
        use std::time::Instant;
        let original = (-32..=32)
            .flat_map(|x| {
                (-32..=32).map(move |z| ChunkPos {
                    x,
                    z,
                    dimension: Dimension::Overworld,
                })
            })
            .collect::<BTreeSet<_>>();
        let mut repeated = original.clone();
        let start = Instant::now();
        let mut previous = Vec::new();
        while !repeated.is_empty() {
            previous.extend(take_visible_dirty_meshes(
                &mut repeated,
                Dimension::Overworld,
                0,
                0,
                32,
                8,
            ));
        }
        let repeated_time = start.elapsed();
        let mut pending = original.clone();
        let start = Instant::now();
        let ordered = visible_dirty_meshes(&pending, Dimension::Overworld, 0, 0, 32);
        for batch in ordered.chunks(8) {
            for pos in batch {
                pending.remove(pos);
            }
        }
        assert!(pending.is_empty());
        assert_eq!(ordered, previous);
        eprintln!(
            "dirty CPU chunks={} repeated_batch_sort_ms={:.2} single_sort_ms={:.2}",
            original.len(),
            repeated_time.as_secs_f64() * 1000.0,
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn edited_chunks_are_loaded_nearest_first_without_dropping_offscreen_edits() {
        let at = |x| ChunkPos {
            x,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut urgent = BTreeSet::from([at(6), at(2), at(1)]);
        assert_eq!(
            take_visible_urgent_chunks(&mut urgent, Dimension::Overworld, 0, 0, 4, 1),
            vec![at(1)]
        );
        assert_eq!(
            take_visible_urgent_chunks(&mut urgent, Dimension::Overworld, 0, 0, 4, 1),
            vec![at(2)]
        );
        assert!(urgent.contains(&at(6)));
    }

    #[test]
    fn view_loads_the_full_eight_chunk_radius() {
        let positions = desired_chunk_positions(Dimension::Overworld, 10, -10, 8);
        let contains = |dx, dz| {
            positions.contains(&ChunkPos {
                x: 10 + dx,
                z: -10 + dz,
                dimension: Dimension::Overworld,
            })
        };
        assert!(contains(0, 8));
        assert!(contains(0, -4));
        assert!(contains(0, -8));
        assert!(!contains(-8, -8));
        assert_eq!(positions.len(), 197);
        assert!(!contains(9, 0));
        assert!(contains(0, 0));
    }

    #[test]
    fn cache_margin_keeps_a_chunk_without_extending_the_render_radius() {
        let pos = ChunkPos {
            x: 9,
            z: 0,
            dimension: Dimension::Overworld,
        };
        assert!(inside_cache_hysteresis(pos, Dimension::Overworld, 0, 0, 8,));
        assert!(!inside_view(pos, Dimension::Overworld, 0, 0, 8));
    }

    #[test]
    fn small_radius_keeps_one_column_margin_without_doubling_cache_area() {
        let pos = ChunkPos {
            x: 6,
            z: 0,
            dimension: Dimension::Overworld,
        };
        assert!(!inside_cache_hysteresis(pos, Dimension::Overworld, 0, 0, 4));
        assert!(inside_cache_hysteresis(
            ChunkPos { x: 5, ..pos },
            Dimension::Overworld,
            0,
            0,
            4,
        ));
    }

    #[test]
    fn chunk_cursor_covers_each_circle_once_and_supports_256() {
        for radius in [4, 8, 12, 16, 24, 32, 256] {
            let mut cursor = ChunkCursor::default();
            let mut positions = std::collections::BTreeSet::new();
            while let Some(pos) = cursor.next(Dimension::Overworld, 10, -10, radius, [0.0, -1.0]) {
                assert!(positions.insert(pos), "duplicate chunk at radius {radius}");
                assert!(inside_view(pos, Dimension::Overworld, 10, -10, radius));
            }
            assert_eq!(
                positions.len(),
                super::super::chunk_range::column_count(radius)
            );
            assert_eq!(
                positions,
                desired_chunk_positions(Dimension::Overworld, 10, -10, radius)
            );
        }
    }

    #[test]
    fn chunk_cursor_shifts_only_unvisited_edges_even_during_reversal() {
        let view = ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [8., 96., 8.],
            forward_xz: [0., -1.],
            forward_y: 0.,
            radius: 64,
            view_distance: 1040.,
        };
        let disk = |(x, z)| {
            let mut c = ChunkCursor::default();
            std::iter::from_fn(|| c.next(view.dimension, x, z, view.radius, view.forward_xz))
                .collect::<BTreeSet<_>>()
        };
        let mut cursor = ChunkCursor::default();
        let mut center = (-16, -2);
        let mut seen = disk(center);
        while cursor.next(view.dimension, center.0, center.1, view.radius, view.forward_xz).is_some() {}
        for (i, next) in [(-15, -2), (-14, 0), (-16, -2), (-17, -3)].into_iter().enumerate() {
            cursor.shift(view, center, next);
            center = next;
            let current = disk(center);
            seen.retain(|p| current.contains(p));
            let expected: BTreeSet<_> = current.difference(&seen).copied().collect();
            if i == 0 {
                assert_eq!(expected.len(), 129);
            }
            assert_eq!(cursor.entering.len(), expected.len());
            assert_eq!(cursor.entering.iter().copied().collect::<BTreeSet<_>>(), expected);
            for _ in 0..if i == 3 { usize::MAX } else { 12 } {
                let Some(p) = cursor.next(view.dimension, next.0, next.1, view.radius, view.forward_xz) else { break };
                assert!(seen.insert(p));
            }
            if i == 3 {
                assert_eq!(seen, current);
            }
        }
    }

    #[test]
    fn chunk_cursor_loads_each_square_ring_before_the_next() {
        let mut cursor = ChunkCursor::default();
        let positions =
            std::iter::from_fn(|| cursor.next(Dimension::Overworld, 0, 0, 8, [0.0, -1.0]))
                .collect::<Vec<_>>();
        assert_eq!(positions[0].x, 0);
        assert_eq!(positions[0].z, 0);
        assert!(
            positions[..9]
                .iter()
                .all(|pos| pos.x.abs().max(pos.z.abs()) <= 1)
        );
        assert_eq!(positions.len(), 197);
    }

    #[test]
    fn chunk_cursor_prioritizes_camera_facing_side_within_a_ring() {
        let mut cursor = ChunkCursor::default();
        let positions =
            std::iter::from_fn(|| cursor.next(Dimension::Overworld, 0, 0, 1, [0.0, -1.0]))
                .collect::<Vec<_>>();
        assert_eq!(positions.len(), 5);
        assert_eq!(positions[0].x, 0);
        assert_eq!(positions[0].z, 0);
        assert_eq!(positions[1].z, -1);
        assert_eq!(positions[4].z, 1);
    }

    #[test]
    fn newly_loaded_neighbor_releases_an_older_interior_chunk() {
        let mut cached = desired_chunk_positions(Dimension::Overworld, 0, 0, 2);
        let last_loaded = ChunkPos {
            x: 2,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let center = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        cached.remove(&last_loaded);
        assert!(
            surrounded_chunk_candidates(&[last_loaded], |pos| cached.contains(&pos)).is_empty()
        );
        cached.insert(last_loaded);
        let eligible = surrounded_chunk_candidates(&[last_loaded], |pos| cached.contains(&pos));
        assert!(eligible.contains(&center));
        assert!(!eligible.contains(&ChunkPos { x: 1, ..center }));
    }

    #[test]
    fn block_texture_has_levels_for_distant_sampling() {
        let image = RgbaImage::from_fn(16, 16, |x, y| {
            if (x + y) % 2 == 0 {
                Rgba([255, 255, 255, 255])
            } else {
                Rgba([0, 0, 0, 255])
            }
        });
        let texture = mipmapped_texture(image).expect("valid mip chain");
        assert_eq!(texture.mip_level_count(), 5);
        assert_eq!(texture.mip_extent(4), Some((1, 1)));
        assert_eq!(texture.color_space(), TextureColorSpace::Linear);
        assert_eq!(texture.mip_pixels(4).map(|pixels| pixels[0]), Some(188));
    }

    #[test]
    fn transparent_mips_keep_opaque_edge_colors() {
        let image = RgbaImage::from_fn(2, 2, |x, _| {
            if x == 0 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        assert_eq!(
            downsample_texture(&image).get_pixel(0, 0).0,
            [255, 0, 0, 128]
        );
    }

    #[test]
    fn cached_chunk_survives_turn_and_two_chunks_of_travel() {
        let pos = ChunkPos {
            x: -10,
            z: 0,
            dimension: Dimension::Overworld,
        };
        assert!(inside_cache_hysteresis(pos, Dimension::Overworld, 0, 0, 8,));
        assert!(!inside_cache_hysteresis(pos, Dimension::Overworld, 1, 0, 8,));
    }

    #[test]
    fn section_assignment_uses_world_height_and_unique_mesh_ids() {
        let face = bedrock_scene::stream::StreamFace {
            ambient_light: [1.0; 4],
            corners: [
                [0.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
            ],
            color: [1.0; 4],
            shade: 1.0,
            normal: [0, 0, 1],
            material: Arc::from("test"),
            uv: None,
            pass: bedrock_scene::stream::StreamPass::Opaque,
        };
        assert_eq!(face_band_y(&face), -1);
        let mut face = face;
        for corner in &mut face.corners {
            corner[1] = 63.0;
        }
        assert_eq!(face_band_y(&face), 0);
        for corner in &mut face.corners {
            corner[1] = 64.0;
        }
        assert_eq!(face_band_y(&face), 1);
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        assert_ne!(
            chunk_mesh_id(pos, 0),
            chunk_mesh_id(ChunkPos { x: 1, ..pos }, 0)
        );
        assert_ne!(chunk_mesh_id(pos, 0), chunk_mesh_id(pos, 1));
    }

    #[test]
    fn face_material_names_share_one_allocation_per_chunk() {
        let face = bedrock_scene::stream::StreamFace {
            ambient_light: [1.0; 4],
            corners: [[0.0; 3]; 4],
            color: [1.0; 4],
            shade: 1.0,
            normal: [0, 1, 0],
            material: Arc::from("minecraft:stone"),
            uv: None,
            pass: bedrock_scene::stream::StreamPass::Opaque,
        };
        let mut faces = [face.clone(), face];
        faces[1].material = Arc::from("minecraft:stone");
        assert!(!Arc::ptr_eq(&faces[0].material, &faces[1].material));
        intern_face_materials(&mut faces);
        assert!(Arc::ptr_eq(&faces[0].material, &faces[1].material));
    }

    #[test]
    fn source_batch_deduplicates_equal_names_with_distinct_arcs_and_keeps_face_directions() {
        let face = bedrock_scene::stream::StreamFace {
            ambient_light: [1.0; 4],
            corners: [[0.0; 3]; 4],
            color: [1.0; 4],
            shade: 1.0,
            normal: [0, 1, 0],
            material: Arc::from("minecraft_stone"),
            uv: None,
            pass: bedrock_scene::stream::StreamPass::Opaque,
        };
        let mut other = face.clone();
        other.material = Arc::from("minecraft_stone");
        assert!(!Arc::ptr_eq(&face.material, &other.material));
        let mut side = other.clone();
        side.normal = [1, 0, 0];
        let mut cached = face.clone();
        cached.material = Arc::from("minecraft_cached");
        let cache =
            std::collections::HashMap::from([((cached.material.to_string(), cached.normal), None)]);
        let actual =
            super::unresolved_material_sources(&[face.clone(), face, other, side, cached], &cache);
        assert_eq!(
            actual,
            vec![
                ("minecraft_stone".to_owned(), [0, 1, 0]),
                ("minecraft_stone".to_owned(), [1, 0, 0])
            ]
        );
    }

    #[test]
    fn pre_tinted_face_keeps_vertex_color_neutral() {
        let face = bedrock_scene::stream::StreamFace {
            ambient_light: [1.0; 4],
            corners: [[0.0; 3]; 4],
            color: [0.5, 0.7, 0.3, 1.0],
            shade: 1.0,
            normal: [0, 0, 1],
            material: Arc::from("minecraft:grass"),
            uv: None,
            pass: bedrock_scene::stream::StreamPass::Opaque,
        };
        assert_eq!(
            face_vertex_color(
                &face,
                FaceColorOptions {
                    has_texture: true,
                    uses_tint: false,
                    alpha_content: super::TextureAlphaContent::Opaque,
                },
            ),
            [1.0; 4]
        );
        assert_eq!(
            face_vertex_color(
                &face,
                FaceColorOptions {
                    has_texture: true,
                    uses_tint: true,
                    alpha_content: super::TextureAlphaContent::Opaque,
                },
            ),
            face.color
        );
    }

    #[test]
    fn plant_materials_keep_vertex_tint_and_only_grass_block_sides_pre_tint() {
        assert!(is_full_grass_block_side_material("minecraft_grass_side"));
        assert!(is_full_grass_block_side_material(
            "minecraft_grass_block_side"
        ));
        assert!(!is_full_grass_block_side_material(
            "minecraft_tallgrass__mat_down"
        ));
        assert!(!is_full_grass_block_side_material(
            "minecraft_tall_grass__mat_up"
        ));
        assert!(!is_full_grass_block_side_material(
            "minecraft_seagrass__mat_down"
        ));
        assert_eq!(
            grass_block_side_texture_keys("minecraft_grass_side"),
            Some(("dirt", "grass_side"))
        );
        assert_eq!(
            grass_block_side_texture_keys("minecraft_grass_block_side"),
            Some(("dirt", "grass_side"))
        );
        assert_eq!(
            grass_block_side_texture_keys("minecraft_tallgrass__mat_down"),
            None
        );
        assert_eq!(
            grass_block_side_texture_keys("minecraft_grass_side_snowed"),
            None
        );
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{
        ChunkServiceConfig, ChunkServiceEvent, MaterialSlotKey, MeshTargetScope, ViewState, Worker,
        desired_chunk_positions,
    };
    use bedrock_world::{ChunkPos, Dimension};
    use bedrock_world::world::{OpenOptions, World};
    use std::collections::{BTreeSet, HashMap};
    use std::path::PathBuf;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn discarding_full_blocks_keeps_the_existing_neighbor_halo_arc() {
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let mut blocks =
            bedrock_scene::chunk::ChunkBlocks::test_cubes(&[[15, 64, 15]]);
        let boundary = std::sync::Arc::new(blocks.boundary_snapshot());
        let mut cached = super::CachedChunk {
            bytes: blocks.estimated_cpu_bytes(),
            blocks: Some(blocks),
            boundary: Some(boundary.clone()),
            frame_displays: Vec::new(),
            probe: std::sync::Arc::new(super::World3dChunkProbe {
                pos,
                min_y: 0,
                subchunks: Default::default(),
                visibility: Default::default(),
                state_version: None,
                storage_bytes: 0,
            }),
            version: bedrock_world::ChunkVersion::New,
            state_version: None,
            faces: 1,
            unexpanded_bands: BTreeSet::new(),
        };
        let extra_bytes = boundary.estimated_cpu_bytes();
        assert!(cached.estimated_cpu_bytes() >= cached.bytes + extra_bytes);
        cached.discard_blocks();
        assert!(cached.blocks.is_none());
        assert!(std::sync::Arc::ptr_eq(
            cached.boundary.as_ref().unwrap(),
            &boundary
        ));
        assert_eq!(cached.bytes, extra_bytes);
    }

    #[test]
    fn discarded_render_blocks_do_not_hide_resident_probe_bytes() {
        let pos = ChunkPos {
            x: 0,
            z: 0,
            dimension: Dimension::Overworld,
        };
        let blocks = bedrock_scene::chunk::ChunkBlocks::test_cubes(&[[0, 1, 0]]);
        let mut chunk = super::CachedChunk {
            bytes: blocks.estimated_cpu_bytes(),
            blocks: Some(blocks),
            boundary: None,
            frame_displays: Vec::new(),
            probe: std::sync::Arc::new(super::World3dChunkProbe {
                pos,
                min_y: 0,
                subchunks: Default::default(),
                visibility: Default::default(),
                state_version: None,
                storage_bytes: 8192,
            }),
            version: bedrock_world::ChunkVersion::New,
            state_version: None,
            faces: 0,
            unexpanded_bands: BTreeSet::new(),
        };
        let metadata_bytes = chunk.estimated_cpu_bytes() - chunk.bytes;
        chunk.discard_blocks();
        assert!(chunk.blocks.is_none());
        assert_eq!(chunk.estimated_cpu_bytes() - chunk.bytes, metadata_bytes);
        assert!(metadata_bytes >= 8192);
    }

    #[test]
    #[ignore = "requires BMCBL_WORLD3D_TEST_WORLD and BMCBL_WORLD3D_TEST_VERSION"]
    fn neighbor_load_reuses_unaffected_height_band() {
        let world_path = PathBuf::from(std::env::var_os("BMCBL_WORLD3D_TEST_WORLD").unwrap());
        let version_path = PathBuf::from(std::env::var_os("BMCBL_WORLD3D_TEST_VERSION").unwrap());
        let world = World::open(
            &world_path,
            OpenOptions {
                read_only: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let config = ChunkServiceConfig {
            world_path,
            world_name: "band-test".to_string(),
            dimension: Dimension::Overworld,
            package_roots: vec![version_path],
            view_radius: 2,
        };
        let mut worker = Worker::new(&config, world);
        worker.view = ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [-216.0, 96.0, 344.0],
            forward_xz: [0.0, -1.0],
            forward_y: 0.0,
            radius: 2,
            view_distance: 64.0,
        };
        let center = ChunkPos {
            x: -14,
            z: 21,
            dimension: Dimension::Overworld,
        };
        let east = ChunkPos {
            x: center.x + 1,
            ..center
        };
        let mut columns = worker
            .load_batch(&[center, east])
            .chunks
            .into_iter()
            .map(|(pos, chunk)| (pos, chunk.unwrap().unwrap()))
            .collect::<HashMap<_, _>>();
        let mut target = columns.remove(&center).unwrap();
        target.blocks = Some(bedrock_scene::chunk::ChunkBlocks::test_cubes(
            &[
                [center.x * 16 + 15, 8, center.z * 16 + 8],
                [center.x * 16 + 15, 136, center.z * 16 + 8],
            ],
        ));
        target.frame_displays.clear();
        worker.cache.insert(center, target);
        let (events, rx) = sync_channel(4096);
        worker.mesh_targets(&events, &[center], MeshTargetScope::ChangedOnly);
        let mut retained = rx
            .try_iter()
            .filter_map(|event| match event {
                ChunkServiceEvent::Chunk(payload) => Some(payload.mesh),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(
            retained
                .iter()
                .any(|mesh| mesh.pos == center && mesh.section_y == 0)
        );
        assert!(
            retained
                .iter()
                .any(|mesh| mesh.pos == center && mesh.section_y == 2)
        );
        let original_low = retained
            .iter()
            .find(|mesh| mesh.pos == center && mesh.section_y == 0)
            .unwrap()
            .clone();
        let mut new_neighbor = columns.remove(&east).unwrap();
        new_neighbor.blocks = Some(bedrock_scene::chunk::ChunkBlocks::test_cubes(
            &[[east.x * 16, 136, east.z * 16 + 8]],
        ));
        new_neighbor.frame_displays.clear();
        worker.cache.insert(east, new_neighbor);
        worker.mesh_targets(&events, &[east], MeshTargetScope::WithNeighbors);
        let mut target_sections = Vec::new();
        let mut target_retained = Vec::new();
        for event in rx.try_iter() {
            match event {
                ChunkServiceEvent::Chunk(payload) => {
                    assert!(!(payload.mesh.pos == center && payload.mesh.section_y == 0));
                    retained.push(payload.mesh);
                }
                ChunkServiceEvent::Completed(completions) => {
                    for completion in completions {
                        if completion.pos == center {
                            target_sections = completion.sections;
                            target_retained = completion.retained_meshes;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(target_sections.contains(&0) && target_sections.contains(&2));
        assert_eq!(
            worker.cache[&center].faces,
            worker
                .published_sections
                .range((center, i32::MIN)..=(center, i32::MAX))
                .filter_map(|(_, mesh)| mesh.upgrade())
                .map(|mesh| mesh.faces)
                .sum::<usize>(),
            "the cached face count must include retained bands"
        );
        assert!(
            target_retained
                .iter()
                .any(|mesh| std::sync::Arc::ptr_eq(mesh, &original_low))
        );
        assert!(std::sync::Arc::ptr_eq(
            &worker.published_sections[&(center, 0)].upgrade().unwrap(),
            &original_low
        ));
        worker.mesh_targets(&events, &[center], MeshTargetScope::ChangedOnly);
        assert!(rx.try_iter().all(|event| !matches!(event, ChunkServiceEvent::Chunk(payload) if payload.mesh.pos == center)), "incremental and full rebuild must match");
        // Removing an old boundary block must not use the new empty height range.
        worker.invalidate(&[east]);
        let mut removed = worker
            .load_batch(&[east])
            .chunks
            .pop()
            .unwrap()
            .1
            .unwrap()
            .unwrap();
        removed.blocks = Some(bedrock_scene::chunk::ChunkBlocks::test_cubes(
            &[],
        ));
        removed.frame_displays.clear();
        worker.cache.insert(east, removed);
        worker.mesh_targets(&events, &[east], MeshTargetScope::WithNeighbors);
        assert!(rx.try_iter().any(|event| matches!(event, ChunkServiceEvent::Chunk(payload)
            if payload.mesh.pos == center && payload.mesh.section_y == 2 && payload.mesh.faces == 6)),
            "removing a boundary cube must restore the neighboring face");
        drop(retained);
    }

    #[test]
    #[ignore = "requires BMCBL_WORLD3D_TEST_WORLD and BMCBL_WORLD3D_TEST_VERSION"]
    fn interior_chunk_releases_decoded_blocks_and_reloads_for_remesh() {
        let world_path = PathBuf::from(std::env::var_os("BMCBL_WORLD3D_TEST_WORLD").unwrap());
        let version_path = PathBuf::from(std::env::var_os("BMCBL_WORLD3D_TEST_VERSION").unwrap());
        let world = World::open(
            &world_path,
            OpenOptions {
                read_only: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let config = ChunkServiceConfig {
            world_path,
            world_name: "cache-test".to_string(),
            dimension: Dimension::Overworld,
            package_roots: vec![version_path],
            view_radius: 2,
        };
        let mut worker = Worker::new(&config, world);
        worker.view = ViewState {
            generation: 1,
            dimension: Dimension::Overworld,
            camera: [-216.0, 96.0, 344.0],
            forward_xz: [0.0, -1.0],
            forward_y: 0.0,
            radius: 2,
            view_distance: 64.0,
        };
        let center = ChunkPos {
            x: -14,
            z: 21,
            dimension: Dimension::Overworld,
        };
        let positions = desired_chunk_positions(Dimension::Overworld, center.x, center.z, 2)
            .into_iter()
            .collect::<Vec<_>>();
        for (pos, chunk) in worker.load_batch(&positions).chunks {
            worker.cache.insert(pos, chunk.unwrap().unwrap());
        }
        let (events, rx) = sync_channel(4096);
        worker.mesh_targets(&events, &positions, MeshTargetScope::WithNeighbors);
        assert!(worker.cache.get(&center).unwrap().blocks.is_none());
        let mut material_ids = HashMap::new();
        let mut reused = 0;
        let mut retained_meshes = Vec::new();
        for event in rx.try_iter() {
            let ChunkServiceEvent::Chunk(payload) = event else {
                continue;
            };
            for material in payload.mesh.materials.iter() {
                let key = MaterialSlotKey {
                    water: material.surface == gpui_3d::SurfaceKind::Water,
                    glass: material.surface == gpui_3d::SurfaceKind::Glass,
                    texture: material.albedo_texture,
                    normal: material.normal_texture,
                    mer: material.metallic_roughness_texture,
                    alpha_mode: material.alpha_mode as u8,
                    double_sided: material.double_sided,
                    base_color_bits: [
                        material.base_color[0],
                        material.base_color[1],
                        material.base_color[2],
                    ]
                    .map(f32::to_bits),
                };
                if let Some(previous) = material_ids.insert(key, material.id()) {
                    assert_eq!(previous, material.id());
                    reused += 1;
                }
            }
            retained_meshes.push(payload.mesh);
        }
        assert!(reused > 0);
        worker.mesh_targets(&events, &[center], MeshTargetScope::ChangedOnly);
        assert!(worker.cache.get(&center).unwrap().blocks.is_none());
        assert!(
            worker.last_reused_sections > 0,
            "unchanged sections should keep their published mesh"
        );
        assert!(
            rx.try_iter()
                .all(|event| !matches!(event, ChunkServiceEvent::Chunk(_)))
        );
        let east = ChunkPos {
            x: center.x + 1,
            ..center
        };
        // Both target columns have discarded their block records, so this remesh
        // exercises one batch rehydration while retaining neighboring summaries.
        worker.cache.get_mut(&east).unwrap().discard_blocks();
        assert!(worker.cache.get(&east).unwrap().blocks.is_none());
        let west = ChunkPos {
            x: center.x - 1,
            ..center
        };
        worker.cache.get_mut(&west).unwrap().discard_blocks();
        worker.mesh_targets(&events, &[center, east], MeshTargetScope::ChangedOnly);
        assert!(
            worker.last_boundary_hits > 0,
            "an input-only neighbor should use its compact summary"
        );
        assert!(worker.last_reused_sections > 0);
        assert!(
            rx.try_iter()
                .all(|event| !matches!(event, ChunkServiceEvent::Chunk(_)))
        );
        // A known-missing position is a negative cache hit, but an explicit edit
        // invalidation must allow that same coordinate to be read again.
        worker.cache.remove(&center);
        worker.missing.insert(center);
        assert!(worker.ensure_cached(center).unwrap().is_none());
        worker.invalidate(&[center]);
        assert!(worker.ensure_cached(center).unwrap().is_some());
        worker.cache.remove(&center);
        worker.failed_positions.insert(center);
        worker.urgent_chunks.insert(center);
        assert!(!worker.next_batch(center.x, center.z).contains(&center));
        worker.invalidate(&[center]);
        assert!(worker.next_batch(center.x, center.z).contains(&center));
        drop(retained_meshes);
    }
}

struct CachedChunk {
    blocks: Option<bedrock_scene::chunk::ChunkBlocks>,
    boundary: Option<Arc<bedrock_scene::chunk::ChunkBoundary>>,
    frame_displays: Vec<FrameDisplay>,
    probe: Arc<World3dChunkProbe>,
    bytes: usize,
    version: ChunkVersion,
    state_version: Option<i32>,
    faces: usize,
    // Fully decoded in the Probe, but intentionally omitted from model
    // collection. Promotion and neighbor seam requests must rehydrate them.
    unexpanded_bands: BTreeSet<i32>,
}

impl CachedChunk {
    fn complete_plain_cubes(&self) -> bool {
        self.frame_displays.is_empty() && self.unexpanded_bands.is_empty() &&
            self.blocks.as_ref().map_or_else(
                || self.boundary.as_ref().is_some_and(|halo| halo.plain_opaque),
                |blocks| blocks.is_plain_opaque())
    }

    fn estimated_cpu_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.bytes)
            .saturating_add(if self.blocks.is_some() {
                self.boundary
                    .as_ref()
                    .map_or(0, |halo| halo.estimated_cpu_bytes())
            } else {
                0
            })
            .saturating_add(self.probe.storage_bytes)
            .saturating_add(self.unexpanded_bands.len() * std::mem::size_of::<i32>())
            .saturating_add(self.frame_displays.capacity() * std::mem::size_of::<FrameDisplay>())
            .saturating_add(
                self.frame_displays
                    .iter()
                    .map(FrameDisplay::estimated_heap_bytes)
                    .sum::<usize>(),
            )
    }

    fn discard_blocks(&mut self) {
        if let Some(mut blocks) = self.blocks.take() {
            // Neighbor-only meshing may have already extracted the same
            // immutable occupancy halo. Keep its Arc rather than decoding
            // all block classes and rebuilding boundary maps a second time.
            let boundary = self
                .boundary
                .take()
                .unwrap_or_else(|| Arc::new(blocks.boundary_snapshot()));
            self.bytes = boundary.estimated_cpu_bytes();
            self.boundary = Some(boundary);
        }
    }
}

#[derive(Clone, Copy)]
struct MaterialSlotKey {
    water: bool,
    glass: bool,
    texture: Option<gpui_3d::TextureAssetId>,
    normal: Option<gpui_3d::TextureAssetId>,
    mer: Option<gpui_3d::TextureAssetId>,
    alpha_mode: u8,
    double_sided: bool,
    base_color_bits: [u32; 3],
}

impl std::hash::Hash for MaterialSlotKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.water.hash(state);
        self.glass.hash(state);
        self.texture.hash(state);
        self.normal.hash(state);
        self.mer.hash(state);
        self.alpha_mode.hash(state);
        self.double_sided.hash(state);
        for bits in self.base_color_bits {
            bits.hash(state);
        }
    }
}

impl PartialEq for MaterialSlotKey {
    fn eq(&self, other: &Self) -> bool {
        self.water == other.water
            && self.glass == other.glass
            && self.texture == other.texture
            && self.normal == other.normal
            && self.mer == other.mer
            && self.alpha_mode == other.alpha_mode
            && self.double_sided == other.double_sided
            && self.base_color_bits == other.base_color_bits
    }
}

impl Eq for MaterialSlotKey {}

struct FaceBucket {
    faces: Vec<(usize, [f32; 4])>,
}

impl FaceBucket {
    fn new() -> Self {
        Self { faces: Vec::new() }
    }
}

pub(super) fn trace_timings() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var_os("BMCBL_WORLD3D_TRACE_TIMINGS").is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

fn trace_verbose() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var_os("BMCBL_WORLD3D_TRACE_VERBOSE").is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

fn unresolved_material_sources(
    faces: &[bedrock_scene::stream::StreamFace],
    cache: &HashMap<(String, [i32; 3]), Option<ObjResolvedTexture>>,
) -> Vec<(String, [i32; 3])> {
    let mut seen = FxHashSet::default();
    let mut seen_names = FxHashSet::default();
    let mut unresolved = Vec::new();
    let mut previous = None;
    for face in faces {
        // Greedy meshing often emits contiguous faces with the same material.
        // The pointer is valid for the lifetime of the input face slice.
        let identity = (face.material.as_ptr() as usize, face.normal);
        if previous == Some(identity) {
            continue;
        }
        previous = Some(identity);
        if !seen.insert(identity) {
            continue;
        }
        let material = face.material.as_ref();
        if material.starts_with(MAP_MATERIAL_PREFIX) || !seen_names.insert((material, face.normal))
        {
            continue;
        }
        let key = (material.to_owned(), face.normal);
        if !cache.contains_key(&key) {
            unresolved.push(key);
        }
    }
    unresolved
}

fn cached_texture_source(
    cache: &mut HashMap<(String, [i32; 3]), Option<ObjResolvedTexture>>,
    key: &(String, [i32; 3]),
    resolve: impl FnOnce() -> Option<ObjResolvedTexture>,
) -> Option<ObjResolvedTexture> {
    if let Some(cached) = cache.get(key) {
        return cached.clone();
    }
    let resolved = resolve();
    cache.insert(key.clone(), resolved.clone());
    resolved
}

fn resolve_material_source(
    resolver: &ObjTextureResolver,
    material: &str,
    normal: [i32; 3],
) -> Option<ObjResolvedTexture> {
    let started = trace_timings().then(Instant::now);
    let resolved = if let Some(item) = material.strip_prefix(ITEM_MATERIAL_PREFIX) {
        resolver.item_texture(item).or_else(|| {
            let block = item.strip_prefix("minecraft:").unwrap_or(item);
            resolver.texture_for(&format!("minecraft_{block}_side"), normal)
        })
    } else {
        resolver.texture_for(material, normal)
    };
    if let Some(started) = started {
        let elapsed = started.elapsed();
        if elapsed >= Duration::from_millis(50) {
            eprintln!(
                "world3d material_source material={material} normal={normal:?} ms={}",
                elapsed.as_millis(),
            );
        }
    }
    resolved
}

pub(super) fn trace_timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

struct LoadedChunkBatch {
    chunks: Vec<(ChunkPos, Result<Option<CachedChunk>, String>)>,
    preflight_masks: HashMap<ChunkPos, BTreeMap<i8, [u64; 64]>>,
    stats: ChunkLoadStats,
    query_time: Duration,
    collect_time: Duration,
}

/// Metadata-only rear batches need a full indexed Probe for eventual portal
/// and light decisions, but never consume biome shading or block-entity NBT.
/// Keep foreground/mixed batches unchanged to preserve cross-column biome
/// blends; no additional DB query or worker thread is introduced.
fn request_for_stream_batch(
    mut options: ChunkLoadOptions,
    positions: &[ChunkPos],
    view: Option<ViewState>,
) -> ChunkLoadOptions {
    if view.is_some_and(|view| {
        !positions.is_empty() && positions.iter().all(|pos| lazy_mesh_column(*pos, view))
    }) {
        options.data_request = ChunkDataRequest::new().full_3d_indices();
    }
    options
}

type BiomeBorders = Arc<Mutex<FxHashMap<ChunkPos, bedrock_scene::biome::BiomeBorder>>>;

fn blend_biomes(
    world: &World,
    chunks: &[ChunkData],
    cache: &BiomeBorders,
    cancel: Option<CancelFlag>,
) -> Result<bedrock_scene::biome::BiomeBlendField, String> {
    use bedrock_scene::biome::{BiomeBlendField, BiomeBorder};
    let own: FxHashSet<_> = chunks.iter().map(|chunk| chunk.pos).collect();
    let mut halo = FxHashSet::default();
    for data in chunks.iter().filter(|chunk| chunk.is_loaded) {
        for (dx, dz) in CHUNK_NEIGHBOR_OFFSETS {
            let pos = ChunkPos {
                x: data.pos.x + dx,
                z: data.pos.z + dz,
                ..data.pos
            };
            if !own.contains(&pos) {
                halo.insert(pos);
            }
        }
    }
    let mut borders = Vec::with_capacity(halo.len());
    {
        let cache = cache.lock().expect("biome border cache");
        halo.retain(|pos| {
            if let Some(edge) = cache.get(pos) {
                borders.push((*pos, edge.clone()));
                false
            } else {
                true
            }
        });
    }
    // No subchunk keys, block entities, lighting or models for the halo.
    // The lock is never held over storage reads or palette work.
    if !halo.is_empty() {
        let options = ChunkLoadOptions {
            data_request: ChunkDataRequest::new().biome(BiomeDataRequirement::All),
            threading: WorldThreadingOptions::Single,
            cancel,
            ..Default::default()
        };
        let data = world
            .load_render_chunks(halo, options)
            .map_err(|err| format!("读取邻接群系失败：{err}"))?;
        let fresh = borders.len();
        borders.extend(data.iter().map(|c| (c.pos, BiomeBorder::from_chunk(c))));
        let mut cache = cache.lock().expect("biome border cache");
        cache.extend(borders[fresh..].iter().cloned());
    }
    Ok(BiomeBlendField::with_borders(chunks, borders))
}

fn load_batch_from_world(
    borders: &BiomeBorders,
    world: &World,
    models: &bedrock_block_model::BlockModelRepository,
    positions: &[ChunkPos],
    options: ChunkLoadOptions,
    lazy_view: Option<ViewState>,
    cached_probes: Option<BTreeMap<ChunkPos, Arc<World3dChunkProbe>>>,
    predecoded: BTreeMap<ChunkPos, ReadSubchunks>,
    sections: &BTreeMap<ChunkPos, Vec<i8>>,
) -> LoadedChunkBatch {
    if positions.is_empty() {
        return LoadedChunkBatch {
            chunks: Vec::new(),
            preflight_masks: HashMap::new(),
            stats: ChunkLoadStats::default(),
            query_time: Duration::ZERO,
            collect_time: Duration::ZERO,
        };
    }
    let started = Instant::now();
    let options = request_for_stream_batch(options, positions, lazy_view);
    let cancel = options.cancel.clone();
    let (chunks, stats) =
        match world.load_render_chunk_sections(positions.iter().copied(), options, predecoded, sections) {
            Ok(result) => result,
            Err(error) => {
                let message = format!("批量读取区块失败：{error}");
                return LoadedChunkBatch {
                    chunks: positions
                        .iter()
                        .map(|pos| (*pos, Err(message.clone())))
                        .collect(),
                    preflight_masks: HashMap::new(),
                    stats: ChunkLoadStats::default(),
                    query_time: started.elapsed(),
                    collect_time: Duration::ZERO,
                };
            }
        };
    let query_time = started.elapsed();
    let trace = trace_verbose();
    let premesh_started = Instant::now();
    let mut preflight_masks = HashMap::<ChunkPos, BTreeMap<i8, [u64; 64]>>::new();
    let mut lazy_visibility = vec![None; chunks.len()];
    let candidates = lazy_view
        .map(|_| {
            chunks
                .iter()
                .filter(|data| data.is_loaded)
                .flat_map(|data| {
                    data.subchunks
                        .keys()
                        .map(move |&y| (data.pos, i32::from(y).div_euclid(4)))
                })
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    // The first pass only decodes packed block palettes. Its conservative
    // connectivity graph can suppress underground model expansion before the
    // expensive per-state/captured-model and texture stages begin.
    let mut hidden_before_models = if let Some(view) = lazy_view
        && !portal_culling_disabled()
    {
        let mut probes = cached_probes.unwrap_or_default();
        // Column masks are independent. Join before walking portals so a worker
        // never observes a partially built neighborhood or mutates the probe cache.
        let preflight = |data: &ChunkData| {
            if !data.is_loaded || cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                return None;
            }
            let masks = premesh_visibility_masks(data);
            let visibility = probe_visibility(masks.iter().map(|(&y, &mask)| (y, mask)));
            let probe = Arc::new(World3dChunkProbe {
                pos: data.pos,
                min_y: data.pos.y_range(data.version).0,
                subchunks: BTreeMap::new(),
                visibility,
                state_version: None,
                storage_bytes: 0,
            });
            Some((probe, masks))
        };
        let workers = rayon::current_num_threads().min(4);
        let prepared = if chunks.len() < 2 || workers == 1 {
            chunks.iter().filter_map(preflight).collect::<Vec<_>>()
        } else {
            chunks
                .par_iter()
                .with_min_len(chunks.len().div_ceil(workers))
                .filter_map(preflight)
                .collect()
        };
        for (probe, masks) in prepared {
            preflight_masks.insert(probe.pos, masks);
            probes.insert(probe.pos, probe);
        }
        let hidden = super::visibility::hidden_render_band_keys(
            &probes,
            &candidates,
            view.dimension,
            view.camera.map(|coordinate| coordinate.floor() as i32),
            view.radius,
        );
        for (data, visibility) in chunks.iter().zip(&mut lazy_visibility) {
            if data.is_loaded
                && lazy_mesh_column(data.pos, view)
                && let Some(probe) = probes.remove(&data.pos).and_then(Arc::into_inner)
            {
                *visibility = Some(probe.visibility);
            }
        }
        hidden
    } else {
        BTreeSet::new()
    };
    if let Some(view) = lazy_view {
        // Camera Section rejection is independent of cave connectivity:
        // discard distant off-screen models even for open sky and water.
        hidden_before_models.extend(frustum_hidden_bands(&candidates, view));
    }
    if trace && !hidden_before_models.is_empty() {
        eprintln!(
            "world3d premesh_skip ts={} columns={} hidden_bands={} preflight_ms={:.2}",
            trace_timestamp_ms(),
            positions.len(),
            hidden_before_models.len(),
            premesh_started.elapsed().as_secs_f64() * 1000.0,
        );
    }
    // Bedrock fades grass/foliage colors over the block and its eight neighbors. Build the
    // blended column tints once per batch so parallel chunk collection only reads them.
    let need_mesh_data = chunks.iter().any(|data| {
        data.is_loaded
            && !lazy_view.is_some_and(|view| lazy_mesh_column(data.pos, view))
            && data
                .subchunks
                .keys()
                .any(|&y| !hidden_before_models.contains(&(data.pos, i32::from(y).div_euclid(4))))
    });
    // A batch containing only deferred rear columns never touches expensive
    // biome/model collection. When any foreground column is present, keep
    // its original neighbor biomes for exact tinting at chunk boundaries.
    let biome_blend = need_mesh_data
        .then(|| blend_biomes(world, &chunks, borders, cancel.clone()))
        .transpose();
    let collect_started = Instant::now();
    let processed = chunks
        .into_par_iter()
        .zip(lazy_visibility)
        .map(|(data, visibility)| {
            let pos = data.pos;
            if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                return (pos, Err("区块预读已取消".to_string()));
            }
            (
                pos,
                if lazy_view.is_some_and(|view| lazy_mesh_column(pos, view)) {
                    collect_lazy_probe_chunk(data, visibility, preflight_masks.get(&pos))
                } else {
                    let hidden = hidden_before_models
                        .range((pos, i32::MIN)..=(pos, i32::MAX))
                        .map(|&(_, band)| band)
                        .collect::<BTreeSet<_>>();
                    collect_cached_chunk(
                        data,
                        models,
                        trace,
                        match &biome_blend {
                            Ok(field) => field.as_ref(),
                            Err(error) => return (pos, Err(error.clone())),
                        },
                        &hidden,
                        preflight_masks.get(&pos),
                    )
                },
            )
        })
        .collect::<Vec<_>>();
    let collect_time = collect_started.elapsed();
    if trace_verbose() {
        eprintln!(
            "world3d worker: load_batch {} chunks in {}ms",
            positions.len(),
            started.elapsed().as_millis()
        );
    }
    LoadedChunkBatch {
        chunks: processed,
        preflight_masks,
        stats,
        query_time,
        collect_time,
    }
}

struct Worker {
    biome_borders: BiomeBorders,
    lighting: super::rendering::LightingMode,
    world: Arc<World>,
    resolver: Arc<ObjTextureResolver>,
    models: Arc<bedrock_block_model::BlockModelRepository>,
    probe_stash: HashMap<
        ChunkPos,
        (
            Arc<World3dChunkProbe>,
            ChunkVersion,
            Option<i32>,
            usize,
            Vec<FrameDisplay>,
            BTreeSet<i32>,
        ),
    >,
    view: ViewState,
    cursor: ChunkCursor,
    focus_cursor: Option<((i32, i32), ChunkCursor)>,
    idle_reads: IdleChunkReads,
    cache: BTreeMap<ChunkPos, CachedChunk>,
    light_fields: HashMap<ChunkPos, Arc<lighting::ChunkLighting>>,
    // Immutable per-Probe halo decode, reused by the nine overlapping
    // 3x3 light solves as the camera crosses neighboring columns.
    light_columns: HashMap<ChunkPos, lighting::CachedLightColumn>,
    published_sections: BTreeMap<(ChunkPos, i32), Weak<World3dChunkMesh>>,
    /// Bounded strong cache of recently published Sections. A revisit of a
    /// previously loaded area reuses the surviving Arc (stable GPU identity,
    /// no re-upload) even after the scene dropped its reference; FIFO-bounded.
    revisit_cache: BTreeMap<(ChunkPos, i32), Arc<World3dChunkMesh>>,
    revisit_order: std::collections::VecDeque<(ChunkPos, i32)>,
    /// Completed unordered neighbour pairs, cleared on unload/invalidation.
    /// Unlike a per-column flag, a newly arrived neighbour still causes
    /// the previously meshed column to refresh its shared boundary exactly once.
    boundary_pairs: BTreeSet<(ChunkPos, ChunkPos)>,
    detail_distance: i32,
    lod_modes: HashMap<ChunkPos, bool>,
    dirty_meshes: BTreeSet<ChunkPos>,
    /// Dirty columns with a known subset of affected height bands.
    /// An empty list is a cancellable LOD-only request. A full rebuild
    /// removes the entry and always wins over subsequent deltas.
    mesh_deltas: BTreeMap<ChunkPos, Vec<(i32, i32)>>,
    /// Loaded metadata-only columns awaiting a camera-visible mesh request.
    /// Unlike dirty_meshes, these are NOT automatically processed in the
    /// background while the camera still faces away.
    deferred_columns: BTreeSet<ChunkPos>,
    /// Columns omitted before any LevelDB query while outside the camera's
    /// conservative rear visibility cone. Unlike metadata-only columns these
    /// have not been loaded, so a camera turn must reschedule their DB reads.
    deferred_db_reads: BTreeSet<ChunkPos>,
    /// Height bands whose CPU/GPU materialization was postponed by portal
    /// culling. Reevaluate when the camera moves or adjacent probes arrive.
    deferred_bands: BTreeSet<(ChunkPos, i32)>,
    urgent_chunks: BTreeSet<ChunkPos>,
    retained_invalidated: BTreeSet<ChunkPos>,
    missing: BTreeSet<ChunkPos>,
    failed_positions: BTreeSet<ChunkPos>,
    // Cache color and linear-data decodes separately, indexed by is_data.
    textures_by_path: [FxHashMap<PathBuf, Option<CachedTexture>>; 2],
    map_textures: FxHashMap<String, CachedTexture>,
    texture_lookup: HashMap<(String, [i32; 3]), Option<CachedTexture>>,
    resolved_texture_lookup: HashMap<(String, [i32; 3]), Option<ObjResolvedTexture>>,
    mesh_assets: MeshAssets,
    pbr: pbr::PbrCache,
    // Batch-local immutable material classification. Reused across height
    // Sections so each distinct material+face-direction resolves its texture
    // sources/PBR attributes once, but never pins assets between mesh waves.
    face_material_cache: FxHashMap<(Arc<str>, [i32; 3]), FaceMaterialProperties>,
    resolver_time: Duration,
    texture_read_time: Duration,
    texture_decode_time: Duration,
    mesh_generation: u64,
    failed_chunks: usize,
    last_error: Option<String>,
    last_chunk_ms: u64,
    last_query_ms: u64,
    last_collect_ms: u64,
    last_load_stats: ChunkLoadStats,
    last_stage_ms: u64,
    last_face_ms: u64,
    last_convert_ms: u64,
    last_mesh_targets: usize,
    last_reused_sections: usize,
    last_boundary_hits: usize,
    last_rehydrate_ms: u64,
    last_send_wait_ms: u64,
    last_texture_lookup_ms: u64,
    last_texture_read_ms: u64,
    last_texture_decode_ms: u64,
    info: ChunkServiceInfo,
    last_status_at: Option<Instant>,
    last_material_index_flush_at: Option<Instant>,
    visibility_index: VisibilityIndex,
    index_hidden_columns: HashSet<ChunkPos>,
    read_floors: FxHashMap<ChunkPos, i8>,
    planned_columns: usize,
    partial_columns: FxHashMap<ChunkPos, i8>,
    index_plan_key: Option<(Dimension, [i32; 3], bool, i32, [i8; 3])>,
    index_plan_epoch: u64,
    index_plan_at: Instant,
}

impl Worker {
    fn new(config: &ChunkServiceConfig, world: World) -> Self {
        let roots = build_pack_roots(&config.world_path, &config.package_roots);
        if trace_timings() {
            eprintln!(
                "world3d worker: {} resource pack roots {roots:#?}",
                roots.len()
            );
        }
        let visibility_index = VisibilityIndex::open(&config.world_path);
        let resolver = ObjTextureResolver::with_pack_roots(&roots, "textures");
        if let Some(revision) = resolver.material_index_revision() {
            resolver.open_material_index(
                &crate::utils::file_ops::cache_subdir("world3d/material_index"),
                revision,
            );
        }
        let resolver = Arc::new(resolver);
        let mut models = resolver.models().clone();
        attach_capture_catalog(&mut models, &config.package_roots);
        let models = Arc::new(models);
        let mut info = ChunkServiceInfo::default();
        info.block_model_count = models.blocks.len();
        info.resource_pack_count = roots.len();
        info.texture_resolver_errors = resolver.model_errors().len();
        info.catalog = super::super::block_catalog::BlockCatalog::shared(
            &config.world_path, &config.package_roots,
        );
        Self {
            world: Arc::new(world),
            biome_borders: Default::default(),
            lighting: super::rendering::LightingMode::default(),
            resolver,
            models,
            probe_stash: HashMap::new(),
            view: ViewState {
                generation: 0,
                dimension: config.dimension,
                camera: [0.5, 96.0, 0.5],
                forward_xz: [0.0, -1.0],
                forward_y: 0.0,
                radius: config.view_radius.clamp(1, WORLD3D_MAX_VIEW_RADIUS),
                view_distance: 320.0,
            },
            cursor: ChunkCursor::default(),
            focus_cursor: None,
            idle_reads: IdleChunkReads::default(),
            cache: BTreeMap::new(),
            light_fields: HashMap::new(),
            light_columns: HashMap::new(),
            published_sections: BTreeMap::new(),
            revisit_cache: BTreeMap::new(),
            revisit_order: std::collections::VecDeque::new(),
            boundary_pairs: BTreeSet::new(),
            detail_distance: i32::MAX,
            lod_modes: HashMap::new(),
            dirty_meshes: BTreeSet::new(),
            mesh_deltas: BTreeMap::new(),
            deferred_columns: BTreeSet::new(),
            deferred_db_reads: BTreeSet::new(),
            deferred_bands: BTreeSet::new(),
            urgent_chunks: BTreeSet::new(),
            retained_invalidated: BTreeSet::new(),
            missing: BTreeSet::new(),
            failed_positions: BTreeSet::new(),
            textures_by_path: Default::default(),
            map_textures: FxHashMap::default(),
            texture_lookup: HashMap::new(),
            resolved_texture_lookup: HashMap::new(),
            mesh_assets: MeshAssets::default(),
            pbr: pbr::PbrCache::default(),
            face_material_cache: FxHashMap::default(),
            resolver_time: Duration::ZERO,
            texture_read_time: Duration::ZERO,
            texture_decode_time: Duration::ZERO,
            mesh_generation: 0,
            failed_chunks: 0,
            last_error: None,
            last_chunk_ms: 0,
            last_query_ms: 0,
            last_collect_ms: 0,
            last_load_stats: ChunkLoadStats::default(),
            last_stage_ms: 0,
            last_face_ms: 0,
            last_convert_ms: 0,
            last_mesh_targets: 0,
            last_reused_sections: 0,
            last_boundary_hits: 0,
            last_rehydrate_ms: 0,
            last_send_wait_ms: 0,
            last_texture_lookup_ms: 0,
            last_texture_read_ms: 0,
            last_texture_decode_ms: 0,
            info,
            last_status_at: None,
            last_material_index_flush_at: None,
            visibility_index,
            index_hidden_columns: HashSet::new(),
            read_floors: FxHashMap::default(),
            planned_columns: 0,
            partial_columns: FxHashMap::default(),
            index_plan_key: None,
            index_plan_epoch: 0,
            index_plan_at: Instant::now(),
        }
    }

    fn chunk_load_options(&self) -> ChunkLoadOptions {
        ChunkLoadOptions {
            data_request: ChunkDataRequest::new()
                .full_3d_indices()
                .biome(BiomeDataRequirement::All)
                .block_entities(),
            subchunk_decode: SubChunkDecodeMode::PackedIndices,
            threading: WorldThreadingOptions::Single,
            pipeline: WorldPipelineOptions::default(),
            cancel: None,
            progress: None,
            priority: ChunkLoadPriority::DistanceFrom {
                chunk_x: 0,
                chunk_z: 0,
            },
            storage_cache_policy: Default::default(),
        }
    }

    fn status(&self) -> ChunkServiceStatus {
        let cache_bytes = self
            .cache
            .values()
            .map(CachedChunk::estimated_cpu_bytes)
            .sum::<usize>()
            .saturating_add(
                self.light_fields
                    .values()
                    .map(|light| light.storage_bytes())
                    .sum::<usize>(),
            );
        let (mut texture_count, mut texture_bytes) = self
            .textures_by_path
            .iter()
            .flat_map(|cache| cache.values().flatten())
            .chain(self.map_textures.values())
            .filter_map(|(texture, _)| texture.upgrade())
            .fold((0usize, 0usize), |(count, bytes), texture| {
                (
                    count.saturating_add(1),
                    bytes.saturating_add(texture_storage_bytes(&texture)),
                )
            });
        let (tint_count, tint_bytes) = self.mesh_assets.tinted_texture_usage();
        texture_count = texture_count.saturating_add(tint_count);
        texture_bytes = texture_bytes.saturating_add(tint_bytes);
        let (center_x, center_z) = self.view_center_chunk();
        let radius = self.view.radius;
        let loaded_in_view = self
            .cache
            .keys()
            .filter(|pos| inside_view(**pos, self.view.dimension, center_x, center_z, radius))
            .count();
        let target_columns = super::chunk_range::column_count(radius);
        ChunkServiceStatus {
            #[cfg(any(test, all(windows, debug_assertions)))]
            stream_idle: false,
            generation: self.view.generation,
            dimension: self.view.dimension,
            radius: self.view.radius,
            loaded_chunks: self.cache.len(),
            coarse_chunks: self.lod_modes.values().filter(|coarse| **coarse).count(),
            pending_chunks: target_columns.saturating_sub(loaded_in_view),
            meshed_chunks: self
                .lod_modes
                .keys()
                .filter(|pos| self.cache.contains_key(pos))
                .count(),
            face_count: self.cache.values().map(|chunk| chunk.faces).sum(),
            texture_count,
            texture_bytes,
            cache_bytes,
            missing_chunks: self
                .missing
                .iter()
                .filter(|pos| inside_view(**pos, self.view.dimension, center_x, center_z, radius))
                .count(),
            failed_chunks: self.failed_chunks,
            last_error: self.last_error.clone(),
            last_chunk_ms: self.last_chunk_ms,
            last_query_ms: self.last_query_ms,
            last_collect_ms: self.last_collect_ms,
            last_load_stats: self.last_load_stats,
            last_stage_ms: self.last_stage_ms,
            last_face_ms: self.last_face_ms,
            last_convert_ms: self.last_convert_ms,
            last_mesh_targets: self.last_mesh_targets,
            model_count: self.info.block_model_count,
            pack_count: self.info.resource_pack_count,
        }
    }

    fn publish_status(&mut self, tx: &SyncSender<ChunkServiceEvent>) {
        // Material lookups are in memory; avoid rewriting the growing index on every status update.
        let now = Instant::now();
        if material_index_flush_due(self.last_material_index_flush_at, now) {
            self.resolver.flush_material_index();
            self.last_material_index_flush_at = Some(now);
        }
        self.visibility_index.flush_if_due();
        self.mesh_assets.prune();
        for cache in &mut self.textures_by_path {
            cache.retain(|_, asset| {
                asset.as_ref().is_none_or(|(texture, _)| texture.strong_count() > 0)
            });
        }
        self.map_textures.retain(|_, (texture, _)| texture.strong_count() > 0);
        self.texture_lookup.retain(|_, asset| {
            asset
                .as_ref()
                .is_none_or(|(texture, _)| texture.strong_count() > 0)
        });
        self.last_status_at = Some(Instant::now());
        let _ = tx.send(ChunkServiceEvent::Status(self.status()));
    }

    fn view_center_chunk(&self) -> (i32, i32) {
        (
            (self.view.camera[0] / 16.0).floor() as i32,
            (self.view.camera[2] / 16.0).floor() as i32,
        )
    }

    fn forget_deferred_bands(&mut self, pos: ChunkPos) {
        while let Some(key) = self
            .deferred_bands
            .range((pos, i32::MIN)..=(pos, i32::MAX))
            .next()
            .copied()
        {
            self.deferred_bands.remove(&key);
        }
    }

    fn cached_texture_count(&self) -> usize {
        self.textures_by_path.iter().map(FxHashMap::len).sum::<usize>() + self.map_textures.len()
    }

    fn stream(
        &mut self,
        tx: &SyncSender<ChunkServiceEvent>,
        commands: &Receiver<ChunkServiceCommand>,
        pending_batch: &mut Option<PendingChunkBatch>,
    ) -> Option<ChunkServiceCommand> {
        if let Ok(command) = commands.try_recv() {
            return Some(command);
        }
        let (center_x, center_z) = self.view_center_chunk();
        // Keep previously loaded chunks across camera turns and evict only after spatial travel.
        let stale = self
            .cache
            .keys()
            .copied()
            .filter(|pos| {
                !inside_cache_hysteresis(
                    *pos,
                    self.view.dimension,
                    center_x,
                    center_z,
                    self.view.radius,
                )
            })
            .collect::<Vec<_>>();
        if trace_timings() && !stale.is_empty() {
            eprintln!(
                "world3d evict ts={} gen={} center={},{} radius={} count={} cached_before={}",
                trace_timestamp_ms(),
                self.view.generation,
                center_x,
                center_z,
                self.view.radius,
                stale.len(),
                self.cache.len(),
            );
        }
        if !stale.is_empty() {
            self.biome_borders
                .lock()
                .expect("biome border cache")
                .retain(|&pos, _| {
                    inside_view(
                        pos,
                        self.view.dimension,
                        center_x,
                        center_z,
                        self.view.radius + 2,
                    )
                });
        }
        for pos in stale {
            self.partial_columns.remove(&pos);
            self.cache.remove(&pos);
            self.light_fields.remove(&pos);
            self.light_columns.remove(&pos);
            forget_published_sections(&mut self.published_sections, pos, &[]);
            forget_boundary_pairs(&mut self.boundary_pairs, pos);
            self.lod_modes.remove(&pos);
            self.dirty_meshes.remove(&pos);
            self.mesh_deltas.remove(&pos);
            self.deferred_columns.remove(&pos);
            self.forget_deferred_bands(pos);
            self.mark_neighbor_meshes(pos);
            let _ = tx.send(ChunkServiceEvent::Unloaded {
                generation: self.view.generation,
                pos,
            });
        }
        self.light_columns.retain(|pos, _| {
            inside_cache_hysteresis(
                *pos,
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
            )
        });
        self.light_fields.retain(|pos, _| {
            inside_cache_hysteresis(
                *pos,
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
            )
        });
        let stale_invalidated = self
            .retained_invalidated
            .iter()
            .copied()
            .filter(|pos| {
                !inside_cache_hysteresis(
                    *pos,
                    self.view.dimension,
                    center_x,
                    center_z,
                    self.view.radius,
                )
            })
            .collect::<Vec<_>>();
        for pos in stale_invalidated {
            self.retained_invalidated.remove(&pos);
            forget_published_sections(&mut self.published_sections, pos, &[]);
            forget_boundary_pairs(&mut self.boundary_pairs, pos);
            let _ = tx.send(ChunkServiceEvent::Unloaded {
                generation: self.view.generation,
                pos,
            });
        }
        if let Ok(command) = commands.try_recv() {
            return Some(command);
        }
        self.partial_columns.retain(|pos, _| {
            inside_cache_hysteresis(*pos, self.view.dimension, center_x, center_z, self.view.radius)
        });
        self.missing.retain(|pos| {
            inside_cache_hysteresis(
                *pos,
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
            )
        });
        retain_urgent_chunks(&mut self.urgent_chunks, self.view);

        let mut batch_number = 0u64;
        let mut reads_exhausted = false;
        loop {
            if let Ok(command) = commands.try_recv() {
                return Some(command);
            }
            if self.last_status_at.is_none_or(|at| at.elapsed() >= Duration::from_millis(250)) {
                self.publish_status(tx);
            }
            let queued = self.dirty_meshes.iter().copied().filter(|&pos| {
                !self.lod_modes.contains_key(&pos)
                    && inside_view(pos, self.view.dimension, center_x, center_z, self.view.radius)
                    && !lazy_mesh_column(pos, self.view)
                    && self.mesh_halo_ready(pos, center_x, center_z)
            }).take(LOAD_BATCH_CHUNKS + 1).count();
            let schedule_started = Instant::now();
            // One outstanding read can overlap the ready wave. Stop
            // admitting more reads once two waves of decoded columns could
            // accumulate. The bounded event channel controls upload backlog.
            // A new camera ring gets one read even if older terrain has
            // filled the ready queue. Never make the nearest holes wait
            // for the distant backlog to drain after a fast strafe.
            if !reads_exhausted && pending_batch.is_none()
                && (queued <= LOAD_BATCH_CHUNKS || self.cursor.ring == 0)
            {
                let mut positions = self.next_batch(center_x, center_z);
                if positions.is_empty() && batch_number != 0 {
                    // Neighbour arrivals can open a previously hidden passage
                    // or expose the bed under a platform. Reconcile deferred
                    // reads against the final probes before declaring idle,
                    // even when the camera has not moved another voxel.
                    self.reconcile_visibility();
                    if !self.urgent_chunks.is_empty() {
                        positions = self.next_batch(center_x, center_z);
                    }
                }
                reads_exhausted = positions.is_empty();
                if !reads_exhausted {
                    *pending_batch = Some(self.prefetch_batch(positions));
                }
            }
            let schedule_time = schedule_started.elapsed();
            let textures_before = self.cached_texture_count();
            let mesh_started = Instant::now();
            let wave_size = if queued != 0 && self.last_send_wait_ms < 8 {
                STREAM_MESH_BATCH_CHUNKS
            } else {
                interleaved_mesh_wave_size(
                    self.last_face_ms, self.last_convert_ms, self.last_send_wait_ms,
                )
            };
            // A finished read may already contain the missing halo of
            // this wave. Install it before building, without blocking on I/O.
            let decoded = pending_batch.as_ref().and_then(|batch| batch.receiver.try_recv().ok());
            let mut dirty = std::mem::take(&mut self.dirty_meshes);
            let ready = take_renderable_dirty_meshes(
                &mut dirty,
                self.view,
                if decoded.is_some() { 0 } else { wave_size },
                |pos| {
                    (reads_exhausted || self.mesh_halo_ready(pos, center_x, center_z))
                        .then(|| !self.lod_modes.contains_key(&pos))
                },
            );
            self.dirty_meshes = dirty;
            let meshed = !ready.is_empty();
            if meshed {
                self.mesh_targets(tx, &ready, MeshTargetScope::ChangedOnly);
            }
            // Once received, a decoded batch must go through the edit /
            // lighting barrier below before reacting to a newer command.
            if decoded.is_none() && let Ok(command) = commands.try_recv() {
                return Some(command);
            }
            let mesh_time = mesh_started.elapsed();
            let batch_started = Instant::now();
            let Some(pending) = pending_batch.as_ref() else {
                if meshed {
                    continue;
                }
                break;
            };
            let result = match decoded.map(Ok).unwrap_or_else(|| pending.receiver.try_recv()) {
                Ok((loaded, elapsed)) => BatchWait::Loaded(loaded, elapsed),
                Err(TryRecvError::Empty) if meshed => continue,
                Err(TryRecvError::Empty) => pending.wait(commands),
                Err(TryRecvError::Disconnected) => BatchWait::Disconnected,
            };
            let (loaded, load_time, floors) = match result {
                BatchWait::Loaded(loaded, load_time) => {
                    let mut batch = pending_batch.take().unwrap();
                    (loaded, load_time, std::mem::take(&mut batch.floors))
                }
                BatchWait::Command(command) => return Some(command),
                BatchWait::Disconnected => {
                    self.urgent_chunks.extend(pending.positions.iter().copied());
                    pending_batch.take();
                    let _ = tx.send(ChunkServiceEvent::Fatal {
                        error: "区块预读任务意外结束".to_string(),
                    });
                    break;
                }
            };
            // Edits and lighting changes are barriers for an already
            // decoded result. A camera notification only reprioritizes it.
            let command = commands.try_recv().ok();
            if command
                .as_ref()
                .is_some_and(|command| !matches!(command, ChunkServiceCommand::ViewUpdated))
            {
                self.urgent_chunks
                    .extend(loaded.chunks.iter().map(|(pos, _)| *pos));
                return command;
            }
            let wait_time = batch_started.elapsed();
            batch_number = batch_number.saturating_add(1);
            let requested_chunks = loaded.chunks.len();
            self.last_chunk_ms = u64::try_from(load_time.as_millis()).unwrap_or(u64::MAX);
            self.last_query_ms = u64::try_from(loaded.query_time.as_millis()).unwrap_or(u64::MAX);
            self.last_collect_ms =
                u64::try_from(loaded.collect_time.as_millis()).unwrap_or(u64::MAX);
            self.last_load_stats = loaded.stats;
            let mut loaded_chunks = 0;
            let mut preflight_masks = loaded.preflight_masks;
            let mut reused_index_masks = 0usize;
            for (pos, result) in loaded.chunks {
                if !inside_view(
                    pos, self.view.dimension, center_x, center_z, self.view.radius,
                ) {
                    continue;
                }
                match result {
                    Ok(Some(chunk)) => {
                        if let Some(&floor) = floors.get(&pos) {
                            // Never replace a complete persistent mask with a partial probe.
                            self.partial_columns.insert(pos, floor);
                            if self.needs_deeper_read(pos) {
                                self.urgent_chunks.insert(pos);
                                reads_exhausted = false;
                            }
                        } else if self.visibility_index.enabled() {
                            self.partial_columns.remove(&pos);
                            let masks = match preflight_masks.remove(&pos) {
                                Some(masks) => {
                                    reused_index_masks += 1;
                                    index_masks(chunk.probe.subchunks.keys().copied(), masks)
                                }
                                None => premesh_visibility_masks_from_probe(&chunk.probe),
                            };
                            self.visibility_index.upsert(pos, masks);
                        }
                        if self.cache.contains_key(&pos) {
                            self.light_columns.remove(&pos);
                            self.light_fields.remove(&pos);
                            self.forget_deferred_bands(pos);
                            forget_boundary_pairs(&mut self.boundary_pairs, pos);
                        }
                        let deferred = chunk.blocks.is_none() && lazy_mesh_column(pos, self.view);
                        self.deferred_bands
                            .extend(chunk.unexpanded_bands.iter().map(|&band| (pos, band)));
                        self.install_column(pos, chunk);
                        self.missing.remove(&pos);
                        self.failed_positions.remove(&pos);
                        if deferred {
                            self.deferred_columns.insert(pos);
                        } else {
                            self.deferred_columns.remove(&pos);
                            self.mark_geometry_changed(pos);
                            loaded_chunks += 1;
                        }
                    }
                    Ok(None) => {
                        // No records above the cutoff does not prove the
                        // entire column is empty. Recheck it on descent.
                        if let Some(&floor) = floors.get(&pos) {
                            self.partial_columns.insert(pos, floor);
                            if self.needs_deeper_read(pos) {
                                self.urgent_chunks.insert(pos);
                                reads_exhausted = false;
                                continue;
                            }
                        } else {
                            self.partial_columns.remove(&pos);
                            self.visibility_index.invalidate(pos);
                        }
                        self.failed_positions.remove(&pos);
                        if self.missing.insert(pos) && self.lighting.is_lit() && !floors.contains_key(&pos) {
                            self.refresh_published_neighbors(pos, None);
                        }
                        self.light_fields.remove(&pos);
                        self.lod_modes.remove(&pos);
                        if self.retained_invalidated.remove(&pos) {
                            self.mark_neighbor_meshes(pos);
                            forget_published_sections(&mut self.published_sections, pos, &[]);
                            let _ = tx.send(ChunkServiceEvent::Unloaded {
                                generation: self.view.generation,
                                pos,
                            });
                        }
                    }
                    Err(error) => {
                        self.failed_chunks = self.failed_chunks.saturating_add(1);
                        self.last_error = Some(error.clone());
                        // A failed read does not prove the world has no chunk. Keep any
                        // previously displayed mesh and report the failure; retry after
                        // a spatial view change or explicit edit invalidation.
                        self.failed_positions.insert(pos);
                        let _ = tx.send(ChunkServiceEvent::Fatal { error });
                    }
                }
            }
            if let Some(command) = command {
                return Some(command);
            }
            if trace_timings() {
                eprintln!(
                    "world3d batch ts={} gen={} id={} requested={} loaded={} load_ms={} wait_ms={} query_ms={} db_ms={} decode_ms={} db_get_batches={} db_prefix_scans={} decoded_subchunks={} reused_index_masks={} collect_ms={} schedule_ms={} mesh_ms={} stage_ms={} rehydrate_ms={} faces_ms={} convert_ms={} send_wait_ms={} tex_lookup_ms={} tex_read_ms={} tex_decode_ms={} new_textures={} targets={} reused_sections={} boundary_hits={} cache_chunks={} lazy_pending={} cache_mib={:.1}",
                    trace_timestamp_ms(),
                    self.view.generation,
                    batch_number,
                    requested_chunks,
                    loaded_chunks,
                    load_time.as_millis(),
                    wait_time.as_millis(),
                    self.last_query_ms,
                    self.last_load_stats.db_read_ms,
                    self.last_load_stats.decode_ms,
                    self.last_load_stats.exact_get_batches,
                    self.last_load_stats.prefix_scans,
                    self.last_load_stats.subchunks_decoded,
                    reused_index_masks,
                    self.last_collect_ms,
                    schedule_time.as_millis(),
                    mesh_time.as_millis(),
                    self.last_stage_ms,
                    self.last_rehydrate_ms,
                    self.last_face_ms,
                    self.last_convert_ms,
                    self.last_send_wait_ms,
                    self.last_texture_lookup_ms,
                    self.last_texture_read_ms,
                    self.last_texture_decode_ms,
                    self.cached_texture_count().saturating_sub(textures_before),
                    self.last_mesh_targets,
                    self.last_reused_sections,
                    self.last_boundary_hits,
                    self.cache.len(),
                    self.deferred_columns.len(),
                    self.cache
                        .values()
                        .map(CachedChunk::estimated_cpu_bytes)
                        .sum::<usize>() as f64
                        / 1048576.0,
                );
            }
        }
        self.publish_status(tx);
        None
    }

    /// Reuse the connected air region before any LevelDB value lookup.
    /// A changed graph or storage revision invalidates its hidden columns.
    fn refresh_visibility(&mut self, refresh: VisibilityRefresh) {
        let changed = match refresh {
            VisibilityRefresh::Verify => self.visibility_index.refresh(),
            VisibilityRefresh::IfDue => self.visibility_index.refresh_if_due(),
        };
        if changed {
            self.read_floors.clear();
            self.planned_columns = 0;
            self.missing.retain(|pos| !self.partial_columns.contains_key(pos));
            self.index_hidden_columns.clear();
            self.index_plan_key = None;
            self.idle_reads.clear();
            // External writers may change any column without issuing editor
            // invalidations. Rebuild stale resident data on the next mesh wave.
            let stale = self.cache.keys().chain(self.partial_columns.keys()).copied().collect::<Vec<_>>();
            if !stale.is_empty() {
                self.invalidate(&stale);
            }
        }
        if !self.visibility_index.enabled()
            || self.visibility_index.len() == 0
            || portal_culling_disabled()
        {
            self.index_hidden_columns.clear();
            self.index_plan_key = None;
            return;
        }
        let camera = self.view.camera.map(|value| value.floor() as i32);
        // A quantized camera direction avoids full Portal recomputation on
        // every 60-FPS mouse movement. The meshing cone is deliberately wider
        // than the actual viewport so small heading changes cannot expose a
        // deferred band before the next direction bucket is reached.
        let direction = [
            (self.view.forward_xz[0] * 8.0).round() as i8,
            (self.view.forward_y * 8.0).round() as i8,
            (self.view.forward_xz[1] * 8.0).round() as i8,
        ];
        let (center_x, center_z) = self.view_center_chunk();
        let center = ChunkPos { x: center_x, z: center_z, dimension: self.view.dimension };
        // The portal solver treats absent section masks in a decoded
        // column as completely open. All 4096 camera cells then have
        // identical exits. Inside geometry retain exact voxel resolution.
        let open = self.cache.get(&center).is_some_and(|chunk| {
            i8::try_from(camera[1].div_euclid(16))
                .is_ok_and(|y| !chunk.probe.visibility.contains_key(&y))
        });
        let anchor = if open {
            camera.map(|v| v.div_euclid(16) * 16 + 8)
        } else {
            camera
        };
        let key = (self.view.dimension, anchor, open, self.view.radius, direction);
        let epoch = self.visibility_index.epoch();
        if self.index_plan_key == Some(key) {
            if self.index_plan_epoch == epoch {
                return;
            }
            if self.index_plan_at.elapsed() < Duration::from_millis(750) {
                // A changed index invalidates previous hidden proofs
                // immediately, but defer expensive graph reconstruction
                // until the next bounded planning window.
                self.index_hidden_columns.clear();
                return;
            }
        }
        let mut probes = self
            .visibility_index
            .probes_in_view(
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
                |pos| !self.cache.contains_key(&pos) && !self.probe_stash.contains_key(&pos),
            )
            .collect::<BTreeMap<_, _>>();
        // Live decoded geometry is more precise than the conservative disk
        // snapshot. Its solid masks always come from authoritative models.
        probes.extend(
            self.cache
                .iter()
                .map(|(&pos, chunk)| (pos, Arc::clone(&chunk.probe))),
        );
        probes.extend(
            self.probe_stash
                .iter()
                .map(|(&pos, (probe, ..))| (pos, Arc::clone(probe))),
        );
        let candidates = self
            .visibility_index
            .candidate_bands()
            .filter(|(pos, _)| {
                inside_view(
                    *pos,
                    self.view.dimension,
                    center_x,
                    center_z,
                    self.view.radius,
                )
            })
            .collect::<BTreeSet<_>>();
        let mut hidden = super::visibility::hidden_render_band_keys(
            &probes,
            &candidates,
            self.view.dimension,
            camera,
            self.view.radius,
        );
        // Use the same centre for the cone as for the cache key. The
        // section sphere is < 34 blocks and displacement from this
        // anchor is <= sqrt(3) * 8, fitting the 48-block test radius.
        let cone = if open {
            ViewState { camera: anchor.map(f64::from), ..self.view }
        } else {
            self.view
        };
        hidden.extend(frustum_hidden_bands(&candidates, cone));
        self.index_hidden_columns = fully_hidden_mesh_columns(&candidates, &hidden)
            .into_iter()
            // Never defer the player's immediate interaction neighbourhood;
            // the raycast, edit and cave transition paths require it loaded.
            .filter(|pos| {
                (i64::from(pos.x) - i64::from(center_x))
                    .abs()
                    .max((i64::from(pos.z) - i64::from(center_z)).abs())
                    > 3
            })
            .collect();
        self.index_plan_key = Some(key);
        self.index_plan_epoch = epoch;
        self.index_plan_at = Instant::now();
        if trace_verbose() {
            eprintln!(
                "world3d index_probe gen={} indexed_columns={} hidden_columns={} candidate_bands={}",
                self.view.generation,
                self.visibility_index.len(),
                self.index_hidden_columns.len(),
                candidates.len(),
            );
        }
    }

    /// Schedule delayed DB reads only when the camera can see them again.
    /// The main ring cursor may already have passed these positions, so
    /// reinsert promoted positions into the existing urgent read queue.
    fn promote_deferred_db_reads(&mut self) {
        let (center_x, center_z) = self.view_center_chunk();
        self.deferred_db_reads.retain(|pos| {
            inside_cache_hysteresis(
                *pos,
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
            )
        });
        self.refresh_visibility(VisibilityRefresh::IfDue);
        let newly_visible = self
            .deferred_db_reads
            .iter()
            .copied()
            .filter(|&pos| {
                !lazy_mesh_column(pos, self.view) && !self.index_hidden_columns.contains(&pos)
            })
            .collect::<Vec<_>>();
        for pos in newly_visible {
            self.deferred_db_reads.remove(&pos);
            if (!self.cache.contains_key(&pos) || self.needs_deeper_read(pos))
                && !self.missing.contains(&pos)
                && !self.failed_positions.contains(&pos)
            {
                self.urgent_chunks.insert(pos);
            }
        }
    }

    fn reconcile_visibility(&mut self) {
        if !self.partial_columns.is_empty() {
            self.plan_section_reads();
        }
        if !self.deferred_db_reads.is_empty() {
            self.index_plan_key = None;
            self.promote_deferred_db_reads();
        }
        self.promote_visible_bands();
    }

    fn needs_deeper_read(&self, pos: ChunkPos) -> bool {
        self.partial_columns
            .get(&pos)
            .is_some_and(|floor| *floor > self.read_floors.get(&pos).copied().unwrap_or(-4))
    }

    fn plan_section_reads(&mut self) {
        self.read_floors = self.visibility_index.read_floors(self.view);
        self.planned_columns = self.visibility_index.len();
        for (&pos, &floor) in &self.partial_columns {
            if floor > self.read_floors.get(&pos).copied().unwrap_or(-4) {
                self.missing.remove(&pos);
                if lazy_mesh_column(pos, self.view) || self.index_hidden_columns.contains(&pos) {
                    self.deferred_db_reads.insert(pos);
                } else {
                    self.urgent_chunks.insert(pos);
                }
            }
        }
    }

    fn next_batch(&mut self, center_x: i32, center_z: i32) -> Vec<ChunkPos> {
        self.refresh_visibility(if self.visibility_index.len() > 0 || self.idle_reads.has_ready() {
            VisibilityRefresh::Verify
        } else {
            VisibilityRefresh::IfDue
        });
        // Reuse the nearer rings as occluders on a first visit. Bound
        // replanning independently of the number of 16-column read waves.
        if self.visibility_index.len() >= self.planned_columns + 256 {
            self.plan_section_reads();
        }
        let mut batch = Vec::with_capacity(LOAD_BATCH_CHUNKS);
        // Read the camera column first. Nearby rings use the remaining
        // capacity after the projected terrain, which can be much farther
        // away when flying above the surface.
        let center = (center_x, center_z);
        let mut deferred_this_wave =
            self.fill_camera_read_batch(center, 0, &mut batch);
        let includes_camera = !batch.is_empty();
        if !includes_camera && !self.cache.is_empty() {
            // Fill missing neighbours before deepening previously visible
            // columns. At most eight slots, leaving room for urgent work.
            deferred_this_wave += self.fill_camera_read_batch(center, 1, &mut batch);
        }
        let urgent = take_visible_urgent_chunks(
            &mut self.urgent_chunks,
            self.view.dimension,
            center_x,
            center_z,
            self.view.radius,
            LOAD_BATCH_CHUNKS - batch.len(),
        );
        for pos in urgent {
            // Edit/invalidation requests bypass the ordinary rear-view
            // suppression and are never lost behind a completed ring cursor.
            self.deferred_db_reads.remove(&pos);
            if self.partial_columns.contains_key(&pos) && lazy_mesh_column(pos, self.view) {
                self.deferred_db_reads.insert(pos);
                continue;
            }
            if (!self.cache.contains_key(&pos) || self.needs_deeper_read(pos))
                && !self.missing.contains(&pos)
                && !self.failed_positions.contains(&pos)
                && !batch.contains(&pos)
            {
                batch.push(pos);
            }
        }
        if let Some(focus) = self.view.terrain_focus() {
            let (key, cursor) = self.focus_cursor
                .get_or_insert_with(|| (focus, ChunkCursor::default()));
            if *key != focus {
                *key = focus;
                *cursor = ChunkCursor::default();
            }
            while batch.len() < LOAD_BATCH_CHUNKS / 2 {
                let Some(pos) = cursor.next(
                    self.view.dimension, focus.0, focus.1, self.view.focus_radius(),
                    self.view.forward_xz,
                ) else {
                    break;
                };
                if inside_view(pos, self.view.dimension, center_x, center_z, self.view.radius)
                    && !self.cache.contains_key(&pos)
                    && !self.missing.contains(&pos)
                    && !self.failed_positions.contains(&pos)
                    && !batch.contains(&pos)
                    && !lazy_mesh_column(pos, self.view)
                    && !self.index_hidden_columns.contains(&pos)
                {
                    self.deferred_db_reads.remove(&pos);
                    batch.push(pos);
                }
            }
        } else {
            self.focus_cursor = None;
        }
        deferred_this_wave += self.fill_camera_read_batch(center, self.view.radius, &mut batch);
        if includes_camera && trace_timings() {
            eprintln!(
                "world3d camera_priority_reads gen={} center={},{} total={}",
                self.view.generation, center_x, center_z, batch.len(),
            );
        }
        if deferred_this_wave > 0 && trace_timings() {
            eprintln!(
                "world3d db_deferred gen={} deferred_in_wave={} deferred_total={} selected={}",
                self.view.generation,
                deferred_this_wave,
                self.deferred_db_reads.len(),
                batch.len(),
            );
        }
        batch
    }

    fn fill_camera_read_batch(
        &mut self,
        (center_x, center_z): (i32, i32),
        through_ring: i32,
        batch: &mut Vec<ChunkPos>,
    ) -> usize {
        let mut deferred = 0;
        while batch.len() < LOAD_BATCH_CHUNKS
            && (self.cursor.ring <= through_ring
                || (through_ring == self.view.radius && !self.cursor.entering.is_empty()))
        {
            let Some(pos) = self.cursor.next(
                self.view.dimension,
                center_x,
                center_z,
                self.view.radius,
                self.view.forward_xz,
            ) else {
                break;
            };
            if self.cache.contains_key(&pos)
                || self.missing.contains(&pos)
                || self.failed_positions.contains(&pos)
                || batch.contains(&pos)
            {
                continue;
            }
            // The same conservative rear cone already defers full model
            // expansion. Do not issue a LevelDB query solely to construct a
            // Probe that cannot contribute to the current view. A later view
            // transition promotes this key without restarting the cursor.
            if lazy_mesh_column(pos, self.view) || self.index_hidden_columns.contains(&pos) {
                self.deferred_db_reads.insert(pos);
                deferred += 1;
                continue;
            }
            self.deferred_db_reads.remove(&pos);
            self.urgent_chunks.remove(&pos);
            batch.push(pos);
        }
        deferred
    }

    fn prefetch_batch(&mut self, positions: Vec<ChunkPos>) -> PendingChunkBatch {
        let world = Arc::clone(&self.world);
        let models = Arc::clone(&self.models);
        let cancel = CancelFlag::new();
        let mut options = self.batch_load_options(positions.len());
        options.cancel = Some(cancel.clone());
        let (sender, receiver) = sync_channel(1);
        let requested = positions.clone();
        let mut floors = FxHashMap::default();
        let mut sections = BTreeMap::new();
        for &pos in &positions {
            let Some(&floor) = self.read_floors.get(&pos) else {
                continue;
            };
            if let Some(indices) = self.visibility_index.sections(pos, floor) {
                floors.insert(pos, floor);
                sections.insert(pos, indices);
            }
        }
        if trace_timings() && !sections.is_empty() {
            let selected = sections.values().map(Vec::len).sum::<usize>();
            eprintln!(
                "world3d section_reads partial={} selected={} omitted_keys={}",
                sections.len(),
                selected,
                sections.len() * 24 - selected
            );
        }
        let view = self.view;
        let probes = self.portal_probe_snapshot(positions.iter().copied());
        let predecoded = positions.iter().filter_map(|&pos| {
            self.resident_sections(pos).or_else(|| self.idle_reads.take(pos)).map(|read| (pos, read))
        }).collect::<BTreeMap<_, _>>();
        if trace_timings() && !predecoded.is_empty() {
            let reused_keys = predecoded.values().map(|read| read.requested.len()).sum::<usize>();
            let decoded_subchunks = predecoded.values().map(|read| read.present.len()).sum::<usize>();
            eprintln!(
                "world3d retained_read_hit gen={} columns={} keys={} decoded_subchunks={}",
                view.generation, predecoded.len(), reused_keys, decoded_subchunks,
            );
        }
        let borders = self.biome_borders.clone();
        rayon::spawn(move || {
            let started = Instant::now();
            let loaded = load_batch_from_world(
                &borders,
                &world,
                &models,
                &positions,
                options,
                Some(view),
                Some(probes),
                predecoded,
                &sections,
            );
            let _ = sender.send((loaded, started.elapsed()));
        });
        PendingChunkBatch {
            receiver,
            cancel,
            positions: requested,
            floors,
        }
    }

    // Do not publish a dark temporary wall on every moving read frontier.
    // Only wait for inputs the current cursor can actually supply. Keep the
    // camera column immediate and drain remaining work when reads finish.
    fn mesh_halo_ready(&self, pos: ChunkPos, cx: i32, cz: i32) -> bool {
        if (pos.x, pos.z) == (cx, cz) || self.retained_invalidated.contains(&pos) {
            return true;
        }
        CHUNK_NEIGHBOR_OFFSETS.iter().all(|&(dx, dz)| {
            if dx != 0 && dz != 0 && !self.lighting.is_lit() {
                return true;
            }
            let neighbor = ChunkPos { x: pos.x + dx, z: pos.z + dz, ..pos };
            self.cache.contains_key(&neighbor)
                || self.missing.contains(&neighbor)
                || self.failed_positions.contains(&neighbor)
                || !inside_view(neighbor, pos.dimension, cx, cz, self.view.radius)
                || lazy_mesh_column(neighbor, self.view)
                || self.index_hidden_columns.contains(&neighbor)
        })
    }

    // The boundary and light solver read cached columns, including those
    // whose own mesh is deferred. Only columns already built without this
    // input need repair. The dirty set coalesces a whole arriving wave.
    fn install_column(&mut self, pos: ChunkPos, chunk: CachedChunk) {
        // A first arrival can only add geometry within its own height
        // range. A replacement can also remove old faces at other heights.
        let band_range = if !self.cache.contains_key(&pos) && !self.retained_invalidated.contains(&pos) {
            let sections = &chunk.probe.subchunks;
            sections.first_key_value().zip(sections.last_key_value()).map(
                |((&low, _), (&high, _))| {
                    neighbor_affected_bands(i32::from(low) * 16, i32::from(high) * 16 + 15)
                },
            )
        } else {
            None
        };
        self.cache.insert(pos, chunk);
        self.refresh_published_neighbors(pos, band_range);
    }

    fn refresh_published_neighbors(&mut self, pos: ChunkPos, band_range: Option<(i32, i32)>) {
        for (dx, dz) in CHUNK_NEIGHBOR_OFFSETS {
            let adjacent = ChunkPos { x: pos.x + dx, z: pos.z + dz, ..pos };
            if !self.lod_modes.contains_key(&adjacent) || self.deferred_columns.contains(&adjacent) {
                continue;
            }
            if dx == 0 || dz == 0 || self.lighting.is_lit() {
                if let Some(range) = band_range {
                    self.mark_bands_changed(adjacent, range);
                } else {
                    self.mark_geometry_changed(adjacent);
                }
            }
        }
    }

    fn mark_neighbor_meshes(&mut self, pos: ChunkPos) {
        let neighbors =
            mesh_target_positions(&[pos], MeshTargetScope::WithNeighbors, |_, neighbor| {
                self.cache.contains_key(neighbor)
            });
        for neighbor in neighbors {
            if neighbor != pos && !self.deferred_columns.contains(&neighbor) {
                self.mark_geometry_changed(neighbor);
            }
        }
    }

    fn mark_bands_changed(&mut self, pos: ChunkPos, range: (i32, i32)) {
        if self.dirty_meshes.insert(pos) {
            self.mesh_deltas.insert(pos, vec![range]);
        } else if let Some(bands) = self.mesh_deltas.get_mut(&pos)
            && !bands.contains(&range)
        {
            bands.push(range);
        }
    }

    fn mark_geometry_changed(&mut self, pos: ChunkPos) {
        self.mesh_deltas.remove(&pos);
        self.dirty_meshes.insert(pos);
    }

    /// Reuse the UI's conservative 6-face portal graph before any Section
    /// mesh exists. Cached metadata-only columns are deliberately represented
    /// as open space; they can never make another Section falsely invisible.
    fn portal_probe_snapshot(
        &self,
        targets: impl ExactSizeIterator<Item = ChunkPos>,
    ) -> BTreeMap<ChunkPos, Arc<World3dChunkProbe>> {
        // A small mesh/read wave must not copy the whole resident scene and
        // flood every subchunk. The portal solver treats the outer boundary
        // as open, so a truncated graph can only keep extra geometry.
        if targets.len() * 25 < self.cache.len() {
            let mut probes = BTreeMap::new();
            let mut add = |pos| {
                if let Some(probe) = self
                    .cache
                    .get(&pos)
                    .map(|entry| &entry.probe)
                    .or_else(|| self.probe_stash.get(&pos).map(|entry| &entry.0))
                {
                    probes.entry(pos).or_insert_with(|| Arc::clone(probe));
                }
            };
            let (x, z) = self.view_center_chunk();
            add(ChunkPos {
                x,
                z,
                dimension: self.view.dimension,
            });
            let mut previous = None;
            for pos in targets {
                if previous == Some(pos) {
                    continue;
                }
                previous = Some(pos);
                for x in pos.x - 2..=pos.x + 2 {
                    for z in pos.z - 2..=pos.z + 2 {
                        add(ChunkPos { x, z, ..pos });
                    }
                }
            }
            return probes;
        }
        let mut probes = self
            .cache
            .iter()
            .map(|(&pos, chunk)| (pos, Arc::clone(&chunk.probe)))
            .collect::<BTreeMap<_, _>>();
        probes.extend(
            self.probe_stash
                .iter()
                .map(|(&pos, (probe, ..))| (pos, Arc::clone(probe))),
        );
        probes
    }

    fn portal_hidden_bands(
        &self,
        candidates: &BTreeSet<(ChunkPos, i32)>,
    ) -> BTreeSet<(ChunkPos, i32)> {
        if candidates.is_empty() || portal_culling_disabled() {
            return BTreeSet::new();
        }
        let probes = self.portal_probe_snapshot(candidates.iter().map(|&(pos, _)| pos));
        super::visibility::hidden_render_band_keys(
            &probes,
            candidates,
            self.view.dimension,
            self.view.camera.map(|value| value.floor() as i32),
            self.view.radius,
        )
    }

    /// Merge conservative camera-cone rejection with connected-air Portal
    /// visibility. Both decisions must run before geometry expansion; either
    /// may defer a band until the camera or source metadata changes.
    fn hidden_mesh_bands(
        &self,
        candidates: &BTreeSet<(ChunkPos, i32)>,
    ) -> BTreeSet<(ChunkPos, i32)> {
        let mut hidden = frustum_hidden_bands(candidates, self.view);
        if hidden.is_empty() {
            return self.portal_hidden_bands(candidates);
        }
        let visible = candidates.difference(&hidden).copied().collect();
        hidden.extend(self.portal_hidden_bands(&visible));
        hidden
    }

    /// A skipped GPU band is not a discarded or finished Section. Promote it
    /// as soon as the camera crosses into a different air-connected region,
    /// or an adjacent decoded column reveals a previously unknown opening.
    fn promote_visible_bands(&mut self) {
        if self.deferred_bands.is_empty() {
            return;
        }
        let still_hidden = self.hidden_mesh_bands(&self.deferred_bands);
        let visible = self
            .deferred_bands
            .difference(&still_hidden)
            .copied()
            .collect::<Vec<_>>();
        for (pos, band) in visible {
            self.deferred_bands.remove(&(pos, band));
            if self.cache.contains_key(&pos) {
                self.mark_bands_changed(pos, (band, band));
            }
        }
    }

    fn mesh_targets(
        &mut self,
        tx: &SyncSender<ChunkServiceEvent>,
        loaded: &[ChunkPos],
        scope: MeshTargetScope,
    ) {
        self.mesh_target_bands(tx, loaded, scope, None);
    }

    fn mesh_target_bands(
        &mut self, tx: &SyncSender<ChunkServiceEvent>, loaded: &[ChunkPos],
        scope: MeshTargetScope, edited_bands: Option<(i32, i32)>,
    ) {
        // Keep hot material metadata across every Section in this mesh wave,
        // not beyond it. Texture eviction and lighting mode changes therefore
        // continue to follow the existing Worker-owned resource lifecycle.
        self.face_material_cache.clear();
        let trace = trace_timings();
        let mut rehydrate_time = Duration::ZERO;
        let mut send_wait_time = Duration::ZERO;
        let mut texture_lookup_time = Duration::ZERO;
        let mut texture_read_time = Duration::ZERO;
        let mut texture_decode_time = Duration::ZERO;
        let targets = mesh_target_positions(loaded, scope, |_, neighbor| {
            self.cache.contains_key(neighbor) && !self.deferred_columns.contains(neighbor)
        });
        let (center_x, center_z) = self.view_center_chunk();
        let priority_targets = loaded
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let mut targets = targets.into_iter().collect::<Vec<_>>();
        if scope == MeshTargetScope::ChangedOnly {
            // The foreground scheduler already chose this bounded wave.
            // Keep its camera-first order through face conversion and publication.
            targets.sort_by_key(|pos| loaded.iter().position(|target| target == pos));
        } else {
            targets.sort_by_key(|pos| {
                mesh_target_priority(
                    *pos,
                    &priority_targets,
                    (center_x, center_z),
                    self.view.forward_xz,
                )
            });
        }
        // Preflight against already decoded Probe visibility BEFORE reading
        // discarded Sections back from LevelDB. In particular, a fully sealed
        // underground column does not need any DB rehydration, texture lookup,
        // biome work or GPU mesh until its portal becomes reachable.
        let mut mesh_deltas = BTreeMap::new();
        for &pos in &targets {
            if let Some(bands) = self.mesh_deltas.remove(&pos) {
                mesh_deltas.insert(pos, bands);
            }
        }
        let early_candidates = targets
            .iter()
            .filter_map(|pos| self.cache.get(pos).map(|chunk| (pos, &chunk.probe)))
            .flat_map(|(&pos, probe)| {
                probe
                    .subchunks
                    .keys()
                    .map(move |&y| (pos, i32::from(y).div_euclid(4)))
            })
            .collect::<BTreeSet<_>>();
        let early_hidden = self
            .hidden_mesh_bands(&early_candidates)
            .into_iter()
            .filter(|(pos, _)| !self.retained_invalidated.contains(pos))
            .collect::<BTreeSet<_>>();
        let fully_hidden = fully_hidden_mesh_columns(&early_candidates, &early_hidden);
        if !fully_hidden.is_empty() {
            self.deferred_bands.extend(early_hidden.iter().copied());
            targets.retain(|pos| !fully_hidden.contains(pos));
            if trace {
                eprintln!(
                    "world3d db_rehydrate_skip gen={} fully_hidden_columns={} pending_bands={}",
                    self.view.generation,
                    fully_hidden.len(),
                    self.deferred_bands.len(),
                );
            }
        }
        if targets.is_empty() {
            return;
        }
        let dimension = self.view.dimension;
        let mut local_positions = BTreeSet::new();
        for pos in &targets {
            local_positions.insert(*pos);
            for (dx, dz) in CHUNK_NEIGHBOR_OFFSETS {
                local_positions.insert(ChunkPos {
                    x: pos.x + dx,
                    z: pos.z + dz,
                    dimension,
                });
            }
        }
        let bounds = bounds_for_positions(dimension, local_positions.iter().copied());
        let Some(bounds) = bounds else {
            return;
        };
        let generation = self.view.generation;
        let mesh_started = Instant::now();
        if trace_verbose() {
            eprintln!(
                "world3d worker: mesh start targets={} cache={}",
                targets.len(),
                self.cache.len()
            );
        }
        let mut builder = bedrock_scene::SceneBuilder::new_stream(bounds);
        builder.set_ambient_occlusion(self.lighting.is_lit());
        let mut boundary_hits = 0usize;
        let target_set = targets.iter().copied().collect::<HashSet<_>>();
        // Rehydrating each discarded target separately serializes world queries and block
        // collection. Reuse the normal parallel batch loader while keeping cached metadata
        // and neighbor-only boundary summaries owned by the original entries.
        // A non-target neighbour with a retained boundary summary already
        // supplies its seam classification to insert_stream_boundary below.
        // A deferred neighbor without a retained boundary is still a known,
        // loaded column. Rehydrate it for seam classification even if its own
        // GPU mesh remains deferred; retain existing compact boundaries.
        let rehydrate_positions = local_positions
            .iter()
            .copied()
            .filter(|pos| {
                self.cache.get(pos).is_some_and(|chunk| {
                    mesh_neighbor_hydration_required(
                        target_set.contains(pos),
                        chunk.blocks.is_some(),
                        chunk.boundary.is_some(),
                    ) || unexpanded_rehydration_required(
                        *pos,
                        target_set.contains(pos),
                        &chunk.unexpanded_bands,
                        &self.deferred_bands,
                    )
                })
            })
            .collect::<Vec<_>>();
        // The previous second pass reloaded every neighbour with a cached
        // boundary, even though the builder immediately chose that boundary
        // and never consumed the newly fetched block data. Keep those
        // accurate cached summaries resident and skip redundant I/O.
        let mut rehydrated = if rehydrate_positions.is_empty() {
            HashMap::new()
        } else {
            let started = Instant::now();
            // The probe still owns the decoded palettes and packed indices.
            // Mesh eviction only discarded models. Fetch auxiliary records
            // again, but never re-read the same subchunk for a LOD change.
            let resident = rehydrate_positions
                .iter()
                .filter_map(|&pos| self.resident_sections(pos).map(|read| (pos, read)))
                .collect();
            let loaded = self.load_batch_with_sections(&rehydrate_positions, resident);
            if trace {
                rehydrate_time += started.elapsed();
            }
            loaded.chunks.into_iter().collect::<HashMap<_, _>>()
        };
        // A deferred neighbor can be parsed for a newly visible seam before
        // it is itself renderable. Do not promote it to a GPU mesh here: its
        // opaque-block snapshot only supplies neighbor face decisions.
        for pos in local_positions {
            if !target_set.contains(&pos)
                && !self
                    .cache
                    .get(&pos)
                    .is_some_and(|chunk| !chunk.unexpanded_bands.is_empty())
            {
                // A neighboring full column is needed for occupancy and AO
                // decisions, not for its complete model/texture expansion.
                // Build its compact halo once and keep the original blocks
                // resident for its own later mesh wave. This also prevents
                // repeated full-column remove/reinsert across wavefronts.
                let boundary = self.cache.get_mut(&pos).and_then(|chunk| {
                    if chunk.boundary.is_none()
                        && let Some(blocks) = chunk.blocks.as_mut()
                    {
                        chunk.boundary = Some(Arc::new(blocks.boundary_snapshot()));
                    }
                    chunk.boundary.clone()
                });
                if let Some(boundary) = boundary {
                    builder.insert_stream_boundary(pos, boundary);
                    boundary_hits += 1;
                    continue;
                }
            }
            let Some(mut chunk) = self.cache.remove(&pos) else {
                continue;
            };
            let reload_incomplete =
                !chunk.unexpanded_bands.is_empty() && rehydrate_positions.contains(&pos);
            let retained_partial = if reload_incomplete {
                chunk.blocks.take()
            } else {
                None
            };
            let blocks = match if reload_incomplete {
                None
            } else {
                chunk.blocks.take()
            } {
                Some(blocks) => blocks,
                None => match rehydrated.remove(&pos).unwrap_or(Ok(None)) {
                    Ok(Some(mut loaded)) => {
                        let Some(blocks) = loaded.blocks.take() else {
                            self.cache.insert(pos, chunk);
                            continue;
                        };
                        // A metadata-only column has no materialized frames or
                        // certified portal blockers yet. Adopt the full probe
                        // and frame-display metadata at its first real mesh
                        // build. Already meshed columns get a fresh immutable
                        // probe after a rehydration, too.
                        chunk.probe = loaded.probe;
                        chunk.version = loaded.version;
                        chunk.state_version = loaded.state_version;
                        chunk.frame_displays = loaded.frame_displays;
                        chunk.unexpanded_bands = loaded.unexpanded_bands;
                        blocks
                    }
                    Ok(None) => {
                        chunk.blocks = retained_partial;
                        self.cache.insert(pos, chunk);
                        continue;
                    }
                    Err(error) => {
                        self.last_error = Some(error);
                        self.failed_chunks = self.failed_chunks.saturating_add(1);
                        chunk.blocks = retained_partial;
                        self.cache.insert(pos, chunk);
                        continue;
                    }
                },
            };
            builder.insert_stream_chunk(pos, blocks);
            // Stash non-mesh metadata so it can be restored after the builder drains blocks.
            self.probe_stash.insert(
                pos,
                (
                    chunk.probe,
                    chunk.version,
                    chunk.state_version,
                    chunk.faces,
                    chunk.frame_displays,
                    chunk.unexpanded_bands,
                ),
            );
        }
        // Test Section reachability before material/texture/GPU conversion.
        // The candidate set is built from decoded 16-block subchunk keys,
        // so not-yet-meshed Sections can be culled without allocating a Mesh.
        let mut prospective_bands = BTreeSet::new();
        for &pos in &targets {
            if let Some((probe, _, _, _, _, _)) = self.probe_stash.get(&pos) {
                for &subchunk in probe.subchunks.keys() {
                    prospective_bands.insert((pos, i32::from(subchunk).div_euclid(4)));
                }
            }
        }
        let hidden_bands = if rehydrate_positions.is_empty() {
            // All Probes were already authoritative when the preflight ran.
            // Do not traverse the same large portal graph twice in one wave.
            early_hidden
                .intersection(&prospective_bands)
                .copied()
                .collect()
        } else {
            // Newly hydrated Probes may certify additional wall cells.
            self.hidden_mesh_bands(&prospective_bands)
                .into_iter()
                .filter(|(pos, _)| !self.retained_invalidated.contains(pos))
                .collect::<BTreeSet<_>>()
        };
        // Record the full plan, not just Sections that survived face
        // generation. Otherwise a fully skipped GPU band could never be
        // promoted when its cave portal becomes reachable.
        self.deferred_bands.extend(hidden_bands.iter().copied());
        if trace && !hidden_bands.is_empty() {
            eprintln!(
                "world3d portal_mesh_skip gen={} targets={} hidden_bands={}",
                self.view.generation,
                targets.len(),
                hidden_bands.len(),
            );
        }
        self.last_stage_ms = u64::try_from(mesh_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut face_elapsed = Duration::ZERO;
        let mut convert_elapsed = Duration::ZERO;
        let mut face_count = 0usize;
        let mut pass_faces = [0usize; 6];
        let mut completed_sections = BTreeMap::<ChunkPos, Vec<i32>>::new();
        let mut retained_sections = BTreeMap::<ChunkPos, Vec<Arc<World3dChunkMesh>>>::new();
        let mut failed_sections = BTreeSet::new();
        let mut completed_modes = HashMap::new();
        let mut reused_sections = 0usize;
        let coarse_targets = targets
            .iter()
            .copied()
            .filter(|pos| {
                coarse_lod_for_view(
                    *pos,
                    self.view,
                    self.detail_distance,
                    self.lod_modes.get(pos) == Some(&true),
                )
            })
            .collect::<HashSet<_>>();
        // Only reuse untouched height bands for previously published, unchanged cube-only
        // neighbors. Models and edit invalidations can affect geometry beyond this range.
        let mut partial_bands = HashMap::<ChunkPos, Vec<(i32, i32)>>::new();
        let light_started = Instant::now();
        let light_fields = self.build_light_fields(&targets);
        if trace && light_started.elapsed() >= Duration::from_millis(1) {
            let reused = light_fields
                .iter()
                .filter(|(pos, light)| {
                    light.as_ref().ok().is_some_and(|light| {
                        self.light_fields
                            .get(pos)
                            .is_some_and(|old| Arc::ptr_eq(old, light))
                    })
                })
                .count();
            eprintln!(
                "world3d light gen={} fields={} reused={} solve_ms={:.2}",
                self.view.generation,
                light_fields.len(),
                reused,
                light_started.elapsed().as_secs_f64() * 1000.
            );
        }
        if scope == MeshTargetScope::WithNeighbors {
            for &pos in &targets {
                if priority_targets.contains(&pos)
                    || self.dirty_meshes.contains(&pos)
                    || self.retained_invalidated.contains(&pos)
                    || self.lod_modes.get(&pos) != Some(&false)
                    || coarse_targets.contains(&pos)
                    || !builder.stream_is_plain_opaque(pos)
                    || self
                        .probe_stash
                        .get(&pos)
                        .is_none_or(|entry| !entry.4.is_empty())
                {
                    continue;
                }
                let mut bands = Vec::new();
                let mut safe = true;
                for &source in loaded.iter().filter(|&&source| {
                    source != pos
                        && (i64::from(source.x) - i64::from(pos.x)).abs() <= 1
                        && (i64::from(source.z) - i64::from(pos.z)).abs() <= 1
                }) {
                    if self.retained_invalidated.contains(&source)
                        || self.lod_modes.get(&source) == Some(&true)
                        || coarse_targets.contains(&source)
                    {
                        safe = false;
                        break;
                    }
                    let Some((min_y, max_y)) = builder.stream_height_range(source) else {
                        safe = false;
                        break;
                    };
                    bands.push(neighbor_affected_bands(min_y, max_y));
                }
                if let Some(Ok(light)) = light_fields.get(&pos) {
                    bands.extend(light.changed_bands(self.light_fields.get(&pos).map(Arc::as_ref)));
                } else if self.lighting.is_lit() {
                    safe = false;
                }
                if safe && !bands.is_empty() {
                    partial_bands.insert(pos, bands);
                }
            }
        }
        if scope == MeshTargetScope::ChangedOnly && edited_bands.is_none() {
            for (pos, mut bands) in mesh_deltas {
                if bands.is_empty()
                    || self.lod_modes.get(&pos) != Some(&coarse_targets.contains(&pos))
                    || !self.probe_stash.contains_key(&pos)
                    || self.retained_invalidated.contains(&pos)
                {
                    continue;
                }
                if let Some(Ok(light)) = light_fields.get(&pos) {
                    bands.extend(light.changed_bands(self.light_fields.get(&pos).map(Arc::as_ref)));
                } else if self.lighting.is_lit() {
                    continue;
                }
                partial_bands.insert(pos, bands);
            }
        }
        if let Some(bands) = edited_bands {
            for &pos in &targets { partial_bands.insert(pos, vec![bands]); }
        }
        for (&pos, bands) in &partial_bands {
            let keep = self.published_sections.range((pos, i32::MIN)..=(pos, i32::MAX))
                .filter(|((_, band), _)| !bands.iter().any(|&(min, max)| (min..=max).contains(band)))
                .filter_map(|(_, mesh)| mesh.upgrade()).collect::<Vec<_>>();
            reused_sections += keep.len();
            completed_sections.insert(pos, keep.iter().map(|mesh| mesh.section_y).collect());
            retained_sections.insert(pos, keep);
        }
        let selections = partial_bands
            .iter()
            .map(|(&pos, bands)| {
                (
                    pos,
                    bedrock_scene::stream::BandSelection {
                        affected: bands.clone(),
                        retained: completed_sections
                            .get(&pos)
                            .into_iter()
                            .flatten()
                            .copied()
                            .collect(),
                        band_height: MESH_BAND_BLOCKS,
                    },
                )
            })
            .collect::<FxHashMap<_, _>>();
        let (first, remaining) = targets.split_at(targets.len().min(4));
        for batch in std::iter::once(first).chain(remaining.chunks(8)) {
            let face_started = Instant::now();
            let (coarse, fine): (Vec<_>, Vec<_>) = batch
                .iter()
                .copied()
                .partition(|pos| coarse_targets.contains(pos));
            let mut gpu_targets = fine
                .iter()
                .copied()
                .filter(|pos| {
                    self.probe_stash
                        .get(pos)
                        .is_some_and(|(_, _, _, _, frames, _)| frames.is_empty())
                })
                .collect::<FxHashSet<_>>();
            let mut gpu_bands = HashMap::new();
            let mut gpu_sections = Vec::new();
            for pos in gpu_targets.clone() {
                let skipped = hidden_bands
                    .iter()
                    .filter_map(|(candidate, band)| (*candidate == pos).then_some(*band))
                    .collect::<BTreeSet<_>>();
                let Some(bands) =
                    builder.gpu_cube_bands_skipping(pos, selections.get(&pos), &skipped)
                else {
                    gpu_targets.remove(&pos);
                    continue;
                };
                for mut band in bands {
                    let faces = std::mem::take(&mut band.faces);
                    gpu_sections.push((pos, band.section_y, faces));
                    gpu_bands.insert((pos, band.section_y), band);
                }
            }
            let mut faces = builder.build_stream_faces(
                &fine,
                bedrock_scene::stream::StreamFaceOptions {
                    selections: Some(&selections),
                    gpu_cubes: Some(&gpu_targets),
                    hidden_bands: Some(&hidden_bands),
                    ..Default::default()
                },
            );
            if !coarse.is_empty() {
                faces.extend(builder.build_stream_surface_faces(&coarse, &hidden_bands));
            }
            for pos in &fine {
                completed_modes.insert(*pos, false);
            }
            for pos in &coarse {
                completed_modes.insert(*pos, true);
            }
            face_elapsed += face_started.elapsed();
            face_count += faces.iter().map(|chunk| chunk.faces.len()).sum::<usize>();
            if trace_verbose() {
                for face in faces.iter().flat_map(|chunk| &chunk.faces) {
                    let pass = match face.pass {
                        bedrock_scene::stream::StreamPass::Opaque => 0,
                        bedrock_scene::stream::StreamPass::DetailOpaque => 1,
                        bedrock_scene::stream::StreamPass::Glass => 2,
                        bedrock_scene::stream::StreamPass::DetailGlass => 3,
                        bedrock_scene::stream::StreamPass::Water => 4,
                        bedrock_scene::stream::StreamPass::Lava => 5,
                    };
                    pass_faces[pass] += 1;
                }
            }
            let convert_started = Instant::now();
            let mut pending_sections = Vec::new();
            for (pos, section, faces) in gpu_sections {
                if let Some((probe, _, _, _, _, _)) = self.probe_stash.get(&pos) {
                    completed_sections.entry(pos).or_default();
                    pending_sections.push((pos, section, faces, probe.clone()));
                }
            }
            for mut chunk_faces in faces {
                if !targets.contains(&chunk_faces.pos) {
                    continue;
                }
                let Some((probe, _, _, _, frame_displays, _)) =
                    self.probe_stash.get(&chunk_faces.pos)
                else {
                    continue;
                };
                let probe = Arc::clone(probe);
                // A map inside an item frame uses a flat model: keep the map quad and drop the frame's
                // raised border geometry so the map cannot clip through it.
                let map_frames = frame_displays
                    .iter()
                    .filter(|display| display.is_map())
                    .map(|display| display.position())
                    .collect::<Vec<_>>();
                if !map_frames.is_empty() {
                    chunk_faces
                        .faces
                        .retain(|face| !map_frames.iter().any(|pos| face_inside_block(face, *pos)));
                }
                chunk_faces
                    .faces
                    .extend(frame_displays.iter().map(FrameDisplay::face));
                let intern_started = Instant::now();
                intern_face_materials(&mut chunk_faces.faces);
                let intern_time = intern_started.elapsed();
                let faces_built = chunk_faces.faces.len();
                let sections =
                    partition_section_faces(chunk_faces.pos, chunk_faces.faces, self.view);
                for (section_y, faces) in sections {
                    if let Some((_, _, existing, _)) =
                        pending_sections.iter_mut().find(|(pos, section, _, _)| {
                            *pos == chunk_faces.pos && *section == section_y
                        })
                    {
                        existing.extend(faces);
                    } else {
                        pending_sections.push((chunk_faces.pos, section_y, faces, probe.clone()));
                    }
                }
                if trace && intern_time >= Duration::from_millis(250) {
                    eprintln!(
                        "world3d slow_intern ts={} pos={},{} faces={} intern_ms={}",
                        trace_timestamp_ms(),
                        chunk_faces.pos.x,
                        chunk_faces.pos.z,
                        faces_built,
                        intern_time.as_millis(),
                    );
                }
                self.dirty_meshes.remove(&chunk_faces.pos);
                completed_sections.entry(chunk_faces.pos).or_default();
            }
            pending_sections.sort_by_key(|(pos, section_y, _, _)| {
                let column = if scope == MeshTargetScope::ChangedOnly {
                    batch.iter().position(|target| target == pos).unwrap_or(usize::MAX)
                } else {
                    0
                };
                // At distance the top occupied band is the first visible
                // silhouette, even when the camera is below a high plateau.
                let distant = (f64::from(pos.x) * 16. + 8. - self.view.camera[0])
                    .abs()
                    .max((f64::from(pos.z) * 16. + 8. - self.view.camera[2]).abs())
                    > 80.;
                let surface = distant
                    && self.view.camera[1] >= f64::from(TERRAIN_REFERENCE_Y)
                    && builder
                        .stream_height_range(*pos)
                        .is_some_and(|(_, top)| top.div_euclid(MESH_BAND_BLOCKS) == *section_y);
                (
                    column,
                    !surface,
                    section_priority(*pos, *section_y, self.view),
                )
            });
            if scope == MeshTargetScope::ChangedOnly && batch.len() > 1 {
                // Publish the nearest visible band of each column before
                // sending the remaining vertical stack. Preserve camera and
                // terrain-focus priority within each wave.
                let mut first = FxHashSet::default();
                let mut front = 0;
                for i in 0..pending_sections.len() {
                    let (pos, band, _, _) = &pending_sections[i];
                    if !hidden_bands.contains(&(*pos, *band)) && first.insert(*pos) {
                        pending_sections[front..=i].rotate_right(1);
                        front += 1;
                    }
                }
            }
            for (&pos, light) in &light_fields {
                if let Ok(light) = light {
                    self.light_fields.insert(pos, light.clone());
                }
            }
            for (pos, section_y, mut faces, probe) in pending_sections {
                if hidden_bands.contains(&(pos, section_y))
                    && !self.retained_invalidated.contains(&pos)
                {
                    self.deferred_bands.insert((pos, section_y));
                    continue;
                }
                self.deferred_bands.remove(&(pos, section_y));
                if partial_bands.get(&pos).is_some_and(|bands| {
                    !bands
                        .iter()
                        .any(|&(min, max)| (min..=max).contains(&section_y))
                        && self
                            .published_sections
                            .get(&(pos, section_y))
                            .and_then(Weak::upgrade)
                            .is_some()
                }) {
                    continue;
                }
                let build_started = Instant::now();
                if self.lighting != super::rendering::LightingMode::Vanilla {
                    for face in &mut faces {
                        face.shade = 1.;
                    }
                }
                if !self.lighting.is_lit() {
                    for face in &mut faces {
                        face.ambient_light = [1.; 4];
                    }
                }
                let light = light_fields
                    .get(&pos)
                    .ok_or_else(|| "光照结果缺失".to_string())
                    .and_then(|value| value.as_ref().map_err(Clone::clone));
                let mesh_result = if !self.lighting.is_lit() {
                    if let Some(band) = gpu_bands.remove(&(pos, section_y)) {
                        self.build_gpu_cube_mesh(pos, band, &faces, None)
                    } else {
                        self.build_static_gpu_mesh(pos, section_y, &faces, None)
                    }
                } else if let Some(band) = gpu_bands.remove(&(pos, section_y)) {
                    match light {
                        Ok(light) => self.build_gpu_cube_mesh(pos, band, &faces, Some(light)),
                        Err(error) => Err(error.clone()),
                    }
                } else {
                    match light {
                        Ok(light) => {
                            self.build_static_gpu_mesh(pos, section_y, &faces, Some(light))
                        }
                        Err(error) => Err(error.clone()),
                    }
                };
                if trace {
                    texture_lookup_time += self.resolver_time;
                    texture_read_time += self.texture_read_time;
                    texture_decode_time += self.texture_decode_time;
                }
                match mesh_result {
                    Ok(Some(mesh)) => {
                        if let Some(sections) = completed_sections.get_mut(&pos) {
                            sections.push(section_y);
                        }
                        let mut mesh = Arc::new(mesh);
                        let key = (pos, section_y);
                        let previous =
                            self.revisit_cache.get(&key).cloned().or_else(|| {
                                self.published_sections.get(&key).and_then(Weak::upgrade)
                            });
                        if let Some(old) = previous
                            .as_ref()
                            .filter(|old| same_chunk_render_geometry(old, &mesh))
                        {
                            // A revisit-cache hit can survive removal of the weak
                            // published index. Restore it for face accounting,
                            // partial re-meshes and future neighbour lookups.
                            let resident = self
                                .published_sections
                                .insert(key, Arc::downgrade(old))
                                .is_some_and(|weak| weak.ptr_eq(&Arc::downgrade(old)));
                            reused_sections += 1;
                            if resident {
                                retained_sections.entry(pos).or_default().push(old.clone());
                            } else {
                                // A revisit hit is cached on the worker only. Publish it
                                // in wave order, before newly built underground sections.
                                let payload = World3dChunkPayload {
                                    lighting: self.lighting,
                                    generation,
                                    mesh: old.clone(),
                                    probe,
                                };
                                send_wait_time +=
                                    send_mesh_event(tx, ChunkServiceEvent::Chunk(payload));
                            }
                        } else {
                            if let Some(old) = previous.as_ref() {
                                // Occluder-only Section deltas must not retire
                                // or regenerate already resident GPU geometry.
                                reuse_section_gpu_mesh(old, &mut mesh);
                            }
                            self.published_sections.insert(key, Arc::downgrade(&mesh));
                            const REVISIT_CACHE_CAPACITY: usize = 1024;
                            if self.revisit_cache.insert(key, mesh.clone()).is_none() {
                                self.revisit_order.push_back(key);
                            }
                            while self.revisit_cache.len() > REVISIT_CACHE_CAPACITY {
                                let Some(oldest) = self.revisit_order.pop_front() else {
                                    break;
                                };
                                self.revisit_cache.remove(&oldest);
                            }
                            let payload = World3dChunkPayload {
                                lighting: self.lighting,
                                generation,
                                mesh,
                                probe,
                            };
                            send_wait_time += send_mesh_event(tx, ChunkServiceEvent::Chunk(payload));
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        failed_sections.insert(pos);
                        self.failed_chunks = self.failed_chunks.saturating_add(1);
                        self.last_error = Some(error.clone());
                        let _ = tx.send(ChunkServiceEvent::Fatal { error });
                    }
                }
                if trace && build_started.elapsed() >= Duration::from_millis(250) {
                    eprintln!(
                        "world3d slow_section ts={} pos={},{} section_y={} faces={} build_ms={} tex_lookup_ms={} tex_read_ms={} tex_decode_ms={}",
                        trace_timestamp_ms(),
                        pos.x,
                        pos.z,
                        section_y,
                        faces.len(),
                        build_started.elapsed().as_millis(),
                        self.resolver_time.as_millis(),
                        self.texture_read_time.as_millis(),
                        self.texture_decode_time.as_millis(),
                    );
                }
            }
            convert_elapsed += convert_started.elapsed();
        }
        let mut completions = Vec::new();
        let mut retained_deferred = 0usize;
        for pos in targets.iter().copied() {
            if failed_sections.contains(&pos) {
                continue;
            }
            if let Some(probe) = self.probe_stash.get(&pos).map(|entry| Arc::clone(&entry.0)) {
                if let Some(coarse) = completed_modes.get(&pos) {
                    self.lod_modes.insert(pos, *coarse);
                }
                self.retained_invalidated.remove(&pos);
                let mut sections = completed_sections.remove(&pos).unwrap_or_default();
                let mut retained = retained_sections.remove(&pos).unwrap_or_default();
                // A camera change can expose a deferred band before this
                // completion reaches the UI, including during LOD transitions.
                // Only keep explicitly deferred bands, never absent geometry.
                retained_deferred += retain_deferred_sections(
                    pos,
                    &hidden_bands,
                    &self.published_sections,
                    &mut sections,
                    &mut retained,
                );
                let faces = sections
                    .iter()
                    .filter_map(|band| {
                        self.published_sections
                            .get(&(pos, *band))
                            .and_then(Weak::upgrade)
                    })
                    .fold(0usize, |total, mesh| total.saturating_add(mesh.faces));
                if let Some(cached) = self.probe_stash.get_mut(&pos) {
                    cached.3 = faces;
                }
                forget_published_sections(&mut self.published_sections, pos, &sections);
                completions.push(World3dChunkCompletion {
                    generation,
                    lights: self
                        .light_fields
                        .get(&pos)
                        .map_or_else(|| Arc::from([]), |field| field.sources.clone()),
                    lighting: self.lighting,
                    pos,
                    sections,
                    retained_meshes: retained,
                    probe,
                });
            }
        }
        if trace && retained_deferred != 0 {
            eprintln!(
                "world3d deferred_meshes_retained gen={generation} sections={retained_deferred}"
            );
        }
        // Completion certifies the edge for local edits. Both builders
        // already saw every cached neighbour, even if they ran in separate
        // waves. Scheduling another remesh here would repeat the same work.
        for completion in &completions {
            let pos = completion.pos;
            for (dx, dz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let neighbour = ChunkPos { x: pos.x + dx, z: pos.z + dz, ..pos };
                if self.cache.contains_key(&neighbour) || self.probe_stash.contains_key(&neighbour) {
                    record_boundary_pair(&mut self.boundary_pairs, pos, neighbour);
                }
            }
        }
        send_wait_time += send_mesh_event(tx, ChunkServiceEvent::Completed(completions));
        self.last_face_ms = u64::try_from(face_elapsed.as_millis()).unwrap_or(u64::MAX);
        if trace_verbose() {
            eprintln!("world3d worker: face passes {pass_faces:?}");
        }
        for (pos, blocks) in builder.take_stream_chunks() {
            let Some((probe, version, state_version, faces, frame_displays, unexpanded_bands)) =
                self.probe_stash.remove(&pos)
            else {
                continue;
            };
            let bytes = blocks.estimated_cpu_bytes();
            self.cache.insert(
                pos,
                CachedChunk {
                    blocks: Some(blocks),
                    boundary: None,
                    frame_displays,
                    probe,
                    bytes,
                    version,
                    state_version,
                    faces,
                    unexpanded_bands,
                },
            );
        }
        self.probe_stash.clear();
        self.promote_visible_bands();
        let positions = surrounded_chunk_candidates(loaded, |pos| self.cache.contains_key(&pos));
        for pos in positions {
            if let Some(chunk) = self.cache.get_mut(&pos) {
                if chunk.faces > 0 {
                    chunk.discard_blocks();
                }
            }
        }
        self.last_convert_ms = u64::try_from(convert_elapsed.as_millis()).unwrap_or(u64::MAX);
        self.last_mesh_targets = targets.len();
        self.last_reused_sections = reused_sections;
        self.last_boundary_hits = boundary_hits;
        self.last_rehydrate_ms = u64::try_from(rehydrate_time.as_millis()).unwrap_or(u64::MAX);
        self.last_send_wait_ms = u64::try_from(send_wait_time.as_millis()).unwrap_or(u64::MAX);
        self.last_texture_lookup_ms =
            u64::try_from(texture_lookup_time.as_millis()).unwrap_or(u64::MAX);
        self.last_texture_read_ms =
            u64::try_from(texture_read_time.as_millis()).unwrap_or(u64::MAX);
        self.last_texture_decode_ms =
            u64::try_from(texture_decode_time.as_millis()).unwrap_or(u64::MAX);
        if trace && scope == MeshTargetScope::ChangedOnly {
            eprintln!(
                "world3d remesh ts={} gen={} targets={} faces={} reused_sections={} boundary_hits={} total_ms={} rehydrate_ms={} face_ms={} convert_ms={} send_wait_ms={}",
                trace_timestamp_ms(),
                generation,
                targets.len(),
                face_count,
                reused_sections,
                boundary_hits,
                mesh_started.elapsed().as_millis(),
                rehydrate_time.as_millis(),
                face_elapsed.as_millis(),
                convert_elapsed.as_millis(),
                send_wait_time.as_millis(),
            );
        }
        if trace_verbose() {
            eprintln!(
                "world3d worker: mesh {} target chunks, {} faces, faces_ms={} convert_ms={} cache_chunks={}",
                targets.len(),
                face_count,
                face_elapsed.as_millis(),
                convert_elapsed.as_millis(),
                self.cache.len()
            );
        }
        self.face_material_cache.clear();
    }

    fn batch_load_options(&self, count: usize) -> ChunkLoadOptions {
        let (center_x, center_z) = self.view_center_chunk();
        let mut options = self.chunk_load_options();
        let workers = count.min(
            std::thread::available_parallelism()
                .map_or(4, |n| n.get())
                .min(8),
        );
        options.threading = WorldThreadingOptions::Fixed(workers);
        options.priority = ChunkLoadPriority::DistanceFrom {
            chunk_x: center_x,
            chunk_z: center_z,
        };
        options
    }

    // The packed index words are shared Bytes. On promotion, only fetch
    // heights below the previous cutoff, retaining the published mesh until
    // the replacement has been built.
    fn resident_sections(&self, pos: ChunkPos) -> Option<ReadSubchunks> {
        let probe = &self.cache.get(&pos)?.probe;
        let requested = match self.partial_columns.get(&pos) {
            Some(&floor) => (floor..=19).collect(),
            None => probe.subchunks.keys().copied().collect(),
        };
        Some(ReadSubchunks {
            requested,
            present: probe
                .subchunks
                .iter()
                .map(|(&y, entry)| (y, entry.subchunk.clone()))
                .collect(),
        })
    }

    // Editing must observe the new LevelDB snapshot, including changes
    // within a previously cached, fully materialized column.
    fn load_batch(&mut self, positions: &[ChunkPos]) -> LoadedChunkBatch {
        self.load_batch_with_sections(positions, BTreeMap::new())
    }

    fn load_batch_with_sections(
        &mut self,
        positions: &[ChunkPos],
        resident: BTreeMap<ChunkPos, ReadSubchunks>,
    ) -> LoadedChunkBatch {
        let sections = positions
            .iter()
            .filter_map(|&pos| {
                let floor = *self.partial_columns.get(&pos)?;
                self.visibility_index
                    .sections(pos, floor)
                    .map(|ys| (pos, ys))
            })
            .collect();
        load_batch_from_world(
            &self.biome_borders,
            &self.world,
            &self.models,
            positions,
            self.batch_load_options(positions.len()),
            None,
            None,
            resident,
            &sections,
        )
    }

    fn load_chunk(&mut self, pos: ChunkPos) -> Result<Option<CachedChunk>, String> {
        let started = Instant::now();
        let data = self
            .world
            .load_render_chunk(pos, self.chunk_load_options())
            .map_err(|error| format!("读取区块 {},{} 失败：{error}", pos.x, pos.z))?;
        let trace = trace_verbose();
        let biome_blend = blend_biomes(
            &self.world,
            std::slice::from_ref(&data),
            &self.biome_borders,
            None,
        )?;
        let chunk = collect_cached_chunk(
            data,
            self.models.as_ref(),
            trace,
            Some(&biome_blend),
            &BTreeSet::new(),
            None,
        )?;
        if trace {
            eprintln!(
                "world3d worker: load_chunk {},{} total_ms={}",
                pos.x,
                pos.z,
                started.elapsed().as_millis()
            );
        }
        Ok(chunk)
    }

    /// Detail-only Sections (stairs, plants, signs and arbitrary model faces)
    /// share the same GPU resident path as cube Sections. Decode materials and
    /// templates directly; do not build a CPU Mesh then unpack it into the
    /// same GPU templates. CPU fallback remains lazy in VoxelMeshSource.
    fn build_static_gpu_mesh(
        &mut self,
        pos: ChunkPos,
        section_y: i32,
        faces: &[bedrock_scene::stream::StreamFace],
        light: Option<&lighting::ChunkLighting>,
    ) -> Result<Option<World3dChunkMesh>, String> {
        let mut templates = Vec::with_capacity(faces.len());
        let Some(mut output) =
            self.build_chunk_mesh(pos, section_y, faces, Some(&mut templates), 0)?
        else {
            return Ok(None);
        };
        let source = if let Some(light) = light {
            light.static_source_faces(templates)?
        } else {
            gpui_3d::VoxelMeshSource::new(
                [3, 3, 3],
                {
                    let min = templates
                        .iter()
                        .flat_map(|face| face.vertices.iter())
                        .fold(Vec3::new(f32::MAX, f32::MAX, f32::MAX), |min, vertex| {
                            min.min(vertex.position)
                        });
                    Vec3::new(
                        min.x.floor() - 1.0,
                        min.y.floor() - 1.0,
                        min.z.floor() - 1.0,
                    )
                },
                vec![0u32; 27],
                Vec::new(),
            )
            .and_then(|source| source.with_static_faces(templates))
            .map_err(|error| format!("GPU 静态模型输入无效: {error}"))?
        };
        let mesh = Mesh::from_gpu_voxels(source)
            .with_identity(chunk_mesh_id(pos, section_y), self.mesh_generation);
        output.faces = mesh.index_count() / 6;
        output.triangles = output.faces.saturating_mul(2);
        output.mesh = Arc::new(mesh);
        Ok(Some(output))
    }
    fn build_chunk_mesh(
        &mut self,
        pos: ChunkPos,
        section_y: i32,
        faces: &[bedrock_scene::stream::StreamFace],
        mut gpu_templates: Option<&mut Vec<gpui_3d::VoxelFaceTemplate>>,
        template_local_faces: usize,
    ) -> Result<Option<World3dChunkMesh>, String> {
        if faces.is_empty() {
            return Ok(None);
        }
        let gpu_source = gpu_templates.is_some();
        if let Some(templates) = gpu_templates.as_deref_mut() {
            templates.clear();
            templates.reserve(faces.len());
        }
        let build_started = Instant::now();
        let origin = [pos.x * 16, 0, pos.z * 16];
        let mut material_map = FxHashMap::<MaterialSlotKey, usize>::default();
        let mut opaque_proxies = Vec::new();
        let mut materials = Vec::<Arc<Material>>::new();
        let mut bucket_map = FxHashMap::<(i32, usize), usize>::default();
        let mut buckets = Vec::<FaceBucket>::new();
        let mut bucket_material_slots = Vec::<usize>::new();
        let mut used_textures = BTreeMap::<gpui_3d::TextureAssetId, Arc<TextureAsset>>::new();
        let mut chunk_texture_lookup =
            FxHashMap::<(usize, [i32; 3]), FaceMaterialProperties>::default();
        let mut missing_texture_faces = 0usize;
        let trace = trace_verbose();
        let mut missing_materials = BTreeMap::<(&str, [i32; 3]), usize>::new();
        let mut texture_resolve_time = Duration::ZERO;
        self.resolver_time = Duration::ZERO;
        self.texture_read_time = Duration::ZERO;
        self.texture_decode_time = Duration::ZERO;
        self.resolve_chunk_texture_sources(faces);
        let origin_f64 = [
            f64::from(origin[0]),
            f64::from(origin[1]),
            f64::from(origin[2]),
        ];
        for (face_index, face) in faces.iter().enumerate() {
            let material_name = face.material.as_ref();
            let lookup_started = trace.then(Instant::now);
            let properties = chunk_texture_lookup
                .entry((face.material.as_ptr() as usize, face.normal))
                .or_insert_with(|| {
                    // Arc-backed string equality (not just a pointer key)
                    // permits reuse across different chunk face arrays.
                    if let Some(cached) = self
                        .face_material_cache
                        .get(&(Arc::clone(&face.material), face.normal))
                    {
                        return cached.clone();
                    }
                    let resolved = self.resolve_texture(material_name, face.normal);
                    let (mut resolved_texture, mut alpha_content, is_missing) = match resolved {
                        Some((texture, content)) => (Some(texture), content, false),
                        None => (None, TEXTURE_ALPHA_CONTENT_UNKNOWN, true),
                    };
                    // Bind the engine's red/black placeholder instead of an
                    // invisible solid color so unresolved textures stay visible
                    // (and counted) rather than rendering as black faces.
                    if is_missing
                        && let Some((missing, missing_content)) = self
                            .resolver
                            .missing_texture()
                            .and_then(|resolved| self.resolve_texture_path(resolved))
                    {
                        resolved_texture = Some(missing);
                        alpha_content = missing_content;
                    }
                    let [color, normal, mer] =
                        if self.lighting == super::rendering::LightingMode::VibrantPreview {
                            self.resolve_pbr(material_name, face.normal)
                        } else {
                            [None, None, None]
                        };
                    if let Some((color, content)) = color {
                        resolved_texture = Some(color);
                        alpha_content = content;
                    }
                    let tint_mask = material_uses_tint(material_name)
                        && resolved_texture
                            .as_ref()
                            .is_some_and(|texture| self.mesh_assets.is_grayscale_mask(texture));
                    let grass_side_sources = grass_block_side_texture_keys(material_name).and_then(
                        |(dirt_key, overlay_key)| {
                            let (dirt, _) = self.resolve_texture_key(dirt_key)?;
                            let (overlay, _) = self.resolve_texture_key(overlay_key)?;
                            (dirt.dimensions() == overlay.dimensions()).then_some((dirt, overlay))
                        },
                    );
                    let result = FaceMaterialProperties {
                        texture: resolved_texture,
                        normal: normal.map(|(asset, _)| asset),
                        mer: mer.map(|(asset, _)| asset),
                        alpha_content,
                        is_missing,
                        tint_mask,
                        grass_side_sources,
                    };
                    self.face_material_cache
                        .insert((Arc::clone(&face.material), face.normal), result.clone());
                    result
                });
            let mut derived_texture = None;
            let mut uses_tint = properties.tint_mask;
            if face.normal[1] == 0 {
                let composited =
                    properties
                        .grass_side_sources
                        .as_ref()
                        .and_then(|(dirt, overlay)| {
                            self.mesh_assets
                                .composited_grass_side(dirt, overlay, face.color)
                        });
                if let Some(composited) = composited {
                    derived_texture = Some(composited);
                    uses_tint = false;
                } else if is_full_grass_block_side_material(material_name)
                    && let Some(tinted) = self
                        .mesh_assets
                        .tinted_grass_side(properties.texture.as_ref(), face.color)
                {
                    derived_texture = Some(tinted);
                    uses_tint = false;
                }
            }
            // The cauldron liquid sheet is grayscale; bake the water colour into it instead of
            // tinting by the cauldron's own palette colour (grey metal).
            if material_name.ends_with("__mat_cauldron_water")
                && let Some(tinted) = self
                    .mesh_assets
                    .tinted_cauldron_water(derived_texture.as_ref().or(properties.texture.as_ref()))
            {
                derived_texture = Some(tinted);
                uses_tint = false;
            }
            let texture = derived_texture.as_ref().or(properties.texture.as_ref());
            if let Some(started) = lookup_started {
                texture_resolve_time += started.elapsed();
            }
            if properties.is_missing {
                missing_texture_faces = missing_texture_faces.saturating_add(1);
                if trace {
                    *missing_materials
                        .entry((material_name, face.normal))
                        .or_default() += 1;
                }
            }
            if let Some(texture) = texture {
                used_textures
                    .entry(texture.id())
                    .or_insert_with(|| texture.clone());
            }
            for auxiliary in [&properties.normal, &properties.mer].into_iter().flatten() {
                used_textures
                    .entry(auxiliary.id())
                    .or_insert_with(|| auxiliary.clone());
            }
            let alpha_mode = alpha_mode_for_pass(face.pass, properties.alpha_content);
            if (!gpu_source || template_local_faces == 0)
                && alpha_mode == AlphaMode::Opaque
                && let Some(proxy) = occluders::face_proxy(
                    face,
                    origin,
                    if face_index < template_local_faces {
                        MeshCoordinateSpace::TemplateLocal
                    } else {
                        MeshCoordinateSpace::World
                    },
                )
            {
                opaque_proxies.push(proxy);
            }
            let base_color = if texture.is_none() {
                [
                    face.color[0].clamp(0.0, 1.0),
                    face.color[1].clamp(0.0, 1.0),
                    face.color[2].clamp(0.0, 1.0),
                ]
            } else {
                [1.0, 1.0, 1.0]
            };
            let base_color = if material_name.contains("end_portal") {
                // Bedrock's EndPortal material amplifies its dark (RGB~20) luminance texture
                // into a bright animated purple/cyan vortex with a procedural shader. With a
                // static texture we approximate that emissive gain through the Unlit base
                // colour (texture * base), which — unlike packed vertex colours — is not
                // clamped to 0..1 on this path.
                [base_color[0] * 4.5, base_color[1] * 4.0, base_color[2] * 5.0]
            } else {
                base_color
            };
            let key = MaterialSlotKey {
                water: face.pass == bedrock_scene::stream::StreamPass::Water,
                glass: alpha_mode == AlphaMode::Blend
                    && matches!(
                        face.pass,
                        bedrock_scene::stream::StreamPass::Glass
                            | bedrock_scene::stream::StreamPass::DetailGlass
                    ),
                texture: texture.map(|texture| texture.id()),
                normal: properties.normal.as_ref().map(|asset| asset.id()),
                mer: properties.mer.as_ref().map(|asset| asset.id()),
                alpha_mode: alpha_mode as u8,
                double_sided: face_double_sided(face.pass),
                base_color_bits: base_color.map(f32::to_bits),
            };
            let slot = if let Some(index) = material_map.get(&key).copied() {
                index
            } else {
                let shared = self.mesh_assets.material(key, alpha_mode);
                #[cfg(test)]
                if std::env::var("BMCBL_WORLD3D_TEST_MATERIALS").as_deref() == Ok("1") {
                    let alpha = texture.map(|asset| {
                        let pixels =
                            &asset.pixels()[..asset.width() as usize * asset.height() as usize * 4];
                        let mut counts = [0usize; 3];
                        for pixel in pixels.chunks_exact(4) {
                            counts[match pixel[3] {
                                0 => 0,
                                255 => 2,
                                _ => 1,
                            }] += 1;
                        }
                        counts
                    });
                    eprintln!(
                        "world3d material {}",
                        serde_json::json!({
                            "name": material_name,
                            "pass": format!("{:?}", face.pass),
                            "alpha_mode": format!("{alpha_mode:?}"),
                            "alpha_content": format!("{:?}", properties.alpha_content),
                            "surface": format!("{:?}", shared.surface),
                            "tint": uses_tint,
                            "normal": face.normal,
                            "path": self
                                .resolver
                                .texture_for(material_name, face.normal)
                                .map(|t| t.relative_path),
                            "face_color": face.color,
                            "roughness": shared.roughness,
                            "alpha_zero_partial_opaque": alpha,
                        })
                    );
                }
                materials.push(shared);
                let index = materials.len() - 1;
                material_map.insert(key, index);
                index
            };
            let color = face_vertex_color(
                face,
                FaceColorOptions {
                    has_texture: texture.is_some(),
                    uses_tint,
                    alpha_content: properties.alpha_content,
                },
            );
            if let Some(templates) = gpu_templates.as_deref_mut() {
                // Source faces are already in the template/instance/static order
                // provided by the streaming decoder. Keep that order and write
                // only the four materialized template corners. Do NOT construct
                // a full CPU Mesh, index buffer or packed vertex array only to
                // read its vertices back for the GPU compute mesher.
                let material_slot = u32::try_from(slot).map_err(|_| "区块材质过多".to_string())?;
                templates.push(gpui_3d::VoxelFaceTemplate {
                    vertices: face_vertices(
                        face,
                        origin_f64,
                        if face_index < template_local_faces {
                            MeshCoordinateSpace::TemplateLocal
                        } else {
                            MeshCoordinateSpace::World
                        },
                        color,
                    ),
                    material_slot,
                    neighbour: face.normal,
                });
            } else {
                let bucket_index =
                    *bucket_map
                        .entry((face_band_y(face), slot))
                        .or_insert_with(|| {
                            let index = buckets.len();
                            buckets.push(FaceBucket::new());
                            bucket_material_slots.push(slot);
                            index
                        });
                buckets[bucket_index].faces.push((face_index, color));
            }
        }
        if gpu_source {
            // This placeholder is never published: build_gpu_cube_mesh replaces
            // it with Mesh::from_gpu_voxels (or the explicitly requested compact
            // fallback). The material and texture data already have final IDs.
            self.mesh_generation = self.mesh_generation.saturating_add(1);
            let empty = Mesh::from_voxel_quads_without_raycast(
                std::iter::empty::<[Vertex; 4]>(),
                Vec::<MeshPart>::new(),
            )
            .map_err(|error| format!("构造 GPU Section 元数据失败: {error}"))?
            .with_identity(chunk_mesh_id(pos, section_y), self.mesh_generation);
            return Ok(Some(World3dChunkMesh {
                // Detail-only GPU Sections retain the same opaque occluder
                // proxies as the legacy CPU Mesh path. Cube-grid Sections
                // replace these with optimized occluder boxes afterwards.
                occluders: occluders::merge_boxes(opaque_proxies),
                pos,
                section_y,
                origin,
                mesh: Arc::new(empty),
                materials: Arc::from(materials),
                textures: Arc::from(used_textures.into_values().collect::<Vec<_>>()),
                triangles: faces.len().saturating_mul(2),
                faces: faces.len(),
                missing_texture_faces,
            }));
        }
        if buckets.is_empty() {
            return Err("区块网格没有材质".to_string());
        }
        let mut parts = Vec::with_capacity(buckets.len());
        let mut first_index = 0_u32;
        for (bucket_index, bucket) in buckets.iter().enumerate() {
            if bucket.faces.is_empty() {
                continue;
            }
            let index_count = bucket
                .faces
                .len()
                .checked_mul(6)
                .and_then(|count| u32::try_from(count).ok())
                .ok_or_else(|| "区块网格过大".to_string())?;
            parts.push(MeshPart::new(
                first_index,
                index_count,
                u32::try_from(bucket_material_slots[bucket_index])
                    .map_err(|_| "区块材质过多".to_string())?,
            ));
            first_index = first_index
                .checked_add(index_count)
                .ok_or_else(|| "区块网格过大".to_string())?;
        }
        let quads = buckets.into_iter().flat_map(|bucket| {
            bucket.faces.into_iter().map(|(face_index, color)| {
                face_vertices(
                    &faces[face_index],
                    origin_f64,
                    if face_index < template_local_faces {
                        MeshCoordinateSpace::TemplateLocal
                    } else {
                        MeshCoordinateSpace::World
                    },
                    color,
                )
            })
        });
        let bucket_time = build_started.elapsed();
        let part_count = parts.len();
        let pack_started = Instant::now();
        self.mesh_generation = self.mesh_generation.saturating_add(1);
        let mesh = Mesh::from_voxel_quads_without_raycast(quads, parts)
            .map_err(|error| format!("构造区块网格失败：{error}"))?
            .with_identity(chunk_mesh_id(pos, section_y), self.mesh_generation);
        let pack_time = pack_started.elapsed();
        if trace_timings() && build_started.elapsed() >= Duration::from_millis(250) {
            eprintln!(
                "world3d slow_build ts={} pos={},{} section_y={} faces={} parts={} bucket_ms={} pack_ms={} tex_lookup_ms={} tex_read_ms={} tex_decode_ms={}",
                trace_timestamp_ms(),
                pos.x,
                pos.z,
                section_y,
                faces.len(),
                part_count,
                bucket_time.as_millis(),
                pack_time.as_millis(),
                self.resolver_time.as_millis(),
                self.texture_read_time.as_millis(),
                self.texture_decode_time.as_millis(),
            );
        }
        let mesh = World3dChunkMesh {
            occluders: occluders::merge_boxes(opaque_proxies),
            pos,
            section_y,
            origin,
            mesh: Arc::new(mesh),
            materials: Arc::from(materials),
            textures: Arc::from(used_textures.into_values().collect::<Vec<_>>()),
            triangles: faces.len().saturating_mul(2),
            faces: faces.len(),
            missing_texture_faces,
        };
        if trace_verbose() {
            eprintln!(
                "world3d worker: chunk {},{} texture resolve {}ms (lookup {}ms read {}ms decode {}ms), missing {:?}",
                pos.x,
                pos.z,
                texture_resolve_time.as_millis(),
                self.resolver_time.as_millis(),
                self.texture_read_time.as_millis(),
                self.texture_decode_time.as_millis(),
                missing_materials
            );
        }
        Ok(Some(mesh))
    }

    fn resolve_chunk_texture_sources(&mut self, faces: &[bedrock_scene::stream::StreamFace]) {
        let unresolved = unresolved_material_sources(faces, &self.resolved_texture_lookup);
        if unresolved.len() < 4 {
            return;
        }
        let workers = rayon::current_num_threads().min(4);
        let item_count = unresolved
            .iter()
            .filter(|(material, _)| material.starts_with(ITEM_MATERIAL_PREFIX))
            .count();
        let started = Instant::now();
        let resolved = unresolved
            .par_iter()
            .with_min_len(unresolved.len().div_ceil(workers))
            .map(|(material, normal)| resolve_material_source(&self.resolver, material, *normal))
            .collect::<Vec<_>>();
        let elapsed = started.elapsed();
        if trace_timings() && elapsed >= Duration::from_millis(50) {
            eprintln!(
                "world3d source_lookup ts={} count={} items={} ms={}",
                trace_timestamp_ms(),
                unresolved.len(),
                item_count,
                elapsed.as_millis(),
            );
        }
        self.resolver_time += elapsed;
        self.resolved_texture_lookup
            .extend(unresolved.into_iter().zip(resolved));
    }

    fn resolve_texture(
        &mut self,
        material: &str,
        normal: [i32; 3],
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        let lookup_key = (material.to_string(), normal);
        if let Some(cached) = self.texture_lookup.get(&lookup_key) {
            match cached {
                Some((texture, content)) => {
                    if let Some(texture) = texture.upgrade() {
                        return Some((texture, *content));
                    }
                }
                None => return None,
            }
        }
        let result = if let Some(art) = BannerArt::from_material_name(material) {
            self.resolve_banner_texture(&art)
        } else if let Some(id) = material.strip_prefix(MAP_MATERIAL_PREFIX) {
            self.resolve_map_texture(id)
        } else {
            let resolved =
                cached_texture_source(&mut self.resolved_texture_lookup, &lookup_key, || {
                    let lookup_started = trace_timings().then(Instant::now);
                    let resolved = resolve_material_source(&self.resolver, material, normal);
                    if let Some(started) = lookup_started {
                        self.resolver_time += started.elapsed();
                    }
                    if trace_verbose() {
                        if let Some(resolved) = resolved.as_ref() {
                            eprintln!(
                                "world3d texture {material} {:?} -> {} pack={}",
                                normal,
                                resolved.relative_path,
                                resolved.pack_root.display()
                            );
                        }
                    }
                    resolved
                });
            resolved.and_then(|resolved| self.resolve_texture_path(resolved))
        };
        self.texture_lookup.insert(
            lookup_key,
            result
                .as_ref()
                .map(|(texture, content)| (Arc::downgrade(texture), *content)),
        );
        result
    }

    /// Composites one banner's dye and pattern layers over the white cloth sheet.
    ///
    /// 26.60 ships one 64 x 64 mask per pattern (`banner_border`, `banner_flow`, ...), so each
    /// layer reads its own texture. The legacy 512 x 512 sheet is the fallback for packs that
    /// only carry that.
    fn resolve_banner_texture(
        &mut self,
        art: &BannerArt,
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        // A pattern whose art is a finished cloth (the ominous banner) replaces the white sheet
        // outright: its own pixels already carry the dye and the pole.
        if let Some(layer) = art
            .layers
            .iter()
            .find(|layer| BannerArt::pattern_is_full_sheet(layer.pattern))
            && let Some(resolved) = BannerArt::pattern_texture_key(layer.pattern)
                .and_then(|key| self.resolver.entity_texture(key))
                .and_then(|resolved| self.resolve_texture_path(resolved))
        {
            return Some(resolved);
        }
        let base = self
            .resolver
            .entity_texture("entity/banner/banner_base")
            .and_then(|resolved| self.resolve_texture_path(resolved))?;
        let legacy = self
            .resolver
            .entity_texture("entity/banner/banner")
            .and_then(|resolved| self.resolve_texture_path(resolved));
        let mut masks = Vec::with_capacity(art.layers.len());
        for layer in &art.layers {
            let key = BannerArt::pattern_texture_key(layer.pattern);
            let mask = key
                .and_then(|key| self.resolver.entity_texture(key))
                .and_then(|resolved| self.resolve_texture_path(resolved))
                .map(|(texture, _)| texture);
            // Fall back to the pattern's cell of the legacy sheet.
            let mask = mask.or_else(|| {
                let cell = BannerArt::pattern_cell(layer.pattern)?;
                let (sheet, _) = legacy.as_ref()?;
                self.crop_pattern_cell(sheet, cell)
            });
            masks.push(mask?);
        }
        let texture = self
            .mesh_assets
            .composited_banner_sheet(&base.0, &masks, art)?;
        Some((texture, TextureAlphaContent::Binary))
    }

    /// Cuts one 64 x 64 pattern cell out of the legacy 512 x 512 `banner.tga` sheet.
    fn crop_pattern_cell(
        &mut self,
        sheet: &Arc<TextureAsset>,
        cell: u8,
    ) -> Option<Arc<TextureAsset>> {
        const CELL: u32 = 64;
        let [x, y] = BannerArt::cell_origin(cell);
        let (width, _) = sheet.dimensions();
        if x + CELL > width {
            return None;
        }
        let pixels = sheet.pixels();
        let stride = width as usize * 4;
        let mut cell_pixels = Vec::with_capacity((CELL * CELL * 4) as usize);
        for row in 0..CELL {
            let start = (y + row) as usize * stride + x as usize * 4;
            let end = start + CELL as usize * 4;
            cell_pixels.extend_from_slice(pixels.get(start..end)?);
        }
        let image = image::RgbaImage::from_raw(CELL, CELL, cell_pixels)?;
        Some(self.mesh_assets.intern_texture(mipmapped_texture(image)?))
    }

    /// Resolves a `terrain_texture.json` key, for companion textures such as grass side masks.
    fn resolve_texture_key(
        &mut self,
        key: &str,
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        let resolved = self.resolver.texture(key)?;
        self.resolve_texture_path(resolved)
    }

    fn resolve_map_texture(
        &mut self,
        id: &str,
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        if let Some((texture, content)) = self.map_textures.get(id)
            && let Some(texture) = texture.upgrade()
        {
            return Some((texture, *content));
        }
        let id = MapItemId::new(id.to_owned()).ok()?;
        let map = self.world.map_item(&id).ok()??;
        let pixels = map.pixels?;
        if pixels.width == 0
            || pixels.height == 0
            || pixels.width > TEXTURE_MAX_DIMENSION
            || pixels.height > TEXTURE_MAX_DIMENSION
        {
            return None;
        }
        let image = RgbaImage::from_raw(pixels.width, pixels.height, pixels.rgba)?;
        let content = texture_alpha_content(&image);
        let asset = self.mesh_assets.intern_texture(mipmapped_texture(image)?);
        self.map_textures
            .insert(id.as_str().to_owned(), (Arc::downgrade(&asset), content));
        Some((asset, content))
    }

    fn resolve_texture_path(
        &mut self,
        resolved: bedrock_block_model::ObjResolvedTexture,
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        self.resolve_texture_path_with(resolved, false)
    }

    fn resolve_texture_path_with(
        &mut self,
        resolved: bedrock_block_model::ObjResolvedTexture,
        is_data: bool,
    ) -> Option<(Arc<TextureAsset>, TextureAlphaContent)> {
        let path = resolved.source_path.path();
        // A file used as both color and data must not share alpha-weighted mips.
        let cache_index = usize::from(is_data);
        if let Some(cached) = self.textures_by_path[cache_index].get(path) {
            match cached {
                Some((texture, content)) => {
                    if let Some(texture) = texture.upgrade() {
                        return Some((texture, *content));
                    }
                }
                None => return None,
            }
        }
        let read_started = trace_timings().then(Instant::now);
        let bytes = match resolved.source_path.read() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.last_error = Some(format!("读取贴图 {} 失败：{error}", path.display()));
                self.textures_by_path[cache_index].insert(path.to_owned(), None);
                return None;
            }
        };
        if let Some(started) = read_started {
            self.texture_read_time += started.elapsed();
        }
        let decode_started = trace_timings().then(Instant::now);
        // decode_texture_image retries color-mapped TGAs whose headers over-declare
        // palette alpha bits (vanilla water normal maps), which the TGA decoder rejects.
        let decoded = {
            let is_tga = resolved
                .source_path
                .path()
                .extension()
                .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("tga"));
            bedrock_block_model::obj::decode_texture_image(&bytes, is_tga)
        };
        let image = match decoded {
            Ok(image) => image.into_rgba8(),
            Err(error) => {
                self.last_error = Some(format!("解码贴图 {} 失败：{error}", path.display()));
                self.textures_by_path[cache_index].insert(path.to_owned(), None);
                return None;
            }
        };
        if let Some(started) = decode_started {
            self.texture_decode_time += started.elapsed();
        }
        // Flipbook textures are vertical animation strips (for example 16x512 water). Sampling
        // the whole strip as one texture displays every frame at once; keep the first frame.
        let image = if self.resolver.is_flipbook_texture(&resolved.relative_path) {
            let (width, height) = image.dimensions();
            if height > width && height % width == 0 {
                // `replicate: N` repeats the art N×N inside each square frame: `lava_flow` is a
                // 32×32 frame of 2×2 16 px tiles. A block face shows the art ONCE, so keep one
                // replicated tile — cropping the whole frame displayed the lava four times per
                // face ("侧面不是平铺是使用很多岩浆贴图").
                let replicate = self
                    .resolver
                    .flipbook_definition_for(&resolved)
                    .and_then(|definition| definition.get("replicate"))
                    .and_then(serde_json::Value::as_u64)
                    .filter(|replicate| (1..=8).contains(replicate))
                    .unwrap_or(1) as u32;
                let tile = (width / replicate).max(1);
                image::imageops::crop_imm(&image, 0, 0, tile, tile).to_image()
            } else {
                image
            }
        } else {
            image
        };
        let (width, height) = image.dimensions();
        if width == 0
            || height == 0
            || width > TEXTURE_MAX_DIMENSION
            || height > TEXTURE_MAX_DIMENSION
        {
            self.textures_by_path[cache_index].insert(path.to_owned(), None);
            return None;
        }
        let content = texture_alpha_content(&image);
        let asset = self.mesh_assets.intern_texture(if is_data {
            mipmapped_data_texture(image)
        } else {
            mipmapped_texture(image)
        }?);
        self.textures_by_path[cache_index]
            .insert(path.to_owned(), Some((Arc::downgrade(&asset), content)));
        Some((asset, content))
    }

    fn ensure_cached(&mut self, pos: ChunkPos) -> Result<Option<&CachedChunk>, String> {
        if self.missing.contains(&pos) {
            return Ok(None);
        }
        if !self.cache.contains_key(&pos) {
            if let Some(chunk) = self.load_chunk(pos)? {
                self.install_column(pos, chunk);
                self.missing.remove(&pos);
            } else {
                self.missing.insert(pos);
            }
        }
        Ok(self.cache.get(&pos))
    }

    fn probe_surface(&mut self, positions: &[(i32, i32)]) -> Vec<Option<i32>> {
        let mut heights = Vec::with_capacity(positions.len());
        for &(block_x, block_z) in positions {
            let chunk = ChunkPos {
                x: block_x.div_euclid(16),
                z: block_z.div_euclid(16),
                dimension: self.view.dimension,
            };
            let top = self.ensure_cached(chunk).ok().flatten().map(|cached| {
                let (min_y, max_y) = chunk.y_range(cached.version);
                let mut fluid_top = None;
                for y in (min_y..=max_y).rev() {
                    if let Some(block) = cached.probe.block_at(block_x, y, block_z) {
                        if block.fluid {
                            fluid_top.get_or_insert(y);
                            continue;
                        }
                        return Some(y);
                    }
                }
                fluid_top
            });
            heights.push(top.flatten());
        }
        heights
    }

    /// A committed document write is a snapshot barrier. Independent native
    /// LevelDB handles pin their manifest and WAL view when opened.
    fn refresh_edit_reader(&mut self) -> Result<(), String> {
        let fresh = World::open(self.world.path(), OpenOptions { read_only: true, ..Default::default() })
            .map_err(|e| format!("重新读取已编辑地图失败：{e}"))?;
        self.world = Arc::new(fresh);
        self.biome_borders = Default::default();
        self.idle_reads.clear();
        Ok(())
    }

    /// Restrict known block edits only over fully published, fine, plain-cube
    /// terrain. All decisions and the remesh run in one ordered worker turn;
    /// no pending dirty hints can outlive a lighting, camera or topology change.
    fn try_local_edit(
        &mut self, tx: &SyncSender<ChunkServiceEvent>, pos: ChunkPos, min: [i32; 3], max: [i32; 3],
    ) -> bool {
        if self.lighting.is_lit() || self.view.dimension != pos.dimension { return false; }
        let Some(targets) = edit_cube_targets(pos, min, max) else { return false; };
        if targets.iter().any(|p| {
            self.partial_columns.contains_key(p)
                || self.dirty_meshes.contains(p) || self.retained_invalidated.contains(p)
                || self.deferred_columns.contains(p) || self.lod_modes.get(p) != Some(&false)
                || coarse_lod_for_view(*p, self.view, self.detail_distance, false)
                || self.deferred_bands.range((*p, i32::MIN)..=(*p, i32::MAX)).next().is_some()
                || !self.cache.get(p).is_some_and(CachedChunk::complete_plain_cubes)
                || !self.published_sections.range((*p, i32::MIN)..=(*p, i32::MAX))
                    .any(|(_, mesh)| mesh.strong_count() != 0)
        }) { return false; }
        // If an adjacent column is arriving/leaving, prior meshes need not
        // represent today's boundary. Let normal full reconciliation finish.
        if targets.iter().any(|p| CHUNK_NEIGHBOR_OFFSETS.iter().any(|&(dx, dz)| {
            let q = ChunkPos { x: p.x + dx, z: p.z + dz, ..*p };
            ((dx == 0 || dz == 0) && !self.boundary_pairs.contains(&((*p).min(q), (*p).max(q))))
                || !self.cache.contains_key(&q) || self.dirty_meshes.contains(&q)
                || self.retained_invalidated.contains(&q) || self.deferred_columns.contains(&q)
        })) { return false; }
        let mut loaded = self.load_batch(&[pos]);
        let Some((_, Ok(Some(fresh)))) = loaded.chunks.pop() else { return false; };
        let old = &self.cache[&pos];
        if !fresh.complete_plain_cubes() || fresh.probe.visibility != old.probe.visibility
            || fresh.version != old.version || fresh.state_version != old.state_version
        { return false; }
        self.cache.insert(pos, fresh);
        let bands = edit_height_bands(min[1], max[1]);
        self.mesh_target_bands(tx, &targets, MeshTargetScope::ChangedOnly, Some(bands));
        true
    }

    fn invalidate(&mut self, chunks: &[ChunkPos]) {
        for pos in chunks {
            self.idle_reads.take(*pos);
            self.mesh_deltas.remove(pos);
            self.partial_columns.remove(pos);
            self.visibility_index.invalidate(*pos);
            self.index_hidden_columns.remove(pos);
            self.index_plan_key = None;
            forget_boundary_pairs(&mut self.boundary_pairs, *pos);
            if self.cache.remove(pos).is_some() {
                self.retained_invalidated.insert(*pos);
            }
            self.missing.remove(pos);
            self.failed_positions.remove(pos);
            self.probe_stash.remove(pos);
            self.light_columns.remove(pos);
            self.light_fields.remove(pos);
            self.deferred_columns.remove(pos);
            self.deferred_db_reads.remove(pos);
            self.forget_deferred_bands(*pos);
            self.urgent_chunks.insert(*pos);
        }
    }
}

pub(super) fn inside_view(
    pos: ChunkPos,
    dimension: Dimension,
    center_x: i32,
    center_z: i32,
    radius: i32,
) -> bool {
    pos.dimension == dimension
        && super::chunk_range::contains(
            i64::from(pos.x) - i64::from(center_x),
            i64::from(pos.z) - i64::from(center_z),
            radius,
        )
}

fn surrounded_chunk_candidates(
    loaded: &[ChunkPos],
    contains: impl Fn(ChunkPos) -> bool,
) -> Vec<ChunkPos> {
    let mut candidates = BTreeSet::new();
    for pos in loaded {
        for dx in -2_i32..=2 {
            for dz in (-2_i32..=2).filter(|dz| dx.abs() + dz.abs() <= 2) {
                candidates.insert(ChunkPos {
                    x: pos.x + dx,
                    z: pos.z + dz,
                    dimension: pos.dimension,
                });
            }
        }
    }
    candidates
        .into_iter()
        .filter(|pos| {
            contains(*pos)
                && (-2_i32..=2).all(|dx| {
                    (-2_i32..=2)
                        .filter(|dz| dx.abs() + dz.abs() <= 2)
                        .all(|dz| {
                            contains(ChunkPos {
                                x: pos.x + dx,
                                z: pos.z + dz,
                                dimension: pos.dimension,
                            })
                        })
                })
        })
        .collect()
}

fn bounds_for_positions(
    dimension: Dimension,
    positions: impl Iterator<Item = ChunkPos>,
) -> Option<SlimeChunkBounds> {
    let mut min_chunk_x = i32::MAX;
    let mut max_chunk_x = i32::MIN;
    let mut min_chunk_z = i32::MAX;
    let mut max_chunk_z = i32::MIN;
    let mut any = false;
    for pos in positions {
        if pos.dimension != dimension {
            continue;
        }
        any = true;
        min_chunk_x = min_chunk_x.min(pos.x);
        max_chunk_x = max_chunk_x.max(pos.x);
        min_chunk_z = min_chunk_z.min(pos.z);
        max_chunk_z = max_chunk_z.max(pos.z);
    }
    any.then_some(SlimeChunkBounds {
        dimension,
        min_chunk_x,
        max_chunk_x,
        min_chunk_z,
        max_chunk_z,
    })
}

fn material_uses_tint(material: &str) -> bool {
    // The dry grasses carry their own tan art (chroma 80+), so the `grass` needle must not claim
    // them; tinting already-coloured pixels would double-tint.
    if material.contains("dry_grass") {
        return false;
    }
    [
        "grass",
        "leaves",
        "fern",
        "vine",
        "kelp",
        "seagrass",
        "lily",
        "foliage",
        // `leaf_litter` is a pure grayscale mask (chroma 0) tinted by the dry-foliage biome
        // colour; without this the whole layer rendered grey.
        "leaf_litter",
        "redstone_wire",
        // Grayscale stem masks are tinted by growth stage, not by biome.
        "pumpkin_stem",
        "melon_stem",
    ]
    .iter()
    .any(|needle| material.contains(needle))
}

/// Whether a face material is a full grass block side.
///
/// Those carried side textures already bake the biome tint into their green overlay. Grass-named
/// plant materials (`tallgrass`, `seagrass`, ferns) are grayscale masks and keep the vertex tint.
fn is_full_grass_block_side_material(material: &str) -> bool {
    let base = material
        .split_once(MATERIAL_SLOT_SEPARATOR)
        .map_or(material, |(base, _)| base);
    matches!(
        material_texture_name(base).as_str(),
        "grass_side" | "grass_block_side" | "grass_side_snowed" | "grass_block_side_snowed"
    )
}

/// Companion texture keys for rebuilding a grass block side from resource-pack layers.
///
/// Vanilla composites `dirt` + `grass_side` (grayscale overlay, alpha) * biome tint; the
/// carried side texture is the pre-tinted inventory variant and is too bright for the world.
fn grass_block_side_texture_keys(material: &str) -> Option<(&'static str, &'static str)> {
    let base = material
        .split_once(MATERIAL_SLOT_SEPARATOR)
        .map_or(material, |(base, _)| base);
    match material_texture_name(base).as_str() {
        "grass_side" | "grass_block_side" => Some(("dirt", "grass_side")),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct FaceColorOptions {
    has_texture: bool,
    uses_tint: bool,
    alpha_content: TextureAlphaContent,
}

fn face_vertex_color(
    face: &bedrock_scene::stream::StreamFace,
    options: FaceColorOptions,
) -> [f32; 4] {
    let FaceColorOptions {
        has_texture,
        uses_tint,
        alpha_content,
    } = options;
    let tinted = has_texture
        && (uses_tint || matches!(face.pass, bedrock_scene::stream::StreamPass::Water));
    let (r, g, b) = if tinted {
        (
            face.color[0].clamp(0.0, 1.0),
            face.color[1].clamp(0.0, 1.0),
            face.color[2].clamp(0.0, 1.0),
        )
    } else {
        (1.0, 1.0, 1.0)
    };
    let shade = face.shade.clamp(0.0, 1.0);
    let alpha = match face.pass {
        // Authored glass alpha already encodes its opacity. The palette
        // fallback is only for previews without texture information.
        bedrock_scene::stream::StreamPass::Glass
        | bedrock_scene::stream::StreamPass::DetailGlass => {
            if has_texture && alpha_content != TextureAlphaContent::Unknown {
                1.0
            } else {
                face.color[3].clamp(0.08, 1.0)
            }
        }
        bedrock_scene::stream::StreamPass::Water => face.color[3].clamp(0.08, 1.0),
        _ => 1.0,
    };
    [
        (r * shade).clamp(0.0, 1.0),
        (g * shade).clamp(0.0, 1.0),
        (b * shade).clamp(0.0, 1.0),
        alpha,
    ]
}

fn probe_flags_for_state(state: &BlockState) -> u8 {
    let name = state.name.as_str();
    if matches!(
        name,
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    ) {
        return 0;
    }
    let mut flags = PROBE_FLAG_SOLID;
    if matches!(
        name,
        "minecraft:water" | "minecraft:flowing_water" | "minecraft:lava" | "minecraft:flowing_lava"
    ) {
        flags |= PROBE_FLAG_FLUID;
    }
    flags
}

/// Only unambiguously opaque vanilla terrain blocks may certify a
/// pre-model Portal wall. The ordinary model resolver can handle custom
/// geometry and texture alpha later; ambiguous states must remain open here.
fn premesh_opaque_terrain(name: &str) -> bool {
    let Some(name) = name.strip_prefix("minecraft:") else {
        return false;
    };
    matches!(
        name,
        "stone"
            | "deepslate"
            | "cobbled_deepslate"
            | "cobblestone"
            | "bedrock"
            | "dirt"
            | "coarse_dirt"
            | "rooted_dirt"
            | "grass_block"
            | "sand"
            | "red_sand"
            | "sandstone"
            | "red_sandstone"
            | "smooth_sandstone"
            | "smooth_red_sandstone"
            | "gravel"
            | "clay"
            | "granite"
            | "polished_granite"
            | "diorite"
            | "polished_diorite"
            | "andesite"
            | "polished_andesite"
            | "tuff"
            | "calcite"
            | "dripstone_block"
            | "netherrack"
            | "end_stone"
            | "blackstone"
            | "basalt"
            | "smooth_basalt"
            | "magma"
            | "magma_block"
            | "obsidian"
            | "crying_obsidian"
    ) || name.ends_with("_ore")
}

/// Build conservative 16³ opaque connectivity from packed palette indices,
/// before expanding captured block geometry, textures or biome-tinted faces.
/// Secondary storage layers are left passable rather than guessing whether
/// a waterlogged/custom overlay fully occludes any side.
fn premesh_visibility_masks(data: &ChunkData) -> BTreeMap<i8, [u64; 64]> {
    premesh_visibility_masks_for_sections(data.subchunks.iter().map(|(&y, section)| (y, section)))
}

/// Persist only conservative block-state masks, never texture/model-dependent
/// occupancy. Every decoded section key is retained, including all-air ones,
/// so the disk directory distinguishes "known open" from "not indexed".
fn premesh_visibility_masks_from_probe(probe: &World3dChunkProbe) -> BTreeMap<i8, [u64; 64]> {
    let masks = premesh_visibility_masks_for_sections(
        probe
            .subchunks
            .iter()
            .map(|(&y, section)| (y, &section.subchunk)),
    );
    index_masks(probe.subchunks.keys().copied(), masks)
}

fn index_masks(
    sections: impl Iterator<Item = i8>,
    mut masks: BTreeMap<i8, [u64; 64]>,
) -> BTreeMap<i8, [u64; 64]> {
    for y in sections {
        masks.entry(y).or_insert([0; 64]);
    }
    masks
}

fn premesh_visibility_masks_for_sections<'a>(
    sections: impl IntoIterator<Item = (i8, &'a bedrock_world::chunk::SubChunk)>,
) -> BTreeMap<i8, [u64; 64]> {
    let mut masks = BTreeMap::new();
    for (y, subchunk) in sections {
        let SubChunkFormat::Paletted { storages, .. } = &subchunk.format else {
            continue;
        };
        let [storage] = storages.as_slice() else {
            continue;
        };
        let opaque = storage
            .states
            .iter()
            .map(|state| premesh_opaque_terrain(&state.name))
            .collect::<Vec<_>>();
        if !opaque.iter().any(|&opaque| opaque) {
            continue;
        }
        if opaque.iter().all(|&opaque| opaque) {
            masks.insert(y, [u64::MAX; 64]);
            continue;
        }
        let storage = storage.scan();
        let mut mask = [0u64; 64];
        for local_y in 0u8..16 {
            for local_z in 0u8..16 {
                for local_x in 0u8..16 {
                    let opaque_cell = storage
                        .index_at(local_x, local_y, local_z)
                        .and_then(|index| opaque.get(usize::from(index)))
                        .copied()
                        .unwrap_or(false);
                    if opaque_cell {
                        let cell = usize::from(local_y) * 256
                            + usize::from(local_z) * 16
                            + usize::from(local_x);
                        mask[cell / 64] |= 1u64 << (cell % 64);
                    }
                }
            }
        }
        masks.insert(y, mask);
    }
    masks
}

/// Retain one subchunk of neighbor occupancy at the edge of a visible band,
/// while omitting deeper certified-hidden subchunks from model expansion.
fn skip_premesh_subchunk(y: i8, hidden: &BTreeSet<i32>) -> bool {
    let band = i32::from(y).div_euclid(4);
    if !hidden.contains(&band) {
        return false;
    }
    let local = i32::from(y).rem_euclid(4);
    !((local == 0 && !hidden.contains(&(band - 1)))
        || (local == 3 && !hidden.contains(&(band + 1))))
}

fn build_probe(
    pos: ChunkPos,
    data: ChunkData,
    state_version: Option<i32>,
    visibility: BTreeMap<i8, Arc<super::visibility::SectionVisibility>>,
) -> World3dChunkProbe {
    let mut subchunks = BTreeMap::new();
    let (min_y, _) = pos.y_range(data.version);
    for (y, subchunk) in data.subchunks {
        let mut flags = Vec::new();
        if let SubChunkFormat::Paletted { storages, .. } = &subchunk.format {
            for storage in storages {
                let mut storage_flags = Vec::with_capacity(storage.states.len());
                for state in &storage.states {
                    storage_flags.push(probe_flags_for_state(state));
                }
                flags.push(storage_flags);
            }
        }
        subchunks.insert(y, ProbingSubChunk { subchunk, flags });
    }
    let storage_bytes = subchunks
        .values()
        .fold(
            std::mem::size_of::<World3dChunkProbe>(),
            |bytes, subchunk| {
                bytes
                    .saturating_add(std::mem::size_of::<i8>())
                    .saturating_add(subchunk.estimated_cpu_bytes())
            },
        )
        .saturating_add(visibility.len().saturating_mul(
            std::mem::size_of::<i8>() + std::mem::size_of::<super::visibility::SectionVisibility>(),
        ))
        .saturating_add(visibility.values().fold(0usize, |total, graph| {
            total.saturating_add(graph.heap_bytes())
        }));
    World3dChunkProbe {
        pos,
        min_y,
        subchunks,
        visibility,
        state_version,
        storage_bytes,
    }
}

fn probe_visibility(
    solid_masks: impl IntoIterator<Item = (i8, [u64; 64])>,
) -> BTreeMap<i8, Arc<super::visibility::SectionVisibility>> {
    solid_masks
        .into_iter()
        .filter(|(_, solid)| solid.iter().any(|&word| word != 0))
        .map(|(y, solid)| {
            (
                y,
                Arc::new(super::visibility::SectionVisibility::from_solid_bits(solid)),
            )
        })
        .collect()
}

/// Selects the exact same BSC catalog for the world editor and file exporters.
/// A capture from a mismatched or ambiguous game version is never attached.
pub(crate) fn attach_capture_catalog(
    models: &mut bedrock_block_model::BlockModelRepository,
    package_roots: &[PathBuf],
) {
    if let Some(root) = discover_capture_library(package_roots) {
        match models.load_capture_catalog(&root) {
            Ok(count) => {
                if trace_timings() {
                    eprintln!(
                        "world3d: loaded {count} captured model states from {}",
                        root.display()
                    );
                }
            }
            Err(error) => eprintln!(
                "world3d: capture library ignored ({}): {error}",
                root.display()
            ),
        }
    }
    // An installation capture takes precedence. The optional embedded
    // archive is version-specific: never apply its exact-state recipes to
    // an unrelated Minecraft build.
    if models.capture_catalog.is_none() {
        if let Ok(catalog) = bedrock_block_model::RuntimeCaptureCatalog::open_embedded() {
            if capture_version_matches_installation(
                catalog.game_version(),
                package_roots,
            ) {
                let count = catalog.state_count();
                if trace_timings() {
                    eprintln!(
                        "world3d: using {count} embedded BSC model states for {}",
                        catalog.game_version()
                    );
                }
                models.capture_catalog = Some(Arc::new(catalog));
            }
        }
    }
}

/// Match the full BSC game version to a selected installation's version
/// directory, e.g. 1.26.51.1 to versions/26.51. Do not share the database
/// across unrelated versions: network IDs and native UV layouts may change.
fn capture_version_matches_installation(version: &str, package_roots: &[PathBuf]) -> bool {
    let version_tag = version.strip_prefix("1.").unwrap_or(version);
    package_roots.iter().any(|package| {
        package.ancestors().take(5).any(|part| {
            let Some(folder) = part.file_name().and_then(|s| s.to_str()) else {
                return false;
            };
            version_tag == folder
                || version_tag
                    .strip_prefix(folder)
                    .is_some_and(|tail| tail.starts_with('.'))
        })
    })
}

/// Discover the selected installation's exported model catalog. External
/// captures are always preferred over the optional compiled-in model bundle.
fn discover_capture_library(package_roots: &[PathBuf]) -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("BMCBL_CAPTURE_MODEL_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
    {
        return (root.join("manifest.json").is_file()
            && root.join("blocks.json").is_file()
            && root.join("geometry_pool.bin").is_file())
        .then_some(root);
    }
    // Ignore exports from unrelated installed game versions. A known
    // package root is the only installation identity available to this worker.
    let mut matches = std::collections::BTreeSet::<PathBuf>::new();
    for package in package_roots {
        for base in package.ancestors().take(5) {
            for rel in [
                "BedrockSceneCapture/export",
                "mods/BedrockSceneCapture/export",
                "plugins/BedrockSceneCapture/export",
            ] {
                let Ok(entries) = std::fs::read_dir(base.join(rel)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let dir = entry.path();
                    if !dir.join("manifest.json").is_file()
                        || !dir.join("blocks.json").is_file()
                        || !dir.join("geometry_pool.bin").is_file()
                    {
                        continue;
                    }
                    let Some(version) = dir.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    let version_tag = version.strip_prefix("1.").unwrap_or(version);
                    let selected = package.ancestors().take(5).any(|part| {
                        let Some(folder) = part.file_name().and_then(|s| s.to_str()) else {
                            return false;
                        };
                        // BMCBL version directories may be named 26.51 while the
                        // game's full version string is 1.26.51.1.
                        version_tag == folder
                            || version_tag
                                .strip_prefix(folder)
                                .is_some_and(|tail| tail.starts_with('.'))
                    });
                    if selected {
                        matches.insert(dir);
                    }
                }
            }
        }
    }
    // Multiple distinct matches are ambiguous. Require explicit selection
    // rather than rendering the wrong release's directional geometry.
    (matches.len() == 1)
        .then(|| matches.into_iter().next())
        .flatten()
}
fn build_pack_roots(world_path: &Path, package_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = vanilla_roots_for_packages(package_roots.iter());
    for root in super::super::block_catalog::enabled_resource_packs(world_path) {
        bedrock_block_model::resource_pack::append_unique_path(&mut roots, root);
    }
    for root in super::super::block_catalog::enabled_behavior_packs(world_path) {
        bedrock_block_model::resource_pack::append_unique_path(&mut roots,root);
    }
    roots
}

/// Metadata-first decode for far rear columns: no block model expansion,
/// biome shading, fluid-face analysis, texture resolution or GPU mesh work.
/// Once the camera points toward this column, the normal mesher rehydrates it
/// through the batched world query and replaces this provisional probe.
fn collect_lazy_probe_chunk(
    data: ChunkData,
    visibility: Option<BTreeMap<i8, Arc<super::visibility::SectionVisibility>>>,
    preflight_masks: Option<&BTreeMap<i8, [u64; 64]>>,
) -> Result<Option<CachedChunk>, String> {
    if !data.is_loaded {
        return Ok(None);
    }
    let pos = data.pos;
    let version = data.version;
    let visibility = visibility.unwrap_or_else(|| match preflight_masks {
        Some(masks) => probe_visibility(masks.iter().map(|(&y, &mask)| (y, mask))),
        None => probe_visibility(premesh_visibility_masks(&data)),
    });
    let probe = Arc::new(build_probe(pos, data, None, visibility));
    Ok(Some(CachedChunk {
        blocks: None,
        boundary: None,
        frame_displays: Vec::new(),
        probe,
        bytes: 0,
        version,
        state_version: None,
        faces: 0,
        unexpanded_bands: BTreeSet::new(),
    }))
}

fn collect_cached_chunk(
    data: ChunkData,
    models: &bedrock_block_model::BlockModelRepository,
    trace: bool,
    biome_blend: Option<&bedrock_scene::biome::BiomeBlendField>,
    hidden_bands: &BTreeSet<i32>,
    preflight_masks: Option<&BTreeMap<i8, [u64; 64]>>,
) -> Result<Option<CachedChunk>, String> {
    if !data.is_loaded {
        return Ok(None);
    }
    let pos = data.pos;
    let started = Instant::now();
    let frame_displays = FrameDisplay::collect_where(&data, |y| {
        (-2_i32..=2).any(|offset| !hidden_bands.contains(&y.saturating_add(offset).div_euclid(64)))
    });
    // Keep decoded Sections in place for the probe. The model collector
    // borrows only the slices that pass the visibility and halo check.
    let fallback_masks = (!hidden_bands.is_empty() && preflight_masks.is_none())
        .then(|| premesh_visibility_masks(&data));
    let mut unexpanded_bands = BTreeSet::new();
    let mut skipped_subchunks = 0;
    for &y in data.subchunks.keys() {
        if skip_premesh_subchunk(y, hidden_bands) {
            unexpanded_bands.insert(i32::from(y).div_euclid(4));
            skipped_subchunks += 1;
        }
    }
    let model_input_subchunks = data.subchunks.len() - skipped_subchunks;
    let blocks = if model_input_subchunks == 0 {
        // A fully occluded column needs only its retained Probe. No block
        // models, materials, geometry, or biome work are needed yet.
        bedrock_scene::chunk::ChunkBlocks::default()
    } else {
        bedrock_scene::chunk::collect(&data, Some(models), biome_blend, |y| {
            !skip_premesh_subchunk(y, hidden_bands)
        })
        .map_err(|error| format!("收集区块 {},{} 方块失败：{error}", pos.x, pos.z))?
    };
    let bytes = blocks.estimated_cpu_bytes();
    let version = data.version;
    let mut masks = blocks.visibility_solid_masks();
    if !hidden_bands.is_empty()
        && let Some(premesh_masks) = preflight_masks.or(fallback_masks.as_ref())
    {
        for (&y, &mask) in premesh_masks {
            if hidden_bands.contains(&i32::from(y).div_euclid(4)) {
                masks.insert(y, mask);
            }
        }
    }
    let probe = Arc::new(build_probe(pos, data, None, probe_visibility(masks)));
    if trace {
        eprintln!(
            "world3d worker: collect chunk {},{} bytes={} model_input_subchunks={} skipped_subchunks={} in {}ms",
            pos.x,
            pos.z,
            bytes,
            model_input_subchunks,
            skipped_subchunks,
            started.elapsed().as_millis()
        );
    }
    Ok(Some(CachedChunk {
        blocks: Some(blocks),
        boundary: None,
        frame_displays,
        probe,
        bytes,
        version,
        state_version: None,
        faces: 0,
        unexpanded_bands,
    }))
}

/// Convert either a world-space face or a GPU cube's local template to a
/// chunk-relative vertex. The offset order matches the former face-clone path.
/// Shared CPU packed-mesh fallback and GPU source-template vertex semantics.
#[inline]
fn face_vertices(
    face: &bedrock_scene::stream::StreamFace,
    origin: [f64; 3],
    coordinate_space: MeshCoordinateSpace,
    color: [f32; 4],
) -> [Vertex; 4] {
    let normal = Vec3::new(
        face.normal[0] as f32,
        face.normal[1] as f32,
        face.normal[2] as f32,
    );
    let uv = face
        .uv
        .unwrap_or([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
    std::array::from_fn(|corner| Vertex {
        position: chunk_mesh_corner(face.corners[corner], origin, coordinate_space),
        normal,
        uv: Vec2::new(uv[corner][0], uv[corner][1]),
        color: std::array::from_fn(|channel| {
            if channel < 3 {
                color[channel] * face.ambient_light[corner]
            } else {
                color[channel]
            }
        }),
    })
}

#[inline]
fn chunk_mesh_corner(corner: [f64; 3], origin: [f64; 3], space: MeshCoordinateSpace) -> Vec3 {
    let (dx, dz) = match space {
        MeshCoordinateSpace::World => (0., 0.),
        MeshCoordinateSpace::TemplateLocal => (origin[0], origin[2]),
    };
    Vec3::new(
        (corner[0] + dx - origin[0]) as f32,
        (corner[1] - origin[1]) as f32,
        (corner[2] + dz - origin[2]) as f32,
    )
}

fn intern_face_materials(faces: &mut [bedrock_scene::stream::StreamFace]) {
    let mut names = HashMap::<Arc<str>, Arc<str>>::new();
    for face in faces {
        if let Some(shared) = names.get(&face.material) {
            face.material = shared.clone();
        } else {
            names.insert(face.material.clone(), face.material.clone());
        }
    }
}

#[derive(Clone)]
struct FaceMaterialProperties {
    normal: Option<Arc<TextureAsset>>,
    mer: Option<Arc<TextureAsset>>,
    texture: Option<Arc<TextureAsset>>,
    alpha_content: TextureAlphaContent,
    /// The face failed texture resolution and is showing the missing-texture
    /// placeholder instead; still counted and traceable.
    is_missing: bool,
    /// The material is biome-tinted and its texture is the grayscale mask, so the face keeps
    /// the voxel vertex color. Pre-tinted resource-pack textures render without a second tint.
    tint_mask: bool,
    /// Dirt and grass-overlay textures used to rebuild a grass block side per biome.
    grass_side_sources: Option<(Arc<TextureAsset>, Arc<TextureAsset>)>,
}

const TEXTURE_ALPHA_CONTENT_UNKNOWN: TextureAlphaContent = TextureAlphaContent::Unknown;
type CachedTexture = (Weak<TextureAsset>, TextureAlphaContent);

/// The alpha pipeline follows the texture's real pixels: binary-alpha
/// textures cut out, partially translucent ones blend, fully opaque ones
/// render opaque. When pixels are unavailable, only a transmissive model pass
/// selects blending; missing ordinary textures must not turn blocks into glass.
fn alpha_mode_for_pass(
    pass: bedrock_scene::stream::StreamPass,
    alpha_content: TextureAlphaContent,
) -> AlphaMode {
    use bedrock_scene::stream::StreamPass;
    match alpha_content {
        TextureAlphaContent::Opaque => match pass {
            StreamPass::Water => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        },
        TextureAlphaContent::Binary => match pass {
            StreamPass::Water => AlphaMode::Blend,
            _ => AlphaMode::Mask,
        },
        TextureAlphaContent::Partial => AlphaMode::Blend,
        TextureAlphaContent::Unknown => match pass {
            StreamPass::Water
            | StreamPass::Glass
            | StreamPass::DetailGlass => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        },
    }
}

fn face_double_sided(pass: bedrock_scene::stream::StreamPass) -> bool {
    // Vanilla renders glass one-sided (backface culled): every face seen from both sides
    // stacked its alpha on the blended passes and turned stained panes/glass nearly
    // opaque. The water keeps its two-sided surface (the fluid body is visible from
    // below), and non-cube effects keep their sheets.
    !matches!(
        pass,
        bedrock_scene::stream::StreamPass::Opaque
            | bedrock_scene::stream::StreamPass::Glass
            | bedrock_scene::stream::StreamPass::DetailGlass
    )
}

fn face_inside_block(face: &bedrock_scene::stream::StreamFace, pos: [i32; 3]) -> bool {
    const EPSILON: f64 = 0.001;
    face.corners.iter().all(|corner| {
        corner[0] >= f64::from(pos[0]) - EPSILON
            && corner[0] <= f64::from(pos[0]) + 1.0 + EPSILON
            && corner[1] >= f64::from(pos[1]) - EPSILON
            && corner[1] <= f64::from(pos[1]) + 1.0 + EPSILON
            && corner[2] >= f64::from(pos[2]) - EPSILON
            && corner[2] <= f64::from(pos[2]) + 1.0 + EPSILON
    })
}

fn face_band_y(face: &bedrock_scene::stream::StreamFace) -> i32 {
    let sum: f64 = face.corners.iter().map(|corner| corner[1]).sum();
    (sum / 4.0 / MESH_BAND_HEIGHT).floor() as i32
}

fn chunk_mesh_id(pos: ChunkPos, section_y: i32) -> MeshId {
    let dimension = match pos.dimension {
        Dimension::Overworld => 0_u64,
        Dimension::Nether => 1,
        Dimension::End => 2,
        Dimension::Unknown(value) => value as u64,
    };
    let mut hash = CHUNK_MESH_ID_SALT;
    for value in [pos.x as u64, pos.z as u64, dimension, section_y as u64] {
        hash ^= value.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash = hash.rotate_left(27).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    MeshId(hash)
}

fn run_worker(
    config: ChunkServiceConfig,
    commands: Receiver<ChunkServiceCommand>,
    events: SyncSender<ChunkServiceEvent>,
    pending_views: Arc<Mutex<PendingViews>>,
) {
    let mut options = OpenOptions::default();
    options.read_only = true;
    let world = match World::open(&config.world_path, options) {
        Ok(world) => world,
        Err(error) => {
            let _ = events.send(ChunkServiceEvent::Fatal {
                error: format!("打开世界失败：{error}"),
            });
            return;
        }
    };
    let mut worker = Worker::new(&config, world);
    if let Ok(document) = worker.world.read_level_dat()
        && let bedrock_world::NbtTag::Compound(root) = document.root
        && let Some(bedrock_world::NbtTag::Float(level)) = root.get("rainLevel")
        && level.is_finite()
    {
        worker.info.rain = level.clamp(0., 1.);
    }
    worker.info.water_textures = worker.load_water_textures();
    worker.info.cloud_texture = worker
        .resolver
        .environment_texture("textures/environment/clouds")
        .or_else(|| worker.resolver.environment_texture("textures/clouds"))
        .and_then(|source| {
            worker
                .resolve_texture_path(source)
                .map(|(texture, _)| texture)
        })
        .and_then(|texture| {
            match TextureAsset::rgba8_mip_chain(
                texture.width(),
                texture.height(),
                (0..texture.mip_level_count()).filter_map(|level| texture.mip_pixels(level)),
            ) {
                Ok(texture) => Some(Arc::new(texture)),
                Err(error) => {
                    worker.last_error = Some(format!("准备云材质失败：{error}"));
                    None
                }
            }
        });
    let _ = events.send(ChunkServiceEvent::Ready(worker.info.clone()));
    worker.publish_status(&events);

    let mut pending: Option<ChunkServiceCommand> = None;
    let mut pending_batch: Option<PendingChunkBatch> = None;
    let mut stream_idle = false;
    loop {
        let command = match pending.take() {
            Some(command) => command,
            None if stream_idle
                && worker.view.generation != 0
                && worker.visibility_index.enabled()
                && worker.idle_reads.active() =>
            {
                match commands.recv_timeout(IDLE_READ_INTERVAL) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let options = worker.chunk_load_options();
                        let center = worker.view_center_chunk();
                        worker.idle_reads.step(
                            Arc::clone(&worker.world),
                            options,
                            worker.view,
                            center,
                            |pos| worker.cache.contains_key(&pos) || worker.missing.contains(&pos),
                        );
                        continue;
                    }
                }
            }
            None => match commands.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        let command = if matches!(command, ChunkServiceCommand::ViewUpdated) {
            let Some(view) = pending_views
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .views
                .pop_front()
            else {
                continue;
            };
            view
        } else {
            command
        };
        worker.idle_reads.pause();
        // Keep a read across compatible camera updates. Ordered world and
        // lighting mutations still invalidate it before touching the cache.
        if !matches!(
            command,
            ChunkServiceCommand::SetView { .. } | ChunkServiceCommand::ProbeSurface { .. }
        ) && let Some(batch) = pending_batch.take()
        {
            worker.urgent_chunks.extend(batch.positions.iter().copied());
        }
        let resume = match command {
            ChunkServiceCommand::SetLighting(lighting) => {
                if worker.lighting != lighting {
                    worker.lighting = lighting;
                    worker.light_fields.clear();
                    worker.published_sections.clear();
                    worker.boundary_pairs.clear();
                    worker.revisit_cache.clear();
                    worker.revisit_order.clear();
                    worker.mesh_deltas.clear();
                    worker.dirty_meshes.extend(worker.cache.keys().copied());
                    true
                } else {
                    !stream_idle && worker.view.generation != 0
                }
            }
            ChunkServiceCommand::ViewUpdated => continue,
            ChunkServiceCommand::Shutdown => break,
            ChunkServiceCommand::SetView {
                generation,
                dimension,
                camera,
                forward_xz,
                forward_y,
                radius,
                view_distance,
                detail_distance,
            } => {
                let projection_changed = worker.detail_distance != detail_distance;
                worker.detail_distance = detail_distance;
                let old_center = worker.view_center_chunk();
                let old_radius = worker.view.radius;
                let old_dimension = worker.view.dimension;
                let old_forward = worker.view.forward_xz;
                let old_section_y = (worker.view.camera[1] / 16.).floor();
                let first_view = worker.view.generation == 0;
                let new_center = (
                    (camera[0] / 16.0).floor() as i32,
                    (camera[2] / 16.0).floor() as i32,
                );
                if pending_batch.as_ref().is_some_and(|batch| {
                    !batch.positions.iter().any(|&pos| {
                        inside_view(
                            pos,
                            dimension,
                            new_center.0,
                            new_center.1,
                            radius.clamp(1, WORLD3D_MAX_VIEW_RADIUS),
                        )
                    })
                }) {
                    pending_batch.take();
                }
                if worker.view.dimension != dimension || worker.view.radius != radius {
                    worker.cursor = ChunkCursor::default();
                    worker.focus_cursor = None;
                } else if old_center != new_center {
                    worker.cursor.shift(
                        ViewState { camera, forward_xz, forward_y, ..worker.view },
                        old_center,
                        new_center,
                    );
                    worker.focus_cursor = None;
                } else if worker.view.forward_xz != forward_xz {
                    // Position did not change, but a fast turn can make the
                    // rest of the current ring's old camera-first ordering
                    // irrelevant. Reprioritize without repeating DB work.
                    worker.cursor.reprioritize_remaining(forward_xz);
                    worker.cursor.order_entering(ViewState { camera, forward_xz, forward_y, ..worker.view });
                }
                if worker.view.dimension != dimension {
                    worker.published_sections.clear();
                    worker.boundary_pairs.clear();
                    worker.revisit_cache.clear();
                    worker.revisit_order.clear();
                    for pos in std::mem::take(&mut worker.cache).into_keys() {
                        let _ = events.send(ChunkServiceEvent::Unloaded { generation, pos });
                    }
                    worker.dirty_meshes.clear();
                    worker.mesh_deltas.clear();
                    worker.partial_columns.clear();
                    worker.deferred_columns.clear();
                    worker.deferred_db_reads.clear();
                    worker.deferred_bands.clear();
                    worker.lod_modes.clear();
                    worker.urgent_chunks.clear();
                    for pos in std::mem::take(&mut worker.retained_invalidated) {
                        let _ = events.send(ChunkServiceEvent::Unloaded { generation, pos });
                    }
                    worker.missing.clear();
                    worker.failed_positions.clear();
                }
                worker.view = ViewState {
                    generation,
                    dimension,
                    camera,
                    forward_xz,
                    forward_y,
                    radius: radius.clamp(1, WORLD3D_MAX_VIEW_RADIUS),
                    view_distance,
                };
                if first_view || old_center != new_center || old_radius != worker.view.radius
                    || old_dimension != dimension || old_forward != forward_xz
                {
                    worker.idle_reads.update_view(worker.view, new_center);
                }
                // Turned toward metadata-only columns? Promote them to the
                // regular dirty queue. The batch mesher rehydrates and builds
                // their faces without reloading columns still behind us.
                let newly_visible = worker
                    .deferred_columns
                    .iter()
                    .copied()
                    .filter(|pos| !lazy_mesh_column(*pos, worker.view))
                    .collect::<Vec<_>>();
                for pos in newly_visible {
                    worker.deferred_columns.remove(&pos);
                    worker.mark_geometry_changed(pos);
                }
                worker.promote_deferred_db_reads();
                if first_view || old_center != new_center || old_radius != worker.view.radius
                    || old_dimension != dimension || old_section_y != (camera[1] / 16.).floor()
                {
                    worker.plan_section_reads();
                }
                worker.promote_visible_bands();
                if old_center != new_center || old_radius != worker.view.radius {
                    worker.urgent_chunks.append(&mut worker.failed_positions);
                }
                if projection_changed
                    || old_center != new_center
                    || old_radius != worker.view.radius
                    || old_section_y != (camera[1] / 16.).floor()
                {
                    for pos in worker.cache.keys().copied() {
                        if inside_view(
                            pos,
                            dimension,
                            new_center.0,
                            new_center.1,
                            worker.view.radius,
                        ) && let Some(&was_coarse) = worker.lod_modes.get(&pos) {
                            if coarse_lod_for_view(pos, worker.view, detail_distance, was_coarse)
                                != was_coarse
                            {
                                if worker.dirty_meshes.insert(pos) {
                                    worker.mesh_deltas.insert(pos, Vec::new());
                                }
                            } else if worker.mesh_deltas.get(&pos).is_some_and(Vec::is_empty) {
                                // The camera crossed back before the worker
                                // started. Keep the existing GPU identity.
                                worker.mesh_deltas.remove(&pos);
                                worker.dirty_meshes.remove(&pos);
                            }
                        }
                    }
                }
                if trace_timings() {
                    eprintln!(
                        "world3d view ts={} gen={} center={},{} radius={}",
                        trace_timestamp_ms(),
                        generation,
                        new_center.0,
                        new_center.1,
                        worker.view.radius,
                    );
                }
                true
            }
            ChunkServiceCommand::ProbeSurface {
                request_id,
                dimension,
                positions,
            } => {
                let previous_dimension = worker.view.dimension;
                if previous_dimension != dimension {
                    worker.view.dimension = dimension;
                }
                let heights = worker.probe_surface(&positions);
                worker.view.dimension = previous_dimension;
                let _ = events.send(ChunkServiceEvent::Surface {
                    request_id,
                    heights,
                });
                !stream_idle && worker.view.generation != 0
            }
            ChunkServiceCommand::Invalidate { mut chunks, extent, .. } => {
                if let Err(error) = worker.refresh_edit_reader() {
                    // Never publish a newly "rebuilt" mesh from the stale reader.
                    let _ = events.send(ChunkServiceEvent::Fatal { error });
                    return;
                }
                chunks.retain(|pos| pos.dimension == worker.view.dimension);
                if chunks.is_empty() {
                    !stream_idle && worker.view.generation != 0
                } else {
                    let local = matches!((chunks.as_slice(), extent), ([pos], Some((min, max)))
                        if worker.try_local_edit(&events, *pos, min, max));
                    if !local {
                        worker.invalidate(&chunks);
                        worker.plan_section_reads();
                    }
                    true
                }
            }
        };
        if resume {
            pending = worker.stream(&events, &commands, &mut pending_batch);
            stream_idle = pending.is_none();
            #[cfg(any(test, all(windows, debug_assertions)))]
            if stream_idle && std::env::var_os("BMCBL_WORLD3D_TEST_SETTLE").is_some() {
                let mut status = worker.status();
                status.stream_idle = true;
                let _ = events.send(ChunkServiceEvent::Status(status));
            }
        }
    }
    worker.resolver.flush_material_index();
}

#[cfg(test)]
mod local_gpu_template_tests {
    use super::{MeshCoordinateSpace, chunk_mesh_corner};

    #[test]
    fn template_corners_match_translated_world_corners() {
        let local = [0.25, 32.5, 1.75];
        for origin in [[16., 0., 32.], [-512., 0., -64.], [0., 0., 0.]] {
            let world = [local[0] + origin[0], local[1], local[2] + origin[2]];
            assert_eq!(
                chunk_mesh_corner(local, origin, MeshCoordinateSpace::TemplateLocal),
                chunk_mesh_corner(world, origin, MeshCoordinateSpace::World),
            );
        }
    }
}
