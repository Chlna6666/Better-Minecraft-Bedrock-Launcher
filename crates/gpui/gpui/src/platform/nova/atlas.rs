use super::*;

use etagere::{AllocId, BucketedAtlasAllocator};
mod compact;
use std::sync::{
    Weak,
    atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
};

#[cfg(test)]
pub(super) use super::atlas_encoding::encode_atlas_upload;
use super::atlas_encoding::{atlas_kind_index, fallback_atlas_bytes};
pub(super) use super::queue::AtlasUploadStats;
use super::queue::{PendingAtlasUpload, UploadArena};
use super::atlas_encoding::{atlas_source_byte_len, encode_padded_atlas_upload};

/// First-page size used when a format needs its fallback and initial tiles.
pub(super) const NOVA_STARTUP_ATLAS_SIZE: u32 = 512;
pub(super) const NOVA_DEFAULT_ATLAS_SIZE: u32 = 2048;
pub(super) const NOVA_LARGE_IMAGE_ATLAS_SIZE: u32 = 4096;
pub(super) const NOVA_MAX_ATLAS_SIZE: u32 = 16_384;
pub(super) const NOVA_ATLAS_BYTES_PER_PIXEL: usize = 4;
pub(super) const fn atlas_texture_format(kind: AtlasTextureKind) -> Format {
    match kind {
        AtlasTextureKind::Monochrome => Format::R8Unorm,
        AtlasTextureKind::Bgra | AtlasTextureKind::Rgba | AtlasTextureKind::Subpixel => {
            Format::Bgra8Unorm
        }
    }
}

pub(super) const fn atlas_bytes_per_pixel(kind: AtlasTextureKind) -> usize {
    atlas_texture_format(kind).bytes_per_pixel() as usize
}
pub(super) const NOVA_ATLAS_TILE_PADDING: u32 = 1;
pub(super) const NOVA_ATLAS_KIND_COUNT: usize = 4;
const NOVA_DEDICATED_IMAGE_AXIS_THRESHOLD: u32 = 1536;
const NOVA_DEDICATED_IMAGE_AREA_DIVISOR: u64 = 4;
#[cfg(test)]
pub(super) const NOVA_ATLAS_TEXTURE_KINDS: [AtlasTextureKind; NOVA_ATLAS_KIND_COUNT] = [
    AtlasTextureKind::Monochrome,
    AtlasTextureKind::Bgra,
    AtlasTextureKind::Rgba,
    AtlasTextureKind::Subpixel,
];

pub(super) struct NovaAtlas {
    pub(super) state: Mutex<NovaAtlasState>,
    /// Per-key ownership gates for cache-miss construction. Expensive builders run while holding
    /// only their key's gate, never the global atlas mutex, so unrelated misses stay parallel while
    /// duplicate misses for one key share a single build.
    build_entries: Mutex<FxHashMap<AtlasKey, Weak<AtlasBuildEntry>>>,
    /// Lock-free mirror of [`NovaAtlasState::texture_set_generation`], refreshed by every atlas
    /// method that can change the texture set. The renderer polls this each frame to skip the
    /// texture sync (mutex + allocations) when nothing changed.
    texture_set_generation: AtomicU64,
    placement_generation: AtomicU64,
    content_generation: AtomicU64,
    scroll_damage_generation: AtomicU64,
    /// Lock-free mirror of whether [`NovaAtlasState::pending_removals`] is non-empty.
    pending_removals_flag: AtomicBool,
}

pub(super) struct NovaAtlasState {
    pub(super) next_tile_id: u32,
    // Nova tile IDs are logical identities; etagere IDs belong to physical pages.
    placements: FxHashMap<crate::TileId, (AtlasTile, AllocId)>,
    // Only tiles that moved after publication need a Scene coordinate override.
    relocated_tiles: FxHashSet<crate::TileId>,
    placement_generation: u64,
    pub(super) texture_lists: [NovaAtlasTextureList; NOVA_ATLAS_KIND_COUNT],
    tiles: FxHashMap<AtlasKey, AtlasTile>,
    pending_removals: Vec<PendingAtlasRemoval>,
    fallback_tiles: [Option<AtlasTile>; NOVA_ATLAS_KIND_COUNT],
    full_kinds_logged: FxHashSet<AtlasTextureKind>,
    #[cfg(test)]
    disabled_kinds: FxHashSet<AtlasTextureKind>,
    pub(super) upload_bytes: UploadArena,
    pub(super) pending_uploads: Vec<PendingAtlasUpload>,
    /// Monotonic counter bumped whenever a texture is created or removed.
    texture_set_generation: u64,
    /// Monotonic counter bumped after every successfully encoded tile upload.
    pub(super) content_generation: u64,
    // Only mutations of existing logical identities affect already
    // rasterized pixels. New glyphs and physical relocation do not.
    scroll_damage_generation: u64,
    scroll_damage: std::collections::VecDeque<(u64, u32)>,
}

impl Default for NovaAtlasState {
    fn default() -> Self {
        Self {
            next_tile_id: 0,
            placements: FxHashMap::default(),
            relocated_tiles: FxHashSet::default(),
            placement_generation: 0,
            texture_lists: std::array::from_fn(|_| NovaAtlasTextureList::default()),
            tiles: FxHashMap::default(),
            pending_removals: Vec::new(),
            fallback_tiles: [None; NOVA_ATLAS_KIND_COUNT],
            full_kinds_logged: FxHashSet::default(),
            #[cfg(test)]
            disabled_kinds: FxHashSet::default(),
            upload_bytes: UploadArena::default(),
            pending_uploads: Vec::new(),
            texture_set_generation: 0,
            content_generation: 0,
            scroll_damage_generation: 0,
            scroll_damage: Default::default(),
        }
    }
}

#[derive(Default)]
pub(super) struct NovaAtlasTextureList {
    pub(super) textures: Vec<Option<NovaAtlasTexture>>,
    free_list: Vec<usize>,
}

pub(super) struct NovaAtlasTexture {
    pub(super) id: AtlasTextureId,
    pub(super) size: Size<DevicePixels>,
    allocator: BucketedAtlasAllocator,
    live_tile_count: usize,
    dedicated: bool,
}

struct PendingAtlasRemoval {
    key: AtlasKey,
    tile: AtlasTile,
}

// A full physical identity hit is sufficient proof of the same logical tile,
// but a miss is not: retained Scene copies can refer to a page before atlas
// relocation. Always fall back to logical ID membership. A temporary logical
// index amortizes many misses without allocating in the common exact-hit case.
struct LiveAtlasTileLookup<'a> {
    live_tiles: &'a FxHashSet<(AtlasTextureId, u32)>,
    logical_ids: Option<FxHashSet<u32>>,
    misses_until_index: u8,
}

impl<'a> LiveAtlasTileLookup<'a> {
    fn new(
        live_tiles: &'a FxHashSet<(AtlasTextureId, u32)>,
        misses_until_index: u8,
    ) -> Self {
        Self {
            live_tiles,
            logical_ids: None,
            misses_until_index,
        }
    }

    fn contains(&mut self, texture_id: AtlasTextureId, tile_id: u32) -> bool {
        if let Some(logical_ids) = &self.logical_ids {
            return logical_ids.contains(&tile_id);
        }
        if self.live_tiles.contains(&(texture_id, tile_id)) {
            return true;
        }
        if self.misses_until_index != 0 {
            self.misses_until_index -= 1;
            if self.misses_until_index == 0 {
                let logical_ids: FxHashSet<u32> =
                    self.live_tiles.iter().map(|(_, id)| *id).collect();
                let contains = logical_ids.contains(&tile_id);
                self.logical_ids = Some(logical_ids);
                return contains;
            }
        }
        self.live_tiles.iter().any(|(_, id)| *id == tile_id)
    }
}

#[derive(Default)]
struct AtlasBuildEntry {
    build: Mutex<()>,
    generation: AtomicU64,
}

enum TilePixels<'a> {
    Raw(&'a [u8]),
    Encoded { page: usize, range: std::ops::Range<usize> },
}

struct PreparedGlyphUpload {
    index: usize,
    generation: u64,
    size: Size<DevicePixels>,
    range: Option<std::ops::Range<usize>>,
}

// Encode directly into the worker's final staging allocation. Invalid or
// oversized data follows the normal allocation fallback without publishing.
fn encode_glyph_upload(
    page: &mut Vec<u8>,
    kind: AtlasTextureKind,
    size: Size<DevicePixels>,
    bytes: &[u8],
) -> Option<std::ops::Range<usize>> {
    let (width, height) = padded_content_texture_size(size)?;
    if bytes.len() < atlas_source_byte_len(size, kind)? {
        return None;
    }
    let len = (width as usize).checked_mul(height as usize)?
        .checked_mul(atlas_bytes_per_pixel(kind))?;
    let offset = page.len();
    let end = offset.checked_add(len)?;
    if page.capacity() == 0 {
        *page = crate::assets::acquire_bitmap_buffer_capacity(len);
    }
    page.resize(end, 0);
    if encode_padded_atlas_upload(
        &mut page[offset..end], size, bytes, kind, NOVA_ATLAS_TILE_PADDING,
    ).is_none() {
        page.truncate(offset);
        return None;
    }
    Some(offset..end)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NovaAtlasTextureInfo {
    pub(super) id: AtlasTextureId,
    pub(super) size: Size<DevicePixels>,
}

impl NovaAtlas {
    pub(super) fn memory_profile(&self) -> (crate::MemoryUsage, usize, u64) {
        let state = self.state.lock().expect("nova atlas lock poisoned");
        let tile_bytes = state
            .tiles
            .values()
            .chain(state.fallback_tiles.iter().flatten())
            .chain(state.pending_removals.iter().map(|removal| &removal.tile))
            .map(|tile| {
                let padding = u64::from(tile.padding) * 2;
                (tile.bounds.size.width.0.max(0) as u64 + padding)
                    * (tile.bounds.size.height.0.max(0) as u64 + padding)
                    * atlas_bytes_per_pixel(tile.texture_id.kind) as u64
            })
            .sum();
        (
            crate::MemoryUsage {
                used_bytes: state.upload_bytes.len() as u64,
                capacity_bytes: state.upload_bytes.capacity() as u64,
            },
            state.tiles.len(),
            tile_bytes,
        )
    }
    pub(super) fn new() -> Self {
        let mut state = NovaAtlasState::default();
        // The renderer starts with the BGRA binding shared by its frame slots.
        state.initialize_fallback_tile(AtlasTextureKind::Bgra);
        Self {
            build_entries: Mutex::new(FxHashMap::default()),
            texture_set_generation: AtomicU64::new(state.texture_set_generation),
            placement_generation: AtomicU64::new(state.placement_generation),
            content_generation: AtomicU64::new(state.content_generation),
            scroll_damage_generation: AtomicU64::new(state.scroll_damage_generation),
            pending_removals_flag: AtomicBool::new(!state.pending_removals.is_empty()),
            state: Mutex::new(state),
        }
    }

    /// Publishes the lock-free mirrors of the locked state. Must be called before releasing the
    /// state lock by every method that can change the texture set or the pending removals list.
    fn publish_state_flags(&self, state: &NovaAtlasState) {
        self.texture_set_generation
            .store(state.texture_set_generation, AtomicOrdering::Release);
        self.placement_generation
            .store(state.placement_generation, AtomicOrdering::Release);
        self.content_generation
            .store(state.content_generation, AtomicOrdering::Release);
        self.scroll_damage_generation
            .store(state.scroll_damage_generation, AtomicOrdering::Release);
        self.pending_removals_flag
            .store(!state.pending_removals.is_empty(), AtomicOrdering::Release);
    }

    fn build_entry(&self, key: &AtlasKey) -> Arc<AtlasBuildEntry> {
        let mut entries = self
            .build_entries
            .lock()
            .expect("nova atlas build-entry lock poisoned");
        if let Some(entry) = entries.get(key).and_then(Weak::upgrade) {
            return entry;
        }

        entries.retain(|_, entry| entry.strong_count() != 0);
        let entry = Arc::new(AtlasBuildEntry::default());
        entries.insert(key.clone(), Arc::downgrade(&entry));
        entry
    }

    fn invalidate_build(&self, key: &AtlasKey) {
        let entry = self
            .build_entries
            .lock()
            .expect("nova atlas build-entry lock poisoned")
            .get(key)
            .and_then(Weak::upgrade);
        if let Some(entry) = entry {
            entry.generation.fetch_add(1, AtomicOrdering::AcqRel);
        }
    }

    fn invalidate_builds_matching(&self, mut matches: impl FnMut(&AtlasKey) -> bool) {
        let mut entries = self
            .build_entries
            .lock()
            .expect("nova atlas build-entry lock poisoned");
        entries.retain(|key, weak| {
            let Some(entry) = weak.upgrade() else {
                return false;
            };
            if matches(key) {
                entry.generation.fetch_add(1, AtomicOrdering::AcqRel);
            }
            true
        });
    }

    fn publish_glyph_batch(
        &self,
        keys: &[AtlasKey],
        entries: &[Option<Arc<AtlasBuildEntry>>],
        pending: &mut Vec<PreparedGlyphUpload>,
        pixels: &mut Vec<u8>,
        ready: &mut [Option<AtlasTile>],
    ) {
        if pending.is_empty() {
            return;
        }
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        let first_upload = state.pending_uploads.len();
        let page = state.upload_bytes.adopt(std::mem::take(pixels));
        for PreparedGlyphUpload { index, generation, size, range } in pending.drain(..) {
            let key = &keys[index];
            let entry = entries[index].as_ref().expect("owned glyph build");
            ready[index] = if entry.generation.load(AtomicOrdering::Acquire) != generation {
                state.tiles.get(key).copied()
            } else if let Some(tile) = state.tiles.get(key).copied() {
                Some(tile)
            } else {
                let pixels = match range {
                    Some(range) => TilePixels::Encoded { page, range },
                    None => TilePixels::Raw(&[]),
                };
                state.publish_new_tile(key.clone(), size, pixels)
            };
        }
        let unused = (state.pending_uploads.len() == first_upload)
            .then(|| state.upload_bytes.discard_last(page));
        self.publish_state_flags(&state);
        drop(state);
        if let Some(page) = unused {
            crate::assets::release_bitmap_buffer(page);
        }
    }

    fn lookup_or_restore_tile(&self, key: &AtlasKey) -> Option<AtlasTile> {
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        if let Some(tile) = state.tiles.get(key) {
            return Some(*tile);
        }

        if matches!(key, AtlasKey::Image(_))
            && let Some(index) = state
                .pending_removals
                .iter()
                .rposition(|pending| pending.key == *key)
        {
            let pending = state.pending_removals.swap_remove(index);
            state.tiles.insert(pending.key, pending.tile);
            self.publish_state_flags(&state);
            return Some(pending.tile);
        }

        None
    }

    /// Monotonic counter identifying the current set of atlas textures without locking.
    pub(super) fn texture_set_generation(&self) -> u64 {
        self.texture_set_generation.load(AtomicOrdering::Acquire)
    }

    pub(super) fn trim(&self, level: GpuiMemoryTrimLevel) {
        if matches!(level, GpuiMemoryTrimLevel::Aggressive) {
            self.invalidate_builds_matching(|_| true);
        }

        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        match level {
            GpuiMemoryTrimLevel::Light | GpuiMemoryTrimLevel::Moderate => {
                if state.pending_uploads.is_empty() {
                    let upload_bytes = std::mem::take(&mut state.upload_bytes);
                    upload_bytes.release();
                    state.pending_uploads.shrink_to(0);
                }
            }
            GpuiMemoryTrimLevel::Aggressive => {
                let previous_generation = state.texture_set_generation;
                let previous_content_generation = state.content_generation;
                let previous_scroll_damage_generation = state.scroll_damage_generation;
                let next_tile_id = state.next_tile_id;
                let placement_generation = state.placement_generation;
                *state = NovaAtlasState {
                    next_tile_id,
                    ..Default::default()
                };
                state.initialize_fallback_tile(AtlasTextureKind::Bgra);
                state.placement_generation = placement_generation.wrapping_add(1);
                // No per-identity proof survives a destructive reset.
                state.scroll_damage_generation = previous_scroll_damage_generation.wrapping_add(1);
                // Keep the generation monotonic across the reset so a renderer that synced
                // before the reset can never observe a stale-but-equal value.
                state.texture_set_generation = previous_generation
                    .wrapping_add(state.texture_set_generation)
                    .wrapping_add(1);
                state.content_generation = previous_content_generation
                    .wrapping_add(state.content_generation)
                    .wrapping_add(1);
            }
        }
        self.publish_state_flags(&state);
    }

    pub(super) fn texture_infos(&self) -> Vec<NovaAtlasTextureInfo> {
        let state = self.state.lock().expect("nova atlas lock poisoned");
        state
            .texture_lists
            .iter()
            .flat_map(|list| {
                list.textures.iter().filter_map(|texture| {
                    texture.as_ref().map(|texture| NovaAtlasTextureInfo {
                        id: texture.id,
                        size: texture.size,
                    })
                })
            })
            .collect()
    }

    /// Same-ID refreshes change glyph pixels without changing placement.
    /// Use the existing atlas publication boundary; resident hits need no lock.
    pub(super) fn scroll_content_generation(&self) -> u64 {
        self.content_generation.load(AtomicOrdering::Acquire)
    }

    pub(super) fn scroll_damage_generation(&self) -> u64 {
        self.scroll_damage_generation.load(AtomicOrdering::Acquire)
    }

    /// Return exact changed/removed logical tile IDs for the requested
    /// epoch interval. Missing history or a destructive reset returns None
    /// and requires conservative invalidation of all raster textures.
    pub(super) fn scroll_damage_since(&self, previous: u64, current: u64) -> Option<FxHashSet<u32>> {
        if previous == current { return Some(FxHashSet::default()); }
        let state = self.state.lock().expect("nova atlas lock poisoned");
        if previous > current || current > state.scroll_damage_generation { return None; }
        let mut cursor = previous;
        let mut dirty = FxHashSet::default();
        for &(generation, id) in &state.scroll_damage {
            if generation <= previous { continue; }
            if generation > current { break; }
            if cursor.checked_add(1) != Some(generation) { return None; }
            dirty.insert(id);
            cursor = generation;
        }
        (cursor == current).then_some(dirty)
    }

    /// Snapshot only requested logical glyph placements. A miss never
    /// samples an evicted allocation or a page whose upload is still queued.
    /// The ordinary atlas upload path can make the next presentation eligible.
    pub(super) fn ready_scroll_glyphs(&self, ids: &[(AtlasTextureId, u32)]) -> Option<FxHashMap<crate::TileId, AtlasTile>> {
        self.ready_composite_glyphs(ids, false)
    }

    /// LCD coverage may be sampled only against the final root background.
    /// A transparent cached tile must never bake those color channels.
    pub(super) fn ready_root_glyphs(&self, ids: &[(AtlasTextureId, u32)]) -> Option<FxHashMap<crate::TileId, AtlasTile>> {
        self.ready_composite_glyphs(ids, cfg!(target_os = "windows"))
    }

    /// Validate already encoded physical placements without allocating a
    /// second placement map. None means uploads still need publication.
    /// A same-ID pixel refresh does not change a root's sampled UVs.
    pub(super) fn root_placements_match(&self, tiles: &[AtlasTile]) -> Option<bool> {
        let state = self.state.lock().expect("nova atlas lock poisoned");
        if !state.pending_uploads.is_empty() { return None; }
        Some(tiles.iter().all(|tile| {
            state.placements.get(&tile.tile_id).is_some_and(|(current, _)| current == tile)
        }))
    }

    fn ready_composite_glyphs(&self, ids: &[(AtlasTextureId, u32)], lcd: bool) -> Option<FxHashMap<crate::TileId, AtlasTile>> {
        let state = self.state.lock().expect("nova atlas lock poisoned");
        if !state.pending_uploads.is_empty() { return None; }
        ids.iter().map(|(_, id)| {
            let id = crate::TileId(*id);
            let tile = state.placements.get(&id)?.0;
            (matches!(tile.texture_id.kind, AtlasTextureKind::Monochrome | AtlasTextureKind::Bgra | AtlasTextureKind::Rgba)
                || (lcd && tile.texture_id.kind == AtlasTextureKind::Subpixel))
                .then_some((id, tile))
        }).collect()
    }

    pub(super) fn has_pending_removals(&self) -> bool {
        self.pending_removals_flag.load(AtomicOrdering::Acquire)
    }

    /// Returns whether at least one queued atlas retirement is no longer referenced by the Scene
    /// that is about to be submitted.
    pub(super) fn has_retirable_pending_removals(
        &self,
        live_tiles: &FxHashSet<(AtlasTextureId, u32)>,
    ) -> bool {
        let state = self.state.lock().expect("nova atlas lock poisoned");
        // The preflight often stops on the first unprotected removal. Avoid
        // building an index until a sufficiently large scene has many misses.
        let mut lookup = LiveAtlasTileLookup::new(
            live_tiles,
            if live_tiles.len() > 64 { 16 } else { 0 },
        );
        state.pending_removals.iter().any(|pending| {
            !lookup.contains(pending.tile.texture_id, pending.tile.tile_id.0)
        })
    }

    /// Applies queued atlas retirements except for allocations referenced by the Scene that is
    /// about to be submitted.
    ///
    /// remove/remove_image remove keys from the CPU lookup immediately, but the retained Scene
    /// stores AtlasTile identities directly. Deallocating such a tile before encoding that Scene
    /// would make a valid PolychromeSprite sample freed or reused atlas memory. Protected removals
    /// stay queued and can either be resurrected by ensure_tile_with or retired once a later Scene
    /// no longer references them.
    pub(super) fn apply_pending_removals_except(
        &self,
        live_tiles: &FxHashSet<(AtlasTextureId, u32)>,
    ) {
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        // Unlike preflight, retirement visits every item. One logical miss is
        // worth indexing for a multi-item batch; one or two removals can scan.
        let mut lookup = LiveAtlasTileLookup::new(
            live_tiles,
            if state.pending_removals.len() > 2 && !live_tiles.is_empty() {
                1
            } else {
                0
            },
        );
        let pending_removals = std::mem::take(&mut state.pending_removals);
        for pending in pending_removals {
            if lookup.contains(pending.tile.texture_id, pending.tile.tile_id.0) {
                state.pending_removals.push(pending);
            } else {
                state.deallocate_tile(pending.tile);
            }
        }
        self.publish_state_flags(&state);
    }

    #[cfg(test)]
    pub(super) fn apply_pending_removals(&self) {
        self.apply_pending_removals_except(&FxHashSet::default());
    }
}

impl PlatformAtlas for NovaAtlas {
    fn ensure_tile_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        if let Some(tile) = self.lookup_or_restore_tile(&key) {
            return Ok(Some(tile));
        }

        let build_entry = self.build_entry(&key);
        let _build_guard = build_entry
            .build
            .lock()
            .expect("nova atlas per-key build lock poisoned");

        // Another caller for this exact key may have completed while we waited on the per-key
        // gate. Re-check before doing any expensive rasterization/decoding.
        if let Some(tile) = self.lookup_or_restore_tile(&key) {
            return Ok(Some(tile));
        }

        let generation = build_entry.generation.load(AtomicOrdering::Acquire);
        let Some((size, bytes)) = build()? else {
            return Ok(None);
        };

        let mut state = self.state.lock().expect("nova atlas lock poisoned");

        // remove/clear/trim invalidates in-flight ownership before mutating atlas state. If that
        // happened while the expensive builder was running, its output belongs to the old
        // generation and must never repopulate the atlas after removal.
        if build_entry.generation.load(AtomicOrdering::Acquire) != generation {
            return Ok(state.tiles.get(&key).copied());
        }

        if let Some(tile) = state.tiles.get(&key) {
            return Ok(Some(*tile));
        }

        let image_key = match &key {
            AtlasKey::Image(params) => Some((params.image_id, params.frame_slot)),
            _ => None,
        };
        let tile = state.publish_new_tile(key, size, TilePixels::Raw(&bytes));
        self.publish_state_flags(&state);
        drop(state);
        if let Some((image_id, frame_slot)) = image_key {
            log::trace!(target: "gpui::diagnostics",
                "image_atlas stage=allocate image_id={image_id:?} frame_slot={frame_slot} size_px={}x{} staged_bytes={}",
                size.width.0, size.height.0, bytes.len());
        }
        Ok(tile)
    }

    fn refresh_tile_with<'a>(
        &self,
        key: &AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        let build_entry = self.build_entry(key);
        let _build_guard = build_entry
            .build
            .lock()
            .expect("nova atlas per-key build lock poisoned");
        let generation = build_entry.generation.load(AtomicOrdering::Acquire);

        let Some((size, bytes)) = build()? else {
            return Ok(None);
        };
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        if build_entry.generation.load(AtomicOrdering::Acquire) != generation {
            return Ok(state.tiles.get(key).copied());
        }
        if let Some(tile) = state.tiles.get(key).copied() {
            if tile.bounds.size == size {
                if state.enqueue_tile_upload(
                    tile.texture_id,
                    key.texture_kind(),
                    tile.bounds.origin,
                    size,
                    bytes.as_ref(),
                    tile.padding,
                ) {
                    state.record_scroll_damage(tile.tile_id);
                    self.publish_state_flags(&state);
                    return Ok(Some(tile));
                }
                log::warn!(
                    "nova atlas tile update failed; keeping previous tile: kind={:?}",
                    key.texture_kind()
                );
                return Ok(Some(tile));
            }
        }

        let previous = state.tiles.get(key).copied();
        let allocated = state.allocate_and_upload(key, size, TilePixels::Raw(bytes.as_ref()));
        let Some(allocated) = allocated else {
            let texture_kind = key.texture_kind();
            if state.full_kinds_logged.insert(texture_kind) {
                log::warn!(
                    concat!(
                        "nova atlas refresh deferred; atlas allocation is unavailable and no fallback image ",
                        "will be reported as resident: kind={:?} size={}x{}"
                    ),
                    texture_kind,
                    size.width.0.max(1),
                    size.height.0.max(1)
                );
            }
            self.publish_state_flags(&state);
            return Ok(previous);
        };

        if let Some(previous) = state.tiles.insert(key.clone(), allocated) {
            state.pending_removals.push(PendingAtlasRemoval {
                key: key.clone(),
                tile: previous,
            });
        }
        self.publish_state_flags(&state);
        Ok(Some(allocated))
    }

    fn ensure_glyph_with(
        &self,
        params: &RenderGlyphParams,
        build: &mut dyn FnMut() -> Result<GlyphRasterization>,
    ) -> Result<Option<AtlasTile>> {
        let key = AtlasKey::from(params.clone());
        let mut build_tile = || {
            let (size, bytes) = glyph_bitmap(build()?);
            Ok(Some((size, Cow::Owned(bytes))))
        };
        self.ensure_tile_with(key, &mut build_tile)
    }

    fn ensure_glyphs_with(
        &self,
        params: &[RenderGlyphParams],
        build: &mut dyn FnMut(usize, &RenderGlyphParams) -> Result<GlyphRasterization>,
    ) -> Result<Vec<Option<AtlasTile>>> {
        // Bound the number of simultaneously owned glyph bitmaps and key
        // gates. Contended keys fall back only AFTER releasing other gates.
        const ALLOCATION_BATCH: usize = 4;
        const BATCH_BITMAP_BYTES: usize = 2 * 1024 * 1024;
        let mut output = Vec::with_capacity(params.len());
        for (batch_index, group) in params.chunks(ALLOCATION_BATCH).enumerate() {
            let batch_start = batch_index * ALLOCATION_BATCH;
            let keys: Vec<_> = group.iter().cloned().map(AtlasKey::Glyph).collect();
            let mut ready: Vec<_> = {
                let state = self.state.lock().expect("nova atlas lock poisoned");
                keys.iter().map(|key| state.tiles.get(key).copied()).collect()
            };
            let entries: Vec<_> = keys.iter().zip(&ready).map(|(key, tile)| {
                tile.is_none().then(|| self.build_entry(key))
            }).collect();
            let mut guards = Vec::with_capacity(group.len());
            let mut deferred = Vec::new();
            let mut pending = Vec::new();
            let mut pixels = Vec::new();
            for (index, entry) in entries.iter().enumerate() {
                let Some(entry) = entry else { continue };
                let Ok(guard) = entry.build.try_lock() else {
                    deferred.push(index);
                    continue;
                };
                guards.push(guard);
                if let Some(tile) = self.lookup_or_restore_tile(&keys[index]) {
                    ready[index] = Some(tile);
                    continue;
                }
                let generation = entry.generation.load(AtomicOrdering::Acquire);
                let (size, bytes) = glyph_bitmap(build(batch_start + index, &group[index])?);
                let range = encode_glyph_upload(&mut pixels, keys[index].texture_kind(), size, &bytes);
                pending.push(PreparedGlyphUpload { index, generation, size, range });
                if pixels.capacity() >= BATCH_BITMAP_BYTES {
                    self.publish_glyph_batch(&keys, &entries, &mut pending, &mut pixels, &mut ready);
                }
            }
            self.publish_glyph_batch(&keys, &entries, &mut pending, &mut pixels, &mut ready);
            drop(guards);
            for index in deferred {
                ready[index] = self.ensure_glyph_with(&group[index], &mut || {
                    build(batch_start + index, &group[index])
                })?;
            }
            output.extend(ready);
        }
        Ok(output)
    }

    fn supports_parallel_glyphs(&self) -> bool {
        true
    }

    fn lookup_glyphs(
        &self,
        params: &[Option<&RenderGlyphParams>],
        output: &mut [Option<AtlasTile>],
    ) {
        assert_eq!(params.len(), output.len());
        if params.iter().all(Option::is_none) {
            output.fill(None);
            return;
        }
        let state = self.state.lock().expect("nova atlas lock poisoned");
        for (params, tile) in params.iter().zip(output) {
            *tile = params.and_then(|params| state.tiles.get(&AtlasKey::Glyph(params.clone())).copied());
        }
    }

    fn clear_glyphs(&self) {
        self.invalidate_builds_matching(|key| matches!(key, AtlasKey::Glyph(_)));
        let keys = {
            let state = self.state.lock().expect("nova atlas lock poisoned");
            state
                .tiles
                .keys()
                .filter(|key| matches!(key, AtlasKey::Glyph(_)))
                .cloned()
                .collect::<Vec<_>>()
        };
        for key in keys {
            self.remove(&key);
        }
    }

    fn remove(&self, key: &AtlasKey) {
        self.invalidate_build(key);
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        if let Some(tile) = state.tiles.remove(key) {
            if !state.is_fallback_tile(tile) {
                state.pending_removals.push(PendingAtlasRemoval {
                    key: key.clone(),
                    tile,
                });
                self.publish_state_flags(&state);
            }
        }
    }

    fn remove_image(&self, image_id: ImageId) {
        self.invalidate_builds_matching(
            |key| matches!(key, AtlasKey::Image(params) if params.image_id == image_id),
        );
        let mut state = self.state.lock().expect("nova atlas lock poisoned");
        let keys = state
            .tiles
            .keys()
            .filter(|key| matches!(key, AtlasKey::Image(params) if params.image_id == image_id))
            .cloned()
            .collect::<Vec<_>>();
        let mut queued_removal = false;
        for key in keys {
            if let Some(tile) = state.tiles.remove(&key) {
                if state.is_fallback_tile(tile) {
                    continue;
                }
                state
                    .pending_removals
                    .push(PendingAtlasRemoval { key, tile });
                queued_removal = true;
            }
        }
        if queued_removal {
            self.publish_state_flags(&state);
        }
    }
}

fn glyph_bitmap(raster: GlyphRasterization) -> (Size<DevicePixels>, Vec<u8>) {
    match raster {
        GlyphRasterization::Bitmap { size, bytes } => (size, bytes),
        GlyphRasterization::ColorLayers {
            size,
            layers,
            fallback,
        } => {
            let width = usize::try_from(size.width.0).ok();
            let height = usize::try_from(size.height.0).ok();
            let Some((width, height)) = width.zip(height) else {
                return (fallback.size, fallback.bytes);
            };
            let mut pixels = vec![[0.0f32; 4]; width.saturating_mul(height)];
            for layer in layers {
                let layer_width = usize::try_from(layer.bounds.size.width.0).unwrap_or(0);
                let layer_height = usize::try_from(layer.bounds.size.height.0).unwrap_or(0);
                for layer_y in 0..layer_height {
                    let destination_y = layer.bounds.origin.y.0 + layer_y as i32;
                    if destination_y < 0 || destination_y >= size.height.0 {
                        continue;
                    }
                    for layer_x in 0..layer_width {
                        let destination_x = layer.bounds.origin.x.0 + layer_x as i32;
                        if destination_x < 0 || destination_x >= size.width.0 {
                            continue;
                        }
                        let alpha_index = layer_y * layer_width + layer_x;
                        let Some(mask) = layer.alpha.get(alpha_index) else {
                            continue;
                        };
                        let source_alpha = f32::from(*mask) / 255.0 * layer.color.a;
                        let destination_index =
                            destination_y as usize * width + destination_x as usize;
                        let destination = &mut pixels[destination_index];
                        let destination_alpha = destination[3];
                        let output_alpha =
                            source_alpha + destination_alpha * (1.0 - source_alpha);
                        if output_alpha > 0.0 {
                            let retained = destination_alpha * (1.0 - source_alpha);
                            destination[0] = (layer.color.b * source_alpha
                                + destination[0] * retained)
                                / output_alpha;
                            destination[1] = (layer.color.g * source_alpha
                                + destination[1] * retained)
                                / output_alpha;
                            destination[2] = (layer.color.r * source_alpha
                                + destination[2] * retained)
                                / output_alpha;
                        }
                        destination[3] = output_alpha;
                    }
                }
            }
            let bytes = pixels
                .into_iter()
                .flat_map(|pixel| {
                    pixel.map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8)
                })
                .collect();
            (size, bytes)
        }
    }
}

fn preferred_atlas_axis_size(content_axis: i32) -> Option<u32> {
    let padded = u32::try_from(content_axis.max(1))
        .ok()?
        .saturating_add(NOVA_ATLAS_TILE_PADDING.saturating_mul(2));
    let floor = if padded > NOVA_DEFAULT_ATLAS_SIZE {
        NOVA_LARGE_IMAGE_ATLAS_SIZE
    } else {
        NOVA_DEFAULT_ATLAS_SIZE
    };
    Some(padded.max(floor).min(NOVA_MAX_ATLAS_SIZE))
}

fn padded_content_texture_size(content_size: Size<DevicePixels>) -> Option<(u32, u32)> {
    let width = u32::try_from(content_size.width.0.max(1))
        .ok()?
        .saturating_add(NOVA_ATLAS_TILE_PADDING.saturating_mul(2));
    let height = u32::try_from(content_size.height.0.max(1))
        .ok()?
        .saturating_add(NOVA_ATLAS_TILE_PADDING.saturating_mul(2));
    (width <= NOVA_MAX_ATLAS_SIZE && height <= NOVA_MAX_ATLAS_SIZE).then_some((width, height))
}

fn image_prefers_dedicated_texture(content_size: Size<DevicePixels>) -> bool {
    let width = u32::try_from(content_size.width.0.max(1)).unwrap_or(u32::MAX);
    let height = u32::try_from(content_size.height.0.max(1)).unwrap_or(u32::MAX);
    let area = u64::from(width).saturating_mul(u64::from(height));
    let shared_page_area =
        u64::from(NOVA_DEFAULT_ATLAS_SIZE).saturating_mul(u64::from(NOVA_DEFAULT_ATLAS_SIZE));
    area >= shared_page_area / NOVA_DEDICATED_IMAGE_AREA_DIVISOR
        || width > NOVA_DEDICATED_IMAGE_AXIS_THRESHOLD
        || height > NOVA_DEDICATED_IMAGE_AXIS_THRESHOLD
}

impl NovaAtlasState {
    fn initialize_fallback_tile(&mut self, texture_kind: AtlasTextureKind) {
        let index = atlas_kind_index(texture_kind);
        if self.fallback_tiles[index].is_some() {
            return;
        }
        // A format gets its compact shared page when it first needs a tile.
        let list = &mut self.texture_lists[index];
        if Self::push_texture_with_size(
            texture_kind,
            NOVA_STARTUP_ATLAS_SIZE,
            NOVA_STARTUP_ATLAS_SIZE,
            list,
        )
        .is_none()
        {
            return;
        }
        self.texture_set_generation = self.texture_set_generation.wrapping_add(1);
        let size = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let bytes = fallback_atlas_bytes(texture_kind);
        self.fallback_tiles[index] = self.allocate_and_upload_kind(texture_kind, size, bytes);
    }

    pub(super) fn fallback_tile(&self, texture_kind: AtlasTextureKind) -> Option<AtlasTile> {
        self.fallback_tiles[atlas_kind_index(texture_kind)]
    }

    #[cfg(test)]
    pub(super) fn disable_allocator_for_test(&mut self, texture_kind: AtlasTextureKind) {
        self.initialize_fallback_tile(texture_kind);
        self.disabled_kinds.insert(texture_kind);
    }

    fn publish_new_tile(
        &mut self,
        key: AtlasKey,
        size: Size<DevicePixels>,
        pixels: TilePixels<'_>,
    ) -> Option<AtlasTile> {
        let texture_kind = key.texture_kind();
        self.initialize_fallback_tile(texture_kind);
        let Some(tile) = self.allocate_and_upload(&key, size, pixels) else {
            if self.full_kinds_logged.insert(texture_kind) {
                log::warn!(
                    concat!(
                        "nova atlas allocation deferred; atlas allocation is unavailable and the shared fallback ",
                        "tile will be used: kind={:?} size={}x{}"
                    ),
                    texture_kind,
                    size.width.0.max(1),
                    size.height.0.max(1)
                );
            }
            return self.fallback_tile(texture_kind);
        };
        self.tiles.insert(key, tile);
        Some(tile)
    }

    fn allocate_and_upload(
        &mut self,
        key: &AtlasKey,
        size: Size<DevicePixels>,
        pixels: TilePixels<'_>,
    ) -> Option<AtlasTile> {
        let dedicated = matches!(key, AtlasKey::Image(_)) && image_prefers_dedicated_texture(size);
        self.allocate_and_upload_kind_with_placement(key.texture_kind(), size, pixels, dedicated)
    }

    pub(super) fn allocate_and_upload_kind(
        &mut self,
        texture_kind: AtlasTextureKind,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Option<AtlasTile> {
        self.allocate_and_upload_kind_with_placement(texture_kind, size, TilePixels::Raw(bytes), false)
    }

    fn allocate_and_upload_kind_with_placement(
        &mut self,
        texture_kind: AtlasTextureKind,
        size: Size<DevicePixels>,
        pixels: TilePixels<'_>,
        dedicated: bool,
    ) -> Option<AtlasTile> {
        #[cfg(test)]
        if self.disabled_kinds.contains(&texture_kind) {
            return None;
        }

        if let TilePixels::Raw(bytes) = &pixels {
            if bytes.len() < atlas_source_byte_len(size, texture_kind)? {
                return None;
            }
        }
        let width = size.width.0.max(1) as u32;
        let height = size.height.0.max(1) as u32;
        let padded_width = width.saturating_add(NOVA_ATLAS_TILE_PADDING.saturating_mul(2));
        let padded_height = height.saturating_add(NOVA_ATLAS_TILE_PADDING.saturating_mul(2));
        if padded_width > NOVA_MAX_ATLAS_SIZE || padded_height > NOVA_MAX_ATLAS_SIZE {
            return None;
        }

        let allocation_size = etagere::Size::new(
            i32::try_from(padded_width).ok()?,
            i32::try_from(padded_height).ok()?,
        );
        let (texture_id, allocation_id, allocation_min_x, allocation_min_y) =
            self.allocate_in_texture(texture_kind, size, allocation_size, dedicated)?;

        let origin = Point {
            x: DevicePixels(
                allocation_min_x.saturating_add(i32::try_from(NOVA_ATLAS_TILE_PADDING).ok()?),
            ),
            y: DevicePixels(
                allocation_min_y.saturating_add(i32::try_from(NOVA_ATLAS_TILE_PADDING).ok()?),
            ),
        };
        let uploaded = match pixels {
            TilePixels::Raw(bytes) => self.enqueue_new_tile_upload(
                texture_id, texture_kind, origin, size, bytes, NOVA_ATLAS_TILE_PADDING,
            ),
            TilePixels::Encoded { page, range } => self.enqueue_encoded_tile_upload(
                texture_id, origin, size, page, range,
            ),
        };
        if !uploaded {
            self.deallocate_texture_allocation(texture_id, allocation_id);
            return None;
        }
        let tile_id = crate::TileId(self.next_tile_id);
        self.next_tile_id = self
            .next_tile_id
            .checked_add(1)
            .expect("Nova logical tile IDs exhausted");
        let tile = AtlasTile {
            texture_id,
            tile_id,
            padding: NOVA_ATLAS_TILE_PADDING,
            bounds: Bounds { origin, size },
        };
        self.placements.insert(tile_id, (tile, allocation_id));
        self.full_kinds_logged.remove(&texture_kind);
        Some(tile)
    }

    fn allocate_in_texture(
        &mut self,
        texture_kind: AtlasTextureKind,
        content_size: Size<DevicePixels>,
        allocation_size: etagere::Size,
        dedicated: bool,
    ) -> Option<(AtlasTextureId, AllocId, i32, i32)> {
        if !dedicated {
            let list = &mut self.texture_lists[atlas_kind_index(texture_kind)];
            for texture in list.textures.iter_mut().flatten() {
                if texture.dedicated {
                    continue;
                }
                if let Some(allocation) = texture.allocator.allocate(allocation_size) {
                    texture.live_tile_count = texture.live_tile_count.saturating_add(1);
                    return Some((
                        texture.id,
                        allocation.id,
                        allocation.rectangle.min.x,
                        allocation.rectangle.min.y,
                    ));
                }
            }
        }

        let (width, height) = if dedicated {
            padded_content_texture_size(content_size)?
        } else {
            (
                preferred_atlas_axis_size(content_size.width.0)?,
                preferred_atlas_axis_size(content_size.height.0)?,
            )
        };
        // Atlas growth is governed by live resource ownership and the backend's maximum texture
        // dimension, not a process-global byte or texture-count ceiling. Empty textures are
        // retired when their last tile is deallocated.
        self.texture_set_generation = self.texture_set_generation.wrapping_add(1);
        let list = &mut self.texture_lists[atlas_kind_index(texture_kind)];
        let texture = Self::push_texture_with_size(texture_kind, width, height, list)?;
        texture.dedicated = dedicated;
        let allocation = texture.allocator.allocate(allocation_size)?;
        texture.live_tile_count = texture.live_tile_count.saturating_add(1);
        Some((
            texture.id,
            allocation.id,
            allocation.rectangle.min.x,
            allocation.rectangle.min.y,
        ))
    }

    fn push_texture_with_size(
        texture_kind: AtlasTextureKind,
        width: u32,
        height: u32,
        list: &mut NovaAtlasTextureList,
    ) -> Option<&mut NovaAtlasTexture> {
        let size = Size {
            width: DevicePixels(i32::try_from(width).ok()?),
            height: DevicePixels(i32::try_from(height).ok()?),
        };
        let index = list.free_list.pop();
        let texture = NovaAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(list.textures.len()) as u32,
                kind: texture_kind,
            },
            size,
            allocator: BucketedAtlasAllocator::new(etagere::Size::new(
                i32::try_from(width).ok()?,
                i32::try_from(height).ok()?,
            )),
            live_tile_count: 0,
            dedicated: false,
        };

        if let Some(index) = index {
            list.textures[index] = Some(texture);
            list.textures.get_mut(index).and_then(Option::as_mut)
        } else {
            list.textures.push(Some(texture));
            list.textures.last_mut().and_then(Option::as_mut)
        }
    }

    fn record_scroll_damage(&mut self, id: crate::TileId) {
        const HISTORY_LIMIT: usize = 512;
        self.scroll_damage_generation = self.scroll_damage_generation.wrapping_add(1);
        if self.scroll_damage.len() == HISTORY_LIMIT {
            self.scroll_damage.pop_front();
        }
        self.scroll_damage.push_back((self.scroll_damage_generation, id.0));
    }

    fn deallocate_tile(&mut self, tile: AtlasTile) {
        if self.is_fallback_tile(tile) {
            return;
        }
        self.relocated_tiles.remove(&tile.tile_id);
        if let Some((placement, allocation)) = self.placements.remove(&tile.tile_id) {
            self.record_scroll_damage(tile.tile_id);
            self.deallocate_texture_allocation(placement.texture_id, allocation);
        }
    }

    fn deallocate_texture_allocation(
        &mut self,
        texture_id: AtlasTextureId,
        allocation_id: AllocId,
    ) {
        let should_remove_pending_uploads = {
            let list = &mut self.texture_lists[atlas_kind_index(texture_id.kind)];
            let Some(index) = usize::try_from(texture_id.index).ok() else {
                return;
            };
            let Some(texture) = list.textures.get_mut(index).and_then(Option::as_mut) else {
                return;
            };
            texture.allocator.deallocate(allocation_id);
            texture.live_tile_count = texture.live_tile_count.saturating_sub(1);
            if texture.live_tile_count == 0
                && let Some(texture_slot) = list.textures.get_mut(index)
            {
                *texture_slot = None;
                list.free_list.push(index);
                true
            } else {
                false
            }
        };
        if should_remove_pending_uploads {
            self.texture_set_generation = self.texture_set_generation.wrapping_add(1);
            self.remove_pending_uploads(texture_id);
        }
    }

    fn is_fallback_tile(&self, tile: AtlasTile) -> bool {
        self.fallback_tiles
            .iter()
            .flatten()
            .any(|fallback_tile| *fallback_tile == tile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageId, ImagePixelFormat, RenderImageParams, size};

    #[test]
    fn medium_axis_uses_default_atlas_size() {
        assert_eq!(
            preferred_atlas_axis_size(1296),
            Some(NOVA_DEFAULT_ATLAS_SIZE)
        );
    }

    #[test]
    fn axis_larger_than_default_atlas_uses_large_atlas_size() {
        assert_eq!(
            preferred_atlas_axis_size(2304),
            Some(NOVA_LARGE_IMAGE_ATLAS_SIZE)
        );
    }

    #[test]
    fn fullscreen_image_prefers_exact_dedicated_texture() {
        let image_size = size(DevicePixels(2304), DevicePixels(1296));
        assert!(image_prefers_dedicated_texture(image_size));
        assert_eq!(padded_content_texture_size(image_size), Some((2306, 1298)));
    }

    #[test]
    fn map_tile_remains_shared_atlas_candidate() {
        assert!(!image_prefers_dedicated_texture(size(
            DevicePixels(512),
            DevicePixels(512)
        )));
    }

    #[test]
    fn glyph_batch_publishes_distinct_tiles_and_reuses_resident_keys() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let params: Vec<_> = (0..5).map(|glyph| RenderGlyphParams {
            font_id: crate::FontId(0),
            glyph_id: crate::GlyphId(glyph),
            font_size: crate::px(12.0),
            subpixel_variant: Point::default(),
            scale_factor: 1.0,
            grayscale_antialiasing: true,
            is_emoji: false,
            is_cjk: false,
        }).collect();
        let mut builds = [0; 5];
        let tiles = atlas.ensure_glyphs_with(&params, &mut |index, glyph| {
            assert_eq!(*glyph, params[index]);
            builds[index] += 1;
            Ok(GlyphRasterization::Bitmap {
                size: size(DevicePixels(2), DevicePixels(2)),
                bytes: vec![255; 4],
            })
        }).expect("glyph batch");
        assert_eq!(builds, [1; 5]);
        assert!(tiles.iter().all(Option::is_some));
        // The first monochrome batch also uploads its format's fallback tile.
        assert_eq!(atlas.pending_upload_count_for_test(), 6);
        let repeated = atlas.ensure_glyphs_with(&params, &mut |_, _| {
            anyhow::bail!("resident glyph must not rebuild")
        }).expect("resident batch");
        assert_eq!(tiles, repeated);
        let keys = [Some(&params[4]), None, Some(&params[0]), Some(&params[4])];
        let mut looked_up = [None; 4];
        atlas.lookup_glyphs(&keys, &mut looked_up);
        assert_eq!(looked_up, [tiles[4], None, tiles[0], tiles[4]]);
        assert_eq!(atlas.pending_upload_count_for_test(), 6);
    }

    #[test]
    fn glyph_batch_rejects_invalidated_build() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let params = RenderGlyphParams {
            font_id: crate::FontId(0),
            glyph_id: crate::GlyphId(1),
            font_size: crate::px(12.0),
            subpixel_variant: Point::default(),
            scale_factor: 1.0,
            grayscale_antialiasing: true,
            is_emoji: false,
            is_cjk: false,
        };
        let result = atlas.ensure_glyphs_with(std::slice::from_ref(&params), &mut |_, params| {
            atlas.remove(&AtlasKey::Glyph(params.clone()));
            Ok(GlyphRasterization::Bitmap {
                size: size(DevicePixels(2), DevicePixels(2)),
                bytes: vec![255; 4],
            })
        }).expect("invalidated batch");
        assert_eq!(result, vec![None]);
        assert_eq!(atlas.pending_upload_count_for_test(), 0);
    }

    #[test]
    fn queued_tile_upload_advances_atlas_content_generation() {
        let mut state = NovaAtlasState::default();
        let generation = state.content_generation;

        assert!(state.enqueue_tile_upload(
            AtlasTextureId {
                index: 0,
                kind: AtlasTextureKind::Rgba,
            },
            AtlasTextureKind::Rgba,
            Point {
                x: DevicePixels(0),
                y: DevicePixels(0),
            },
            size(DevicePixels(1), DevicePixels(1)),
            &[0, 0, 0, 255],
            0,
        ));
        assert_ne!(state.content_generation, generation);
    }

    #[test]
    fn deallocating_last_texture_tile_removes_pending_uploads() {
        let mut state = NovaAtlasState::default();
        let tile = state
            .allocate_and_upload_kind(
                AtlasTextureKind::Rgba,
                Size {
                    width: DevicePixels(1),
                    height: DevicePixels(1),
                },
                &[1, 2, 3, 4],
            )
            .expect("test tile should allocate");

        assert_eq!(state.pending_uploads.len(), 1);

        state.deallocate_tile(tile);

        assert!(state.pending_uploads.is_empty());
        assert!(
            state.texture_lists[atlas_kind_index(AtlasTextureKind::Rgba)]
                .textures
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn removed_tile_is_not_reused_until_pending_removals_are_applied() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let first_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let second_key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(2),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let pixels = vec![255; 64 * 64 * NOVA_ATLAS_BYTES_PER_PIXEL];
        let first_tile = atlas
            .ensure_tile_with(first_key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(64), DevicePixels(64)),
                    Cow::Borrowed(pixels.as_slice()),
                )))
            })
            .expect("first tile allocation should succeed")
            .expect("first tile should exist");

        atlas.remove(&first_key);
        assert!(atlas.has_pending_removals());
        let second_tile = atlas
            .ensure_tile_with(second_key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(64), DevicePixels(64)),
                    Cow::Borrowed(pixels.as_slice()),
                )))
            })
            .expect("second tile allocation should succeed")
            .expect("second tile should exist");

        assert_ne!(first_tile.bounds, second_tile.bounds);
        atlas.apply_pending_removals();
        assert!(!atlas.has_pending_removals());
    }

    #[test]
    fn scene_live_tile_blocks_pending_retirement_until_no_longer_referenced() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(29),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let tile = atlas
            .ensure_tile_with(key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[1, 2, 3, 4]),
                )))
            })
            .expect("test image should allocate")
            .expect("test image should have a tile");

        atlas.remove(&key);
        assert!(atlas.has_pending_removals());

        let mut live_tiles = FxHashSet::default();
        live_tiles.insert((tile.texture_id, tile.tile_id.0));
        assert!(!atlas.has_retirable_pending_removals(&live_tiles));
        atlas.apply_pending_removals_except(&live_tiles);
        assert!(atlas.has_pending_removals());

        let build_called = std::cell::Cell::new(false);
        let restored = atlas
            .ensure_tile_with(key.clone(), &mut || {
                build_called.set(true);
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[5, 6, 7, 8]),
                )))
            })
            .expect("scene-live pending image should be restorable")
            .expect("scene-live pending image should keep its tile");
        assert_eq!(restored, tile);
        assert!(!build_called.get());
        assert!(!atlas.has_pending_removals());

        atlas.remove(&key);
        live_tiles.clear();
        assert!(atlas.has_retirable_pending_removals(&live_tiles));
        atlas.apply_pending_removals_except(&live_tiles);
        assert!(!atlas.has_pending_removals());
    }

    #[test]
    fn queued_retirement_preserves_logical_ids_across_old_texture_pages() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let mut tiles = Vec::new();
        for i in 0..96usize {
            let key = AtlasKey::Image(RenderImageParams {
                image_id: ImageId(1000 + i),
                frame_slot: 0,
                pixel_format: ImagePixelFormat::Rgba8,
            });
            let tile = atlas.ensure_tile_with(key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[1, 2, 3, 4]),
                )))
            }).unwrap().unwrap();
            atlas.remove(&key);
            tiles.push(tile);
        }

        // Simulate immutable Scene copies referring to older physical pages,
        // including more than one page for the same logical tile. Leave two
        // genuinely unreferenced tiles late in the queue.
        let mut live_tiles = FxHashSet::default();
        let mut protected = Vec::new();
        let mut removed = Vec::new();
        for (index, tile) in tiles.iter().enumerate() {
            if matches!(index, 80 | 95) {
                removed.push(tile.tile_id);
                continue;
            }
            protected.push(tile.tile_id);
            live_tiles.insert((
                AtlasTextureId { index: tile.texture_id.index + 1000, ..tile.texture_id },
                tile.tile_id.0,
            ));
            if index % 2 == 0 {
                live_tiles.insert((tile.texture_id, tile.tile_id.0));
            }
        }

        assert!(atlas.has_retirable_pending_removals(&live_tiles));
        atlas.apply_pending_removals_except(&live_tiles);
        {
            let state = atlas.state.lock().unwrap();
            assert_eq!(
                state.pending_removals.iter().map(|pending| pending.tile.tile_id).collect::<Vec<_>>(),
                protected,
            );
            for id in &protected {
                assert!(state.placements.contains_key(id));
            }
            for id in &removed {
                assert!(!state.placements.contains_key(id));
            }
        }
        assert!(!atlas.has_retirable_pending_removals(&live_tiles));
        live_tiles.clear();
        assert!(atlas.has_retirable_pending_removals(&live_tiles));
        atlas.apply_pending_removals_except(&live_tiles);
        assert!(!atlas.has_pending_removals());
    }

    #[test]
    fn removing_image_retires_all_frame_slots() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let image_id = ImageId(30);
        let pixels = vec![255; 64 * 64 * NOVA_ATLAS_BYTES_PER_PIXEL];
        for frame_slot in 0..2 {
            let key = AtlasKey::Image(RenderImageParams {
                image_id,
                frame_slot,
                pixel_format: ImagePixelFormat::Rgba8,
            });
            atlas
                .ensure_tile_with(key.clone(), &mut || {
                    Ok(Some((
                        size(DevicePixels(64), DevicePixels(64)),
                        Cow::Borrowed(pixels.as_slice()),
                    )))
                })
                .expect("image frame should allocate")
                .expect("image frame should have a tile");
        }

        atlas.remove_image(image_id);
        let state = atlas.state.lock().expect("nova atlas lock poisoned");
        assert!(
            state.tiles.keys().all(|key| {
                !matches!(key, AtlasKey::Image(params) if params.image_id == image_id)
            })
        );
        assert_eq!(state.pending_removals.len(), 2);
    }

    #[test]
    fn repainting_a_pending_image_cancels_its_removal() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(3),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let original_tile = atlas
            .ensure_tile_with(key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[1, 2, 3, 4]),
                )))
            })
            .expect("initial tile allocation should succeed")
            .expect("initial tile should exist");
        atlas.remove(&key);

        let build_called = std::cell::Cell::new(false);
        let restored_tile = atlas
            .ensure_tile_with(key.clone(), &mut || {
                build_called.set(true);
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[5, 6, 7, 8]),
                )))
            })
            .expect("pending tile restoration should succeed")
            .expect("pending tile should be restored");

        assert_eq!(restored_tile, original_tile);
        assert!(!build_called.get());
        assert!(!atlas.has_pending_removals());
    }

    #[test]
    fn same_key_build_requests_share_one_gate() {
        let atlas = NovaAtlas::new();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(40),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });

        let first = atlas.build_entry(&key);
        let second = atlas.build_entry(&key);
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn different_keys_keep_independent_build_gates() {
        let atlas = NovaAtlas::new();
        let first = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(41),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let second = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(42),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });

        assert!(!Arc::ptr_eq(
            &atlas.build_entry(&first),
            &atlas.build_entry(&second)
        ));
    }

    #[test]
    fn concurrent_same_key_miss_runs_builder_once() {
        use std::{
            sync::{
                Arc as StdArc,
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
            time::Duration,
        };

        let atlas = StdArc::new(NovaAtlas::new());
        atlas.clear_pending_uploads_for_test();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(44),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let build_calls = StdArc::new(AtomicUsize::new(0));

        let (first_entered_tx, first_entered_rx) = mpsc::channel();
        let (release_first_tx, release_first_rx) = mpsc::channel();
        let atlas_first = atlas.clone();
        let key_first = key.clone();
        let build_calls_first = build_calls.clone();
        let first = std::thread::spawn(move || {
            atlas_first
                .ensure_tile_with(key_first.clone(), &mut || {
                    build_calls_first.fetch_add(1, Ordering::SeqCst);
                    first_entered_tx
                        .send(())
                        .expect("test should observe the first builder");
                    release_first_rx
                        .recv()
                        .expect("test should release the first builder");
                    Ok(Some((
                        size(DevicePixels(1), DevicePixels(1)),
                        Cow::Owned(vec![1, 2, 3, 4]),
                    )))
                })
                .expect("first concurrent atlas request should succeed")
                .expect("first concurrent atlas request should produce a tile")
        });

        first_entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("first builder should enter");

        let (second_started_tx, second_started_rx) = mpsc::channel();
        let (duplicate_builder_tx, duplicate_builder_rx) = mpsc::channel();
        let atlas_second = atlas.clone();
        let key_second = key.clone();
        let build_calls_second = build_calls.clone();
        let second = std::thread::spawn(move || {
            second_started_tx
                .send(())
                .expect("test should observe the second request");
            atlas_second
                .ensure_tile_with(key_second.clone(), &mut || {
                    build_calls_second.fetch_add(1, Ordering::SeqCst);
                    duplicate_builder_tx
                        .send(())
                        .expect("duplicate builder observation channel should be live");
                    Ok(Some((
                        size(DevicePixels(1), DevicePixels(1)),
                        Cow::Owned(vec![5, 6, 7, 8]),
                    )))
                })
                .expect("second concurrent atlas request should succeed")
                .expect("second concurrent atlas request should produce a tile")
        });

        second_started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second request should start");
        let duplicate_builder_started = duplicate_builder_rx
            .recv_timeout(Duration::from_millis(100))
            .is_ok();

        release_first_tx
            .send(())
            .expect("first builder should still be waiting");

        let first_tile = first.join().expect("first atlas thread should not panic");
        let second_tile = second.join().expect("second atlas thread should not panic");
        assert!(
            !duplicate_builder_started,
            "same-key request must wait for the in-flight builder instead of starting another one"
        );
        assert_eq!(first_tile, second_tile);
        assert_eq!(build_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn removal_during_build_does_not_repopulate_the_key() {
        use std::{
            sync::{Arc as StdArc, mpsc},
            time::Duration,
        };

        let atlas = StdArc::new(NovaAtlas::new());
        atlas.clear_pending_uploads_for_test();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(45),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_atlas = atlas.clone();
        let worker_key = key.clone();
        let worker = std::thread::spawn(move || {
            worker_atlas
                .ensure_tile_with(worker_key.clone(), &mut || {
                    entered_tx
                        .send(())
                        .expect("test should observe the in-flight builder");
                    release_rx
                        .recv()
                        .expect("test should release the in-flight builder");
                    Ok(Some((
                        size(DevicePixels(1), DevicePixels(1)),
                        Cow::Owned(vec![1, 2, 3, 4]),
                    )))
                })
                .expect("invalidated build should not become an atlas error")
        });

        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("builder should enter before removal");
        atlas.remove(&key);
        release_tx
            .send(())
            .expect("builder should still be waiting");

        assert_eq!(
            worker.join().expect("atlas build thread should not panic"),
            None,
            "a build invalidated by removal must not publish a tile"
        );
        assert!(
            !atlas
                .state
                .lock()
                .expect("nova atlas lock poisoned")
                .tiles
                .contains_key(&key),
            "removed key must stay absent after the stale builder completes"
        );
    }

    #[test]
    fn removing_key_invalidates_in_flight_build_generation() {
        let atlas = NovaAtlas::new();
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(43),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let entry = atlas.build_entry(&key);
        let generation = entry.generation.load(AtomicOrdering::Acquire);

        atlas.remove(&key);

        assert_ne!(
            entry.generation.load(AtomicOrdering::Acquire),
            generation,
            "removal must invalidate a builder that could otherwise repopulate the removed key"
        );
    }

    #[test]
    fn atlas_growth_is_not_gated_by_byte_or_texture_count_budgets() {
        let mut state = NovaAtlasState::default();
        let size = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        assert!(
            state
                .allocate_and_upload_kind(AtlasTextureKind::Rgba, size, &[1, 2, 3, 4])
                .is_some()
        );
        assert!(
            state
                .allocate_and_upload_kind(AtlasTextureKind::Bgra, size, &[1, 2, 3, 4])
                .is_some()
        );
        let texture_count = state
            .texture_lists
            .iter()
            .flat_map(|list| list.textures.iter())
            .filter(|texture| texture.is_some())
            .count();
        assert_eq!(texture_count, 2);
    }

    #[test]
    fn full_image_atlas_returns_shared_fallback() {
        let atlas = NovaAtlas::new();
        atlas.clear_pending_uploads_for_test();
        atlas
            .state
            .lock()
            .expect("nova atlas lock poisoned")
            .disable_allocator_for_test(AtlasTextureKind::Rgba);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(9),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });
        let tile = atlas
            .ensure_tile_with(key.clone(), &mut || {
                Ok(Some((
                    size(DevicePixels(1), DevicePixels(1)),
                    Cow::Borrowed(&[1, 2, 3, 4]),
                )))
            })
            .expect("allocation failure should not become an error");
        let fallback = atlas
            .state
            .lock()
            .expect("nova atlas lock poisoned")
            .fallback_tile(AtlasTextureKind::Rgba);
        assert_eq!(tile, fallback);
    }
}
