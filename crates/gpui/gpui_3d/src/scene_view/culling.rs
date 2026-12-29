//! Resident batch bounds and compute-generated indirect arguments.

use super::{FRAME_PARAMS_STRIDE, gpu::{buffer_memory_location, streaming_draw_headroom}, scene::DrawBatchRange};
use crate::{Aabb, NodeId, PreparedDraw};
use anyhow::{Context as _, anyhow};
use gfx_core::{
    BackendKind, BufferBinding, BufferDescriptor, BufferId, BufferUsage, ComputeBufferAccess,
    ComputeBufferBinding, ComputeDispatch, MemoryLocation, ShaderModuleId,
};
use gpui::ExtensionDevice;
use super::scene::stable_slots::StableDrawSlots;
use crate::prepare::StructuralDrawDelta;
use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(test)]
use std::{collections::hash_map::DefaultHasher, hash::{Hash, Hasher}};

const BOUNDS_STRIDE: usize = 48;
/// The eighth u32 in the existing Bounds ABI is 0.0 (normal) or 1.0
/// (no Hi-Z); 2.0 is reserved for a temporary portal-occluded draw.
const PORTAL_HIDDEN_WORD: u32 = 2.0f32.to_bits();
const PORTAL_WORD_OFFSET: u64 = 7 * 4;
pub(super) const ARGUMENT_STRIDE: u64 = 16;

// A physical-slot plan may need more backing storage than the live dense
// Draw count. Return an explicit growth request rather than failing frame
// preparation after the stable-slot planner has already run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputWriteOutcome {
    Committed,
    NeedsCapacity(usize),
}


// The shader-compiled workgroup width is an ABI property, not a guessed
// per-GPU limit. Batches are stable in logical order; a contiguous trailing
// singleton range can be dispatched with one thread per draw. The leading
// segment (potentially containing real instancing) uses the original kernel.
// Avoid two dispatches if the tail cannot save at least one workgroup.
const SINGLETON_CULL_WORKGROUP_WIDTH: u32 = 64;

pub(super) fn dispatch_profiled(
    device: &mut dyn ExtensionDevice,
    dispatches: &[ComputeDispatch<'_>],
    stage: gfx_core::GpuTimestampStage,
) -> gpui::Result<()> {
    if crate::gpu_submission_trace::profile_visibility() && device.gpu_work_timestamps_supported() {
        device.dispatch_compute_batch_profiled(dispatches, gfx_core::GpuTimestampTag {
            batch_id: crate::gpu_submission_trace::next_section_batch(),
            stage,
        })?;
    } else if let [dispatch] = dispatches {
        device.dispatch_compute(dispatch)?;
    } else {
        device.dispatch_compute_batch(dispatches)?;
    }
    Ok(())
}

fn dispatch_groups(count: u32, tail_start: u32, shader_available: bool) -> (u32, u32) {
    let tail_count = count.saturating_sub(tail_start);
    if shader_available && tail_count > SINGLETON_CULL_WORKGROUP_WIDTH {
        (tail_start, tail_count.div_ceil(SINGLETON_CULL_WORKGROUP_WIDTH))
    } else {
        (count, 0)
    }
}

/// Byte-accurate identity of a 48-byte GPU culling bounds record.
/// Converting floats to their bit patterns distinguishes signed zeros and
/// prevents a cache hit from silently changing the generated GPU bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct BoundsRecordKey([u32; 12]);

/// Exact 16-byte GPU culling batch descriptor. This remains identical when
/// unrelated Section deltas arrive, so the existing GPU buffer stays resident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BatchRecordKey([u32; 4]);

// Preserve the origin range test and distinguish masked voxel parts without
// growing the resident bounds record or adding another GPU buffer.
fn origin_flag(draw: &PreparedDraw) -> f32 {
    if draw.culling_origin.is_none() {
        0.0
    } else if draw.material.alpha_mode == crate::AlphaMode::Mask && draw.mesh.gpu_voxels().is_some() {
        2.0
    } else {
        1.0
    }
}

impl BoundsRecordKey {
    fn from_draw(draw: &PreparedDraw) -> Self {
        let origin = draw.culling_origin;
        Self([
            draw.bounds.min.x.to_bits(),
            draw.bounds.min.y.to_bits(),
            draw.bounds.min.z.to_bits(),
            draw.part.index_count(),
            draw.bounds.max.x.to_bits(),
            draw.bounds.max.y.to_bits(),
            draw.bounds.max.z.to_bits(),
            (if draw.depth_bias != 0.0 || draw.pixel_offset != crate::Vec2::ZERO {
                1.0_f32
            } else {
                0.0_f32
            }).to_bits(),
            origin.map_or(0.0, |v| v.x).to_bits(),
            origin.map_or(0.0, |v| v.y).to_bits(),
            origin.map_or(0.0, |v| v.z).to_bits(),
            origin_flag(draw).to_bits(),
        ])
    }

    #[cfg(test)]
    fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        hash.finish()
    }
}

/// Use previously encoded records after section insertion/removal, while
/// preserving the original culling shader's exact packed record layout.
#[cfg(test)]
fn encode_bounds_cached(
    draws: &[PreparedDraw],
    previous_keys: &[BoundsRecordKey],
    previous_bytes: &[u8],
    next_keys: &mut Vec<BoundsRecordKey>,
    output: &mut Vec<u8>,
    run_scratch: &mut Vec<u8>,
) -> usize {
    next_keys.clear();
    next_keys.reserve(draws.len());
    next_keys.extend(draws.iter().map(BoundsRecordKey::from_draw));
    // Most section publications preserve every culling AABB byte. Avoid
    // reconstructing the full 64-byte-per-instance staging table: the
    // committed CPU Vec can be moved into the next snapshot after upload.
    if next_keys == previous_keys
        && previous_bytes.len() == draws.len() * BOUNDS_STRIDE
    {
        output.clear();
        return 0;
    }
    super::uploads::encode_cached_records(
        next_keys,
        previous_keys,
        previous_bytes,
        BOUNDS_STRIDE,
        output,
        BoundsRecordKey::fingerprint,
        |range, out| {
            encode_bounds_into(&draws[range], run_scratch);
            out.extend_from_slice(run_scratch);
            Ok::<(), std::convert::Infallible>(())
        },
    ).expect("bounds record encoder is infallible")
}

/// Each portal change touches only the GPU physical draw slots whose
/// NodeIds changed state. Restore original depth-bias/Hi-Z flags (0/1)
/// exactly; using zero unconditionally corrupts translucent geometry.
fn plan_portal_visibility_words(
    previous: &HashSet<usize>,
    next: &HashSet<usize>,
    resident: &[Option<BoundsRecordKey>],
    reapply: bool,
) -> Vec<(usize, u32)> {
    let mut patches = BTreeMap::<usize, u32>::new();
    for &slot in previous.difference(next) {
        // Tombstones retain their bytes until the last native GPU reader
        // completes. An unmapped physical row must never be "restored" by
        // writing its old Portal flag while a prior DrawIndirect is in flight.
        if let Some(key) = resident.get(slot).and_then(Option::as_ref) {
            patches.insert(slot, key.0[7]);
        }
    }
    for &slot in next {
        if (!previous.contains(&slot) || reapply)
            && resident.get(slot).and_then(Option::as_ref).is_some()
        {
            patches.insert(slot, PORTAL_HIDDEN_WORD);
        }
    }
    patches.into_iter().collect()
}

/// Dense Section state transitions can touch hundreds of consecutive
/// stable slots. Issuing one 4-byte driver write per slot is expensive on DX11,
/// even though the payload is tiny. For four or more adjacent slots, upload
/// a single run of existing 48-byte Bounds rows with the desired visibility
/// word patched in-place. Sparse edits remain exactly four bytes.
fn encode_portal_visibility_patches(
    patches: &[(usize, u32)],
    resident: &[Option<BoundsRecordKey>],
) -> Vec<(u64, Vec<u8>)> {
    let mut result = Vec::new();
    let mut cursor = 0;
    while cursor < patches.len() {
        let start = cursor;
        cursor += 1;
        while cursor < patches.len()
            && cursor - start < 64
            && patches[cursor].0 == patches[cursor - 1].0 + 1
        {
            cursor += 1;
        }
        let run = &patches[start..cursor];
        if run.len() < 4 {
            result.extend(run.iter().map(|&(slot, word)| {
                (
                    slot as u64 * BOUNDS_STRIDE as u64 + PORTAL_WORD_OFFSET,
                    word.to_le_bytes().to_vec(),
                )
            }));
            continue;
        }
        let mut bytes = Vec::with_capacity(run.len() * BOUNDS_STRIDE);
        for &(slot, visibility) in run {
            let key = resident.get(slot).and_then(Option::as_ref);
            for index in 0..12 {
                let bits = if index == 7 {
                    visibility
                } else {
                    key.map_or(0, |key| key.0[index])
                };
                bytes.extend_from_slice(&bits.to_le_bytes());
            }
        }
        result.push((run[0].0 as u64 * BOUNDS_STRIDE as u64, bytes));
    }
    result
}

/// Resolve a Scene/Section delta into stable physical GPU storage addresses.
/// No old 48-byte Bounds row is moved; only a changed identity or a newly
/// allocated physical slot needs an upload.
fn plan_resident_bounds(
    previous: &StableDrawSlots,
    draws: &[PreparedDraw],
    keys: &mut Vec<Option<BoundsRecordKey>>,
) -> gpui::Result<(StableDrawSlots, Vec<u32>)> {
    let (next_slots, mapping) = previous.plan(draws)?;
    keys.clear();
    keys.resize(next_slots.high_water(), None);
    for (draw, &physical) in draws.iter().zip(&mapping) {
        keys[physical as usize] = Some(BoundsRecordKey::from_draw(draw));
    }
    Ok((next_slots, mapping))
}

/// Materialize dirty resident Bounds rows without writing retired physical
/// addresses. Tombstones are quarantined by StableDrawSlots: overwriting them
/// with zeros before their native reader fences finish is a GPU RAW hazard.
/// Once the slot is actually recycled, None -> Some forces a fresh upload.
fn resident_bounds_patches(
    previous: &[Option<BoundsRecordKey>],
    next: &[Option<BoundsRecordKey>],
) -> Vec<(u64, Vec<u8>)> {
    let mut patches = Vec::new();
    for range in super::uploads::changed_ranges_for_keys(
        previous, next, previous.len() * BOUNDS_STRIDE, BOUNDS_STRIDE, 12, 3,
    ) {
        let mut row = range.start / BOUNDS_STRIDE;
        let end = range.end / BOUNDS_STRIDE;
        while row < end {
            while row < end && next[row].is_none() {
                row += 1;
            }
            let start = row;
            while row < end && next[row].is_some() {
                row += 1;
            }
            if start == row {
                continue;
            }
            let mut bytes = Vec::with_capacity((row - start) * BOUNDS_STRIDE);
            for record in &next[start..row] {
                let key = record.as_ref().expect("retired Bounds rows are excluded");
                for bits in key.0 {
                    bytes.extend_from_slice(&bits.to_le_bytes());
                }
            }
            patches.push((start as u64 * BOUNDS_STRIDE as u64, bytes));
        }
    }
    patches
}

/// Logical batch reorder affects only four-byte indirection entries.
fn resident_mapping_patches(previous: &[u32], next: &[u32]) -> Vec<(u64, Vec<u8>)> {
    super::uploads::changed_ranges_for_u32_records(previous, next, 1, 12, 3)
        .into_iter().map(|range| {
            let mut bytes = Vec::with_capacity(range.len());
            for &physical in &next[range.start / 4..range.end / 4] {
                bytes.extend_from_slice(&physical.to_le_bytes());
            }
            (range.start as u64, bytes)
        }).collect()
}

/// A validated structural Section splice already tells us which logical
/// indices changed. Avoid scanning every resident u32 mapping on an append,
/// tail removal, or fixed-width replacement (the common streaming cases).
///
/// When an insertion/removal shifts indices, write the affected suffix until
/// subsequent edits restore the old logical offset. All untouched regions
/// are copied verbatim by StableDrawSlots::plan_structural. Fall back to the
/// general diff for heavily fragmented updates to retain bounded driver
/// write counts without uploading the gaps between distant Sections.
fn resident_structural_mapping_patches(
    previous: &[u32],
    next: &[u32],
    delta: &StructuralDrawDelta,
) -> Option<Vec<(u64, Vec<u8>)>> {
    if delta.previous_count != previous.len() || delta.edits.is_empty() {
        return None;
    }
    let mut ranges = Vec::<std::ops::Range<usize>>::new();
    let (mut old_cursor, mut new_cursor) = (0usize, 0usize);
    for edit in &delta.edits {
        if edit.old.start < old_cursor
            || edit.new.start < new_cursor
            || edit.old.end > previous.len()
            || edit.new.end > next.len()
            || edit.old.start > edit.old.end
            || edit.new.start > edit.new.end
            || edit.old.start - old_cursor != edit.new.start - new_cursor
        {
            return None;
        }
        // A gap between edits is unchanged in *identity*, but its logical
        // index moved while the insertion/removal offset is nonzero.
        if old_cursor != new_cursor && new_cursor < edit.new.start {
            ranges.push(new_cursor..edit.new.start);
        }
        if edit.old.start == edit.new.start && edit.old.len() == edit.new.len() {
            // Fixed-size replacements retain the same ordinal. Compare only
            // the small changed Section, not the entire resident draw table.
            for bytes in super::uploads::changed_ranges_for_u32_records(
                &previous[edit.old.clone()],
                &next[edit.new.clone()],
                1,
                12,
                3,
            ) {
                ranges.push(
                    edit.new.start + bytes.start / 4..edit.new.start + bytes.end / 4,
                );
            }
        } else if !edit.new.is_empty() {
            ranges.push(edit.new.clone());
        }
        old_cursor = edit.old.end;
        new_cursor = edit.new.end;
    }
    if previous.len() - old_cursor != next.len() - new_cursor {
        return None;
    }
    if old_cursor != new_cursor && new_cursor < next.len() {
        ranges.push(new_cursor..next.len());
    }
    let mut merged = Vec::<std::ops::Range<usize>>::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    if merged.len() > 12 {
        return None;
    }
    Some(merged.into_iter().map(|range| {
        let mut bytes = Vec::with_capacity(range.len() * std::mem::size_of::<u32>());
        for &physical in &next[range.clone()] {
            bytes.extend_from_slice(&physical.to_le_bytes());
        }
        (range.start as u64 * 4, bytes)
    }).collect())
}

/// A fixed-layout Candidate Delta retains the exact mapping between logical
/// draws and resident physical GPU slots. Reject any inconsistent identity,
/// batch layout or resource-kind change and let the full planner handle it.
/// Only the dirty physical rows are encoded; no full BoundsRecordKey vector,
/// inverse map or CPU draw table is constructed.
fn sparse_resident_bounds_patches(
    draws: &[PreparedDraw],
    batches: &[DrawBatchRange],
    meshes: Option<&std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>>,
    dirty: &[usize],
    slots: &StableDrawSlots,
    mapping: &[u32],
    bounds_keys: &[Option<BoundsRecordKey>],
    batch_keys: &[BatchRecordKey],
) -> Option<Vec<(usize, BoundsRecordKey, [u8; BOUNDS_STRIDE])>> {
    if draws.len() != mapping.len()
        || draws.len() != batches.len()
        || draws.len() != batch_keys.len()
        || bounds_keys.len() != slots.high_water()
    {
        return None;
    }
    let mut patches = Vec::with_capacity(dirty.len());
    let mut seen = std::collections::HashSet::with_capacity(dirty.len());
    for &logical in dirty {
        if !seen.insert(logical) {
            continue;
        }
        let draw = draws.get(logical)?;
        let batch = batches.get(logical)?;
        let physical = *mapping.get(logical)?;
        let slot = physical as usize;
        if batch.first_instance != logical || batch.instance_count != 1
            || !slots.matches_resident_draw(physical, draw)
        {
            return None;
        }
        let generated = meshes.is_some_and(|meshes| {
            meshes.get(&super::scene::mesh_key(draw, true))
                .is_some_and(|mesh| mesh.generated.is_some())
        });
        let old_batch = batch_keys.get(logical)?;
        if old_batch.0 != [
            u32::from(generated), 1, 0, u32::try_from(logical).ok()?,
        ] {
            return None;
        }
        let key = BoundsRecordKey::from_draw(draw);
        if bounds_keys.get(slot)? == &Some(key) {
            continue;
        }
        let mut bytes = [0u8; BOUNDS_STRIDE];
        for (word, value) in key.0.iter().enumerate() {
            bytes[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        patches.push((slot, key, bytes));
    }
    Some(patches)
}

/// Each shadow cascade writes its own arguments and visible instance list.
/// Bounds, batch records and physical slots belong to the prepared scene.
pub(super) struct ShadowOutput {
    linear_instances: bool,
    pub(super) arguments: BufferId,
    pub(super) visible_instances: BufferId,
    pub(super) instance_capacity: usize,
    batch_capacity: usize,
    range: BufferId,
}

impl ShadowOutput {
    pub(super) fn create(device: &mut dyn ExtensionDevice, scene: &CullResources) -> gpui::Result<Self> {
        let write = BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE;
        let [arguments, visible_instances, range] = allocate_buffers(
            device,
            [
                (argument_bytes(scene.batch_capacity, scene.run_base().is_some(), ordered_storage(scene.backend, scene.batch_capacity)), argument_usage(scene.linear_instances)),
                (scene.visible_bytes(), write),
                (48, BufferUsage::UNIFORM | BufferUsage::COPY_DST),
            ],
            buffer_memory_location(scene.backend),
        )?;
        Ok(Self {
            arguments, visible_instances, range,
            linear_instances: scene.linear_instances,
            instance_capacity: scene.instance_capacity,
            batch_capacity: scene.batch_capacity,
        })
    }

    pub(super) fn fits(&self, scene: &CullResources) -> bool {
        self.instance_capacity == scene.instance_capacity && self.batch_capacity == scene.batch_capacity
            && self.linear_instances == scene.linear_instances
    }

    pub(super) fn destroy(self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        device.destroy_buffer(self.arguments)?;
        device.destroy_buffer(self.visible_instances)?;
        device.destroy_buffer(self.range)?;
        Ok(())
    }
}

pub(super) struct CullResources {
    linear_instances: bool,
    pub(super) hiz: super::hiz::HiZ,
    /// Skips the Hi-Z occlusion pass while preserving frustum culling and the
    /// resident physical-slot mapping. Rotating previews use this because a
    /// stale previous-frame depth can hide thin geometry.
    pub(super) occlusion_disabled: bool,
    backend: BackendKind,
    bounds: BufferId,
    pub(super) batches: BufferId,
    range: BufferId,
    // Range identity includes the shadow caster-volume mode; a normal camera
    // update must never accidentally reuse an old directional-caster uniform.
    range_bounds: Option<(Option<Aabb>, bool, usize, usize, bool)>,
    singleton_start: usize,
    last_singleton_report: Option<(usize, usize)>,
    pub(super) arguments: BufferId,
    pub(super) visible_instances: BufferId,
    pub(super) instance_capacity: usize,
    batch_capacity: usize,
    count: usize,
    instances: usize,
    uploaded_inputs: [Vec<u8>; 2],
    scratch_inputs: [Vec<u8>; 2],
    bounds_keys: Vec<Option<BoundsRecordKey>>,
    scratch_bounds_keys: Vec<Option<BoundsRecordKey>>,
    batch_keys: Vec<BatchRecordKey>,
    scratch_batch_keys: Vec<BatchRecordKey>,
    /// The committed indirect Batch table is exactly [1,1,0,logical_idx]
    /// for every entry. A middle Section insertion/removal changes only
    /// its length; all preexisting logical descriptors remain byte-identical.
    generated_singleton_canonical: bool,
    /// True only when the last successful update committed a validated
    /// Section splice rather than re-planning all resident Draw slots.
    structural_slots_committed: bool,
    // Persistent per-Section draw addresses. Bounds stay at physical slots,
    // while this compact logical->physical map follows batch ordering.
    resident_slots: StableDrawSlots,
    slot_map: BufferId,
    uploaded_slot_map: Vec<u32>,
    /// Spare dense logical map allocation, swapped only after a successful
    /// GPU publication. Avoids reallocating/copying capacity metadata on
    /// each structural Section edit; the old mapping remains transactional.
    scratch_slot_map: Vec<u32>,
    /// NodeId -> stable physical Bounds slots. Rebuilt only after a Scene
    /// structural update, never on camera-only visibility changes.
    node_slots: HashMap<NodeId, Vec<usize>>,
    node_slots_dirty: bool,
    masked_slots: HashSet<usize>,
    mask_reapply: bool,
    // Commit only after the entire native upload batch succeeds.
    // The committed bounds-key table doubles as the authoritative CPU mirror;
    // full 48-byte bounds staging arrays are no longer needed.
}

impl CullResources {
    /// Bounds and indirect arguments reference this separate stable physical
    /// slot pool. It must retire with the same native fence as DrawParams and
    /// Instance rows, otherwise culling can reuse a quarantined draw address.
    pub(super) fn has_retired_slots(&self) -> bool {
        self.resident_slots.has_retired_slots()
    }

    pub(super) fn draw_producer_submitted(
        &mut self,
        submission: Option<gfx_core::SubmissionId>,
    ) {
        self.resident_slots.draw_producer_submitted(submission);
    }

    pub(super) fn draw_submission_accepted(&mut self, submission: gfx_core::SubmissionId) {
        self.resident_slots.submission_accepted(submission);
    }

    pub(super) fn draw_submission_completed(&mut self, submission: gfx_core::SubmissionId) {
        self.resident_slots.submission_completed(submission);
    }

    pub(super) fn gpu_work_completed(&mut self) {
        self.resident_slots.gpu_work_completed();
    }

    /// The culler has already planned and uploaded the stable Section address
    /// table. Reuse that same physical layout for DrawParams/Instances instead
    /// of hashing every Draw identity a second time in SceneResources.
    pub(super) fn structural_slots_committed(&self) -> bool {
        self.structural_slots_committed
    }

    pub(super) fn committed_slot_layout(&self) -> (usize, &[u32]) {
        // Only the culler writes this resident snapshot. SceneResource's
        // encode pass borrows it and never needs a second full u32 Vec clone.
        (self.resident_slots.high_water(), &self.uploaded_slot_map)
    }

    /// Read-only graphics binding for the logical-to-physical table already
    /// published to compute. The culler alone writes and retires its buffer.
    pub(super) fn slot_binding(&self) -> (BufferId, usize) {
        (self.slot_map, self.instance_capacity)
    }

    pub(super) fn run_base(&self) -> Option<usize> {
        if ordered_storage(self.backend, self.batch_capacity) {
            return Some(self.batch_capacity);
        }
        run_storage(self.linear_instances, self.instance_capacity, self.batch_capacity)
            .then_some(self.instance_capacity)
    }

    pub(super) fn visible_bytes(&self) -> u64 {
        self.instance_capacity as u64 * if self.run_base().is_some() { 16 } else { 4 }
    }

    pub(super) fn upload_runs(
        &self, device: &mut dyn ExtensionDevice, rows: &[u8], prefix: usize,
    ) -> gpui::Result<()> {
        let base = self.run_base().context("missing generated run storage")?;
        let offset = base as u64 * ARGUMENT_STRIDE;
        if prefix <= 16 {
            device.write_buffer(self.batches, offset, rows)?;
        } else {
            let write = |start: usize, end: usize| gfx_core::BufferWrite {
                descriptor: gfx_core::BufferWriteDescriptor {
                    buffer: self.batches, offset: offset + start as u64,
                },
                data: &rows[start..end],
            };
            if prefix == rows.len() {
                device.write_buffer(self.batches, offset, &rows[..16])?;
            } else {
                device.write_buffer_batch(&[write(0, 16), write(prefix, rows.len())])?;
            }
        }
        Ok(())
    }

    pub(super) fn pack_runs(
        &mut self, device: &mut dyn ExtensionDevice, shader: ShaderModuleId,
        bytes: usize, count: usize, output: Option<&ShadowOutput>,
    ) -> gpui::Result<()> {
        let base = self.run_base().context("missing generated run storage")?;
        let ordered = ordered_storage(self.backend, self.batch_capacity);
        // A shadow cascade consumes only the opaque prefix. Keep the entire
        // permutation bound: at most 63 extra lanes in the final group may
        // gather valid tail records, which have no corresponding shadow draw.
        debug_assert!(count > 0 && count <= base);
        // The culler writes the lower argument half first. No indirect data
        // returns to the CPU. Both passes execute on the same ordered queue.
        let (args, visible) = output.map_or(
            (self.arguments, self.visible_instances),
            |shadow| (shadow.arguments, shadow.visible_instances),
        );
        let size = base as u64 * 2 * ARGUMENT_STRIDE;
        let grid = device.compute_capabilities().plan_linear_dispatch_2d(count.div_ceil(64) as u32)?;
        self.resident_slots.untracked_gpu_access_submitted();
        let mut bindings = [
            compute_binding(0, self.batches, size, ComputeBufferAccess::ReadOnly),
            compute_binding(1, args, argument_bytes(base, true, ordered), ComputeBufferAccess::ReadWrite),
            compute_binding(2, visible, self.visible_bytes(), ComputeBufferAccess::ReadWrite),
            compute_binding(3, self.slot_map, self.instance_capacity as u64 * 4, ComputeBufferAccess::ReadOnly),
        ];
        if ordered {
            bindings[0].buffer.offset = base as u64 * ARGUMENT_STRIDE;
            bindings[0].buffer.size = bytes as u64;
        }
        dispatch_profiled(device, &[ComputeDispatch {
            shader,
            bindings: &bindings,
            workgroups: grid,
        }], gfx_core::GpuTimestampStage::DrawCompaction)?;
        Ok(())
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        (self.count, self.instances)
    }
    pub(super) fn create(
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        backend: BackendKind,
        meshes: Option<
            &std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>,
        >,
    ) -> gpui::Result<Self> {
        Self::create_with_minimum_instance_capacity(
            device, draws, batches, backend, meshes, draws.len(),
        )
    }

    fn create_with_minimum_instance_capacity(
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        backend: BackendKind,
        meshes: Option<
            &std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>,
        >,
        minimum_instance_capacity: usize,
    ) -> gpui::Result<Self> {
        // Keep the indirect-argument and visible-instance buffers on the
        // same growth policy as scene draw/instance buffers. Otherwise a
        // culling-buffer relocation would still invalidate every draw bind
        // group at 32K/64K, defeating the scene-buffer headroom.
        let instance_capacity = streaming_draw_headroom(backend, draws.len().max(minimum_instance_capacity))
            .max(64)
            .checked_next_power_of_two()
            .context("GPU instance capacity overflow")?;
        let batch_capacity = streaming_draw_headroom(backend, batches.len())
            .max(64)
            .checked_next_power_of_two()
            .context("GPU batch capacity overflow")?;
        let linear_instances = backend == BackendKind::Dx11 && linear_instance_layout(batches);
        let buffers = create_buffers(
            device,
            instance_capacity,
            batch_capacity,
            buffer_memory_location(backend),
            linear_instances,
            ordered_storage(backend, batch_capacity),
        )?;
        let mut resources = Self {
            linear_instances,
            occlusion_disabled: false,
            hiz: match super::hiz::HiZ::create(device, backend) {
                Ok(hiz) => hiz,
                Err(error) => {
                    for buffer in buffers {
                        let _ = device.destroy_buffer(buffer);
                    }
                    return Err(error);
                }
            },
            backend,
            bounds: buffers[0],
            batches: buffers[1],
            arguments: buffers[2],
            visible_instances: buffers[3],
            range: buffers[4],
            slot_map: buffers[5],
            range_bounds: None,
            singleton_start: 0,
            last_singleton_report: None,
            count: 0,
            instances: 0,
            uploaded_inputs: Default::default(),
            scratch_inputs: Default::default(),
            bounds_keys: Vec::new(),
            scratch_bounds_keys: Vec::new(),
            batch_keys: Vec::new(),
            scratch_batch_keys: Vec::new(),
            generated_singleton_canonical: false,
            structural_slots_committed: false,
            resident_slots: StableDrawSlots::with_resident_buffers(&[
                (buffers[0], BOUNDS_STRIDE as u64),
            ]),
            uploaded_slot_map: Vec::new(),
            scratch_slot_map: Vec::new(),
            node_slots: HashMap::new(),
            node_slots_dirty: true,
            masked_slots: HashSet::new(),
            mask_reapply: false,
            instance_capacity,
            batch_capacity,
        };
        match resources.write_inputs(device, draws, batches, meshes, false, None) {
            Ok(InputWriteOutcome::Committed) => Ok(resources),
            Ok(InputWriteOutcome::NeedsCapacity(required)) => {
                resources.destroy(device)?;
                Err(anyhow!(
                    "fresh GPU culling allocation has {instance_capacity} slots but requires {required}"
                ).into())
            }
            Err(error) => {
                resources.destroy(device)?;
                Err(error)
            }
        }
    }

    pub(super) fn update(
        &mut self,
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        meshes: Option<
            &std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>,
        >,
    ) -> gpui::Result<()> {
        self.update_generated_singletons(device, draws, batches, meshes, false, None)
    }

    /// Only the scene's resident resource counters and singleton Batch
    /// workspace may certify the canonical generated-only indirect table.
    /// General callers, native tests and shadow cullers use update().
    pub(super) fn update_generated_singletons(
        &mut self,
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        meshes: Option<
            &std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>,
        >,
        generated_singletons: bool,
        structural: Option<&StructuralDrawDelta>,
    ) -> gpui::Result<()> {
        let mut required_instance_capacity = draws.len();
        if draws.len() <= self.instance_capacity
            && self.resident_slots.high_water() <= self.instance_capacity
            && batches.len() <= self.batch_capacity
            && (!self.linear_instances || generated_singletons || linear_instance_layout(batches))
        {
            match self.write_inputs(
                device, draws, batches, meshes, generated_singletons, structural,
            ) {
                Ok(InputWriteOutcome::Committed) => return Ok(()),
                Ok(InputWriteOutcome::NeedsCapacity(required)) => {
                    // A Section splice can increase the physical high-water
                    // mark while retired slots still have native GPU readers.
                    // Allocate new storage; never recycle uncompleted slots.
                    required_instance_capacity = required;
                }
                Err(error) => return Err(error),
            }
        }
        let mut next = Self::create_with_minimum_instance_capacity(
            device, draws, batches, self.backend, meshes, required_instance_capacity,
        )?;
        next.mark_generated_singletons(generated_singletons);
        let previous = std::mem::replace(self, next);
        previous.destroy(device)?;
        Ok(())
    }

    /// A fresh full table was built using the standard validated key path.
    /// Retain a generated-only shortcut for subsequent structural deltas.
    pub(super) fn mark_generated_singletons(&mut self, verified: bool) {
        // The initial allocation was populated by the full, validated Mesh
        // lookup path. Check its ABI once in debug builds before enabling
        // sparse structural updates; never trust a stale generated-only hint.
        debug_assert!(!verified || self.batch_keys.iter().enumerate().all(|(i, key)| {
            key.0 == [1, 1, 0, i as u32]
        }));
        self.generated_singleton_canonical = verified;
    }

    /// Fast path for opaque singleton Section edits. Candidate ordering,
    /// batch descriptors and stable physical slots must remain identical.
    /// Camera visibility still runs on the GPU after these sparse writes.
    /// The committed CPU mirror changes only after the GPU upload succeeds.
    pub(super) fn update_dirty_opaque(
        &mut self,
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        meshes: Option<&std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>>,
        dirty: &[usize],
    ) -> gpui::Result<bool> {
        if self.count != draws.len()
            || self.instances != draws.len()
            || self.singleton_start != 0
        {
            return Ok(false);
        }
        let Some(patches) = sparse_resident_bounds_patches(
            draws, batches, meshes, dirty,
            &self.resident_slots, &self.uploaded_slot_map,
            &self.bounds_keys, &self.batch_keys,
        ) else {
            return Ok(false);
        };
        if patches.is_empty() {
            self.structural_slots_committed = false;
            return Ok(true);
        }
        let writes = patches.iter().map(|(slot, _, bytes)| gfx_core::BufferWrite {
            descriptor: gfx_core::BufferWriteDescriptor {
                buffer: self.bounds,
                offset: *slot as u64 * BOUNDS_STRIDE as u64,
            },
            data: &bytes[..],
        }).collect::<Vec<_>>();
        device.write_buffer_batch(&writes)?;
        // BufferWrite descriptors borrow the patch byte arrays. Release
        // those borrows before moving the patches into the committed mirror.
        drop(writes);
        for (slot, key, _) in patches {
            self.bounds_keys[slot] = Some(key);
        }
        // The sparse upload may have overwritten a masked slot's word.
        // Reassert the portal flag at the next culling dispatch.
        self.mask_reapply = true;
        self.structural_slots_committed = false;
        Ok(true)
    }

    fn write_inputs(
        &mut self,
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        batches: &[DrawBatchRange],
        meshes: Option<
            &std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>,
        >,
        generated_singletons: bool,
        structural: Option<&StructuralDrawDelta>,
    ) -> gpui::Result<InputWriteOutcome> {
        // The shared stable-slot identity is (Node, Mesh, Material, Part,
        // occurrence). A Section deletion retires only its corresponding slot;
        // surviving bounds stay resident at their previous GPU addresses.
        let mut next_bounds_keys = std::mem::take(&mut self.scratch_bounds_keys);
        // The structural planner checks only changed Section identities and
        // reuses compact u32 logical mappings for unmodified sections.
        // All mutations are staged until GPU writes succeed.
        let mut structural_plan = if generated_singletons && self.generated_singleton_canonical {
            if let Some(delta) = structural {
                self.resident_slots.plan_structural_reusing(
                    draws, &self.uploaded_slot_map, delta,
                    &mut self.scratch_slot_map,
                )?
            } else {
                None
            }
        } else {
            None
        };
        let (next_slots, logical_to_physical) = if let Some(plan) = structural_plan.as_mut() {
            (None, std::mem::take(&mut plan.mapping))
        } else {
            let (slots, mapping) =
                plan_resident_bounds(&self.resident_slots, draws, &mut next_bounds_keys)?;
            (Some(slots), mapping)
        };
        let next_high_water = structural_plan.as_ref().map_or_else(
            || next_slots.as_ref().map_or(0, StableDrawSlots::high_water),
            |plan| plan.high_water,
        );
        if next_high_water > self.instance_capacity {
            // The stable-slot transaction has not committed any GPU writes.
            // Preserve scratch allocations for a possible retry if creating
            // the replacement resources fails.
            self.scratch_bounds_keys = next_bounds_keys;
            self.scratch_slot_map = logical_to_physical;
            return Ok(InputWriteOutcome::NeedsCapacity(next_high_water));
        }
        let mut next_batch_keys = std::mem::take(&mut self.scratch_batch_keys);
        let [mut bounds_scratch, mut batch_bytes] = std::mem::take(&mut self.scratch_inputs);
        // This proof is provided only when the application's complete
        // resident MeshResource set consists of generated meshes and the
        // singleton BatchWorkspace has retained the {i,1} layout. The
        // previous full upload established the same invariant.
        let canonical_tail = generated_singletons
            && self.generated_singleton_canonical
            && batches.len() == draws.len()
            && self.count == self.instances
            && self.batch_keys.len() == self.count
            && self.uploaded_inputs[1].len() == self.count * ARGUMENT_STRIDE as usize;
        let batch_result = if canonical_tail {
            next_batch_keys.clear();
            encode_generated_singleton_tail(
                self.count, batches.len(), &mut batch_bytes,
            )
        } else {
            encode_batches_cached(
                draws, batches, meshes,
                &self.batch_keys, &self.uploaded_inputs[1],
                &mut next_batch_keys, &mut batch_bytes,
            ).map(|_| ())
        };
        if let Err(error) = batch_result {
            self.scratch_bounds_keys = next_bounds_keys;
            self.scratch_batch_keys = next_batch_keys;
            self.scratch_inputs = [bounds_scratch, batch_bytes];
            return Err(error);
        }

        // A structural Section splice changes only the old/new physical slot
        // records. Avoid even cloning the full BoundsRecordKey CPU table;
        // write zeroes for final retirements and exact records for additions.
        let mut changed_bounds = Vec::<(usize, Option<BoundsRecordKey>)>::new();
        let bounds_patches = if let Some(plan) = structural_plan.as_ref() {
            let mut affected = std::collections::BTreeMap::new();
            for slot in plan.removed_slots() {
                affected.insert(slot, None);
            }
            for (slot, logical) in plan.updated_slots() {
                affected.insert(slot, Some(BoundsRecordKey::from_draw(&draws[logical])));
            }
            let mut patches = Vec::new();
            for (slot, key) in affected {
                if self.bounds_keys.get(slot).copied().flatten() == key {
                    continue;
                }
                let mut bytes = vec![0u8; BOUNDS_STRIDE];
                if let Some(key) = key {
                    for (word, value) in key.0.iter().enumerate() {
                        bytes[word * 4..word * 4 + 4]
                            .copy_from_slice(&value.to_le_bytes());
                    }
                }
                patches.push((slot as u64 * BOUNDS_STRIDE as u64, bytes));
                changed_bounds.push((slot, key));
            }
            patches
        } else {
            resident_bounds_patches(&self.bounds_keys, &next_bounds_keys)
        };

        // The compact map is the only data affected by logical reordering.
        let mapping_patches = structural_plan.as_ref()
            .and_then(|_| structural.and_then(|delta| {
                resident_structural_mapping_patches(
                    &self.uploaded_slot_map, &logical_to_physical, delta,
                )
            }))
            .unwrap_or_else(|| {
                resident_mapping_patches(&self.uploaded_slot_map, &logical_to_physical)
            });

        let mut writes = Vec::with_capacity(bounds_patches.len() + mapping_patches.len() + 12);
        for (offset, data) in &bounds_patches {
            writes.push(gfx_core::BufferWrite {
                descriptor: gfx_core::BufferWriteDescriptor {
                    buffer: self.bounds, offset: *offset,
                },
                data,
            });
        }
        for (offset, data) in &mapping_patches {
            writes.push(gfx_core::BufferWrite {
                descriptor: gfx_core::BufferWriteDescriptor {
                    buffer: self.slot_map, offset: *offset,
                },
                data,
            });
        }
        if canonical_tail {
            // For canonical [1,1,0,index] records the old prefix is
            // independent of Section identity. On growth upload ONLY the
            // newly appended tail; on shrink issue no batch-buffer write.
            if batches.len() > self.count {
                writes.push(gfx_core::BufferWrite {
                    descriptor: gfx_core::BufferWriteDescriptor {
                        buffer: self.batches,
                        offset: self.count as u64 * ARGUMENT_STRIDE,
                    },
                    data: &batch_bytes,
                });
            }
        } else {
            for range in super::uploads::changed_ranges_for_keys(
                &self.batch_keys, &next_batch_keys,
                self.uploaded_inputs[1].len(), ARGUMENT_STRIDE as usize, 12, 4,
            ) {
                writes.push(gfx_core::BufferWrite {
                    descriptor: gfx_core::BufferWriteDescriptor {
                        buffer: self.batches, offset: range.start as u64,
                    },
                    data: &batch_bytes[range],
                });
            }
        }
        let mut staging = Vec::new();
        if self.backend == BackendKind::Dx11 && canonical_tail {
            super::uploads::coalesce_adjacent(&mut writes, &mut staging);
        }
        let write_result = if writes.is_empty() {
            Ok(())
        } else {
            device.write_buffer_batch(&writes).map(|_| ())
        };
        if let Err(error) = write_result {
            // Keep committed residency and CPU mirrors unchanged on upload
            // failure; the next Scene publication can safely retry every delta.
            self.scratch_bounds_keys = next_bounds_keys;
            self.scratch_batch_keys = next_batch_keys;
            bounds_scratch.clear();
            self.scratch_inputs = [bounds_scratch, batch_bytes];
            return Err(error.into());
        }

        if canonical_tail
            && batches.len() != self.count
            && super::renderer::trace_timings()
        {
            eprintln!(
                "gpui3d generated_cull_batch_delta previous={} current={} appended={} uploaded_bytes={} bounds_patches={} slot_map_patches={}",
                self.count,
                batches.len(),
                batches.len().saturating_sub(self.count),
                batch_bytes.len(),
                bounds_patches.len(),
                mapping_patches.len(),
            );
        }
        // Capture only touched physical slots before consuming the
        // transactional planner. Unchanged NodeId indexes remain resident.
        let node_delta = structural_plan.as_ref().map(|plan| {
            (
                plan.retired_node_slots().collect::<Vec<_>>(),
                plan.added_node_slots().collect::<Vec<_>>(),
            )
        });
        // This is the only point where the next logical mapping becomes
        // visible. Reuse the previous committed allocation for a future
        // plan, without modifying the GPU-visible old snapshot on failure.
        let mut old_mapping =
            std::mem::replace(&mut self.uploaded_slot_map, logical_to_physical);
        old_mapping.clear();
        self.scratch_slot_map = old_mapping;
        if let Some((retired, added)) = node_delta {
            if !self.node_slots_dirty {
                for (node, slot) in retired {
                    if let Some(slots) = self.node_slots.get_mut(&node) {
                        slots.retain(|&existing| existing != slot);
                        if slots.is_empty() {
                            self.node_slots.remove(&node);
                        }
                    }
                }
                for (node, slot) in added {
                    self.node_slots.entry(node).or_default().push(slot);
                }
            }
        } else {
            // Native Quad reordering or a non-structural full planner still
            // requires a fresh index, but only when a portal mask is present.
            self.node_slots_dirty = true;
        }
        self.mask_reapply = true;
        self.structural_slots_committed = structural_plan.is_some();
        if let Some(plan) = structural_plan {
            let high_water = plan.high_water;
            plan.commit(&mut self.resident_slots);
            self.bounds_keys.resize(high_water, None);
            for (slot, key) in changed_bounds {
                self.bounds_keys[slot] = key;
            }
            next_bounds_keys.clear();
            self.scratch_bounds_keys = next_bounds_keys;
        } else {
            self.resident_slots = next_slots.expect("full slot planner provides next state");
            std::mem::swap(&mut self.bounds_keys, &mut next_bounds_keys);
            next_bounds_keys.clear();
            self.scratch_bounds_keys = next_bounds_keys;
        }
        if canonical_tail {
            // Commit the small length delta without swapping/copying the
            // entire already-resident key table or its CPU byte snapshot.
            commit_generated_singleton_tail(
                &mut self.batch_keys,
                &mut self.uploaded_inputs[1],
                batches.len(),
                &batch_bytes,
            );
            next_batch_keys.clear();
            self.scratch_batch_keys = next_batch_keys;
            batch_bytes.clear();
            bounds_scratch.clear();
            self.scratch_inputs = [bounds_scratch, batch_bytes];
        } else {
            std::mem::swap(&mut self.batch_keys, &mut next_batch_keys);
            next_batch_keys.clear();
            self.scratch_batch_keys = next_batch_keys;
            let mut old = std::mem::replace(&mut self.uploaded_inputs[1], batch_bytes);
            if self.uploaded_inputs[1].is_empty()
                && old.len() == batches.len() * ARGUMENT_STRIDE as usize
            {
                self.uploaded_inputs[1] = std::mem::take(&mut old);
            }
            old.clear();
            bounds_scratch.clear();
            self.scratch_inputs = [bounds_scratch, old];
        }
        self.generated_singleton_canonical = generated_singletons;
        self.count = batches.len();
        self.instances = draws.len();
        // The GPU write/slot planner has committed. Retire only physical
        // metadata above the last live slot after large bulk unloads.
        // Backing buffers remain fence-owned and interior slots never move.
        let high_water = self.resident_slots.trim_unused_tail();
        if self.bounds_keys.len() > high_water {
            self.bounds_keys.truncate(high_water);
            self.masked_slots.retain(|&slot| slot < high_water);
        }
        // Canonical Generated records are all singleton batches; the normal
        // path still preserves the original native Quad grouping boundary.
        self.singleton_start = if generated_singletons {
            0
        } else {
            batches.iter().rposition(|batch| batch.instance_count > 1)
                .map_or(0, |index| index + 1)
        };
        Ok(InputWriteOutcome::Committed)
    }

    /// Update per-Node occlusion using four-byte sparse writes to the
    /// immutable GPU Bounds table. The physical slot map is reused across
    /// camera changes; Scene fork / DrawParams / instances / native batch
    /// regeneration are intentionally not involved.
    pub(super) fn update_hidden_nodes(
        &mut self,
        device: &mut dyn ExtensionDevice,
        draws: &[PreparedDraw],
        hidden: &HashSet<NodeId>,
    ) -> gpui::Result<bool> {
        if hidden.is_empty() && self.masked_slots.is_empty() {
            // Avoid constructing the NodeId index in empty/ordinary scenes.
            return Ok(false);
        }
        if self.node_slots_dirty {
            self.node_slots.clear();
            for (logical, draw) in draws.iter().enumerate() {
                let Some(&physical) = self.uploaded_slot_map.get(logical) else {
                    continue;
                };
                self.node_slots
                    .entry(draw.node)
                    .or_default()
                    .push(physical as usize);
            }
            self.node_slots_dirty = false;
        }
        let mut next = HashSet::new();
        for id in hidden {
            if let Some(slots) = self.node_slots.get(id) {
                next.extend(slots.iter().copied());
            }
        }
        let patches = plan_portal_visibility_words(
            &self.masked_slots,
            &next,
            &self.bounds_keys,
            self.mask_reapply,
        );
        if !patches.is_empty() {
            let encoded = encode_portal_visibility_patches(&patches, &self.bounds_keys);
            let writes = encoded
                .iter()
                .map(|(offset, bytes)| gfx_core::BufferWrite {
                    descriptor: gfx_core::BufferWriteDescriptor {
                        buffer: self.bounds,
                        offset: *offset,
                    },
                    data: bytes,
                })
                .collect::<Vec<_>>();
            device.write_buffer_batch(&writes)?;
        }
        self.masked_slots = next;
        self.mask_reapply = false;
        Ok(!patches.is_empty())
    }

    // Legacy native test fixtures exercise the original one-workgroup-per-
    // batch entry point. Production calls the adaptive selection below.
    #[cfg(test)]
    pub(super) fn dispatch(
        &mut self,
        device: &mut dyn ExtensionDevice,
        shader: ShaderModuleId,
        frame: BufferId,
        range: Option<Aabb>,
        generated: Option<(BufferId, usize)>,
    ) -> gpui::Result<()> {
        self.dispatch_optimized(device, shader, None, frame, range, generated)
    }

    pub(super) fn dispatch_optimized(
        &mut self,
        device: &mut dyn ExtensionDevice,
        shader: ShaderModuleId,
        singleton_shader: Option<ShaderModuleId>,
        frame: BufferId,
        range: Option<Aabb>,
        generated: Option<(BufferId, usize)>,
    ) -> gpui::Result<()> {
        self.dispatch_region(
            device, shader, singleton_shader, frame, range, generated, false, None,
        )
    }

    /// GPU light-direction caster culling. The supplied range is a conservative
    /// sun-extruded receiver volume, so its full Draw AABB must overlap the
    /// range; unlike normal Section culling we cannot reject by draw origin.
    pub(super) fn dispatch_shadow_optimized(
        &mut self,
        device: &mut dyn ExtensionDevice,
        shader: ShaderModuleId,
        singleton_shader: Option<ShaderModuleId>,
        frame: BufferId,
        receiver_casters: Aabb,
        generated: Option<(BufferId, usize)>,
        output: Option<&ShadowOutput>,
    ) -> gpui::Result<()> {
        self.dispatch_region(
            device, shader, singleton_shader, frame,
            Some(receiver_casters), generated, true, output,
        )
    }

    fn dispatch_region(
        &mut self,
        device: &mut dyn ExtensionDevice,
        shader: ShaderModuleId,
        singleton_shader: Option<ShaderModuleId>,
        frame: BufferId,
        range: Option<Aabb>,
        generated: Option<(BufferId, usize)>,
        shadow_casters: bool,
        output: Option<&ShadowOutput>,
    ) -> gpui::Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        // Shadow maps do not have a camera Hi-Z occluder pyramid. Avoid
        // dispatching that pass three times for no useful visibility result.
        if !shadow_casters {
            self.hiz.dispatch(device, frame)?;
        }
        let (min, max) = range.map_or(([-f32::MAX; 3], [f32::MAX; 3]), |range| {
            (
                [range.min.x, range.min.y, range.min.z],
                [range.max.x, range.max.y, range.max.z],
            )
        });
        let occlusion_enabled =
            !shadow_casters && !self.occlusion_disabled && self.hiz.has_occluders();
        let count = u32::try_from(self.count).context("GPU culling batch count exceeds u32")?;
        let tail_start = u32::try_from(self.singleton_start)
            .context("GPU culling singleton tail exceeds u32")?;
        let (normal_groups, singleton_groups) = dispatch_groups(
            count, tail_start, singleton_shader.is_some(),
        );
        let compact_start = if singleton_groups == 0 { count } else { tail_start };
        let mut range_bytes = [0; 48];
        for (chunk, value) in range_bytes
            .chunks_exact_mut(4)
            .zip([min[0], min[1], min[2], if shadow_casters { -1.0 } else if occlusion_enabled { 1.0 } else { 0.0 }, max[0], max[1], max[2], 0.0])
        {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        for (bytes, value) in range_bytes[32..48].chunks_exact_mut(4)
            .zip([count, compact_start, 0, 0])
        {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        let (arguments, visible_instances, range_buffer) = if let Some(output) = output {
            debug_assert!(shadow_casters && output.fits(self));
            device.write_buffer(output.range, 0, &range_bytes)?;
            (output.arguments, output.visible_instances, output.range)
        } else {
            (self.arguments, self.visible_instances, self.range)
        };
        if output.is_none() && self.range_bounds != Some((range, occlusion_enabled, self.count, compact_start as usize, shadow_casters)) {
            device.write_buffer(self.range, 0, &range_bytes)?;
            self.range_bounds = Some((range, occlusion_enabled, self.count, compact_start as usize, shadow_casters));
        }
        let bindings = [
            compute_binding(
                0,
                frame,
                FRAME_PARAMS_STRIDE as u64,
                ComputeBufferAccess::Uniform,
            ),
            compute_binding(
                1,
                self.bounds,
                (self.resident_slots.high_water().max(1) * BOUNDS_STRIDE) as u64,
                ComputeBufferAccess::ReadOnly,
            ),
            compute_binding(
                2,
                arguments,
                self.count as u64 * ARGUMENT_STRIDE,
                ComputeBufferAccess::ReadWrite,
            ),
            compute_binding(
                3,
                visible_instances,
                self.instances as u64 * 4,
                ComputeBufferAccess::ReadWrite,
            ),
            compute_binding(
                4,
                self.batches,
                self.count as u64 * ARGUMENT_STRIDE,
                ComputeBufferAccess::ReadOnly,
            ),
            compute_binding(5, range_buffer, 48, ComputeBufferAccess::Uniform),
            compute_binding(
                6,
                generated.map_or(self.batches, |(buffer, _)| buffer),
                generated.map_or(self.count as u64 * ARGUMENT_STRIDE, |(_, capacity)| {
                    capacity as u64 * ARGUMENT_STRIDE
                }),
                ComputeBufferAccess::ReadOnly,
            ),
            compute_binding(
                7,
                self.hiz.depths,
                (super::hiz::WORDS * 4) as u64,
                ComputeBufferAccess::ReadOnly,
            ),
            compute_binding(
                8,
                self.slot_map,
                (self.instances.max(1) * 4) as u64,
                ComputeBufferAccess::ReadOnly,
            ),
        ];
        // When Quad instancing and GeneratedMesh singletons coexist, use
        // the normal kernel only for the prefix containing all non-singletons,
        // then use 64 independent lanes for the contiguous singleton tail.
        // Both dispatches share the *same* range uniform and indirect buffer,
        // so no CPU readback, binding rebuild, or draw-record permutation.
        let total_groups = normal_groups.saturating_add(singleton_groups);
        if super::renderer::trace_timings()
            && self.last_singleton_report != Some((normal_groups as usize, singleton_groups as usize))
        {
            eprintln!(
                "gpui3d cull_mode singleton_compaction={} batches={} normal_workgroups={} singleton_workgroups={} workgroups={} saved_workgroups={} tail_start={}",
                singleton_groups != 0, count, normal_groups, singleton_groups,
                total_groups, count.saturating_sub(total_groups), compact_start,
            );
            self.last_singleton_report =
                Some((normal_groups as usize, singleton_groups as usize));
        }
        let capabilities = device.compute_capabilities();
        // The culling kernel READS physical Bounds slots and WRITES indirect
        // arguments, but dispatch_compute currently exports no SubmissionId.
        // Reserve an untracked native-use epoch BEFORE dispatch: even a partial
        // batch that later fails cannot permit premature physical-slot reuse.
        // The same ordered GPU-owner queue's subsequent completed consumer
        // fence (or global GPU-idle proof) seals this dependency.
        if total_groups != 0 {
            self.resident_slots.untracked_gpu_access_submitted();
        }
        match (normal_groups, singleton_groups) {
            (0, 0) => {}
            (normal, 0) => {
                let grid = capabilities.plan_linear_dispatch_2d(normal)?;
                dispatch_profiled(device, &[ComputeDispatch {
                    shader,
                    bindings: &bindings,
                    workgroups: grid,
                }], gfx_core::GpuTimestampStage::Visibility)?;
            }
            (0, singleton) => {
                let grid = capabilities.plan_linear_dispatch_2d(singleton)?;
                dispatch_profiled(device, &[ComputeDispatch {
                    shader: singleton_shader.expect("singleton kernel exists for selected path"),
                    bindings: &bindings,
                    workgroups: grid,
                }], gfx_core::GpuTimestampStage::Visibility)?;
            }
            (normal, singleton) => {
                // Vulkan and DX12 co-record both kernels into a single native
                // batch instead of paying two compute submissions per frame.
                // The original and singleton kernels write disjoint indirect
                // argument ranges, so neither dispatch depends on the other.
                let dispatches = [
                    ComputeDispatch {
                        shader,
                        bindings: &bindings,
                        workgroups: capabilities.plan_linear_dispatch_2d(normal)?,
                    },
                    ComputeDispatch {
                        shader: singleton_shader.expect("singleton kernel exists for selected path"),
                        bindings: &bindings,
                        workgroups: capabilities.plan_linear_dispatch_2d(singleton)?,
                    },
                ];
                dispatch_profiled(device, &dispatches, gfx_core::GpuTimestampStage::Visibility)?;
            }
        }
        Ok(())
    }

    pub(super) fn destroy(self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        self.hiz.destroy(device)?;
        device.destroy_buffer(self.bounds)?;
        device.destroy_buffer(self.batches)?;
        device.destroy_buffer(self.arguments)?;
        device.destroy_buffer(self.visible_instances)?;
        device.destroy_buffer(self.range)?;
        device.destroy_buffer(self.slot_map)?;
        Ok(())
    }
}

#[cfg(test)]
mod structural_mapping_tests {
    use super::*;
    use crate::prepare::StructuralDrawEdit;

    fn edit(old: std::ops::Range<usize>, new: std::ops::Range<usize>) -> StructuralDrawEdit {
        StructuralDrawEdit { old, new }
    }

    fn apply(previous: &[u32], next_len: usize, patches: &[(u64, Vec<u8>)]) -> Vec<u32> {
        let mut bytes = previous.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        bytes.resize(next_len * 4, 0);
        for (offset, patch) in patches {
            let start = *offset as usize;
            assert!(start + patch.len() <= bytes.len());
            bytes[start..start + patch.len()].copy_from_slice(patch);
        }
        bytes.chunks_exact(4).map(|chunk| {
            u32::from_le_bytes(chunk.try_into().unwrap())
        }).collect()
    }

    #[test]
    fn append_and_tail_retirement_skip_existing_gpu_mapping() {
        let old = (0..32_768u32).collect::<Vec<_>>();
        let mut appended = old.clone();
        appended.extend([40_000, 40_001]);
        let added = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(old.len()..old.len(), old.len()..appended.len())],
        };
        let patches = resident_structural_mapping_patches(&old, &appended, &added).unwrap();
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].0, (old.len() * 4) as u64);
        assert_eq!(patches[0].1.len(), 8);
        assert_eq!(apply(&old, appended.len(), &patches), appended);

        let shortened = &old[..old.len() - 7];
        let removed = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(shortened.len()..old.len(), shortened.len()..shortened.len())],
        };
        let patches = resident_structural_mapping_patches(&old, shortened, &removed).unwrap();
        assert!(patches.is_empty(), "retired GPU tail is outside the live draw count");
        assert_eq!(apply(&old, shortened.len(), &patches), shortened);
    }

    #[test]
    fn fixed_width_section_replacement_uploads_only_changed_slots() {
        let old = (0..4096u32).collect::<Vec<_>>();
        let mut next = old.clone();
        next[2048] = 50_000;
        next[2050] = 50_002;
        let delta = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(2040..2060, 2040..2060)],
        };
        let patches = resident_structural_mapping_patches(&old, &next, &delta).unwrap();
        assert!(patches.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() <= 20 * 4);
        assert_eq!(apply(&old, next.len(), &patches), next);
        assert!(resident_structural_mapping_patches(&old, &old, &delta).unwrap().is_empty());
    }

    #[test]
    fn middle_insertion_and_removal_preserve_unmodified_prefix() {
        let old = (0..16_384u32).collect::<Vec<_>>();
        let mut inserted = old.clone();
        inserted.splice(300..300, [50_000, 50_001]);
        let add = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(300..300, 300..302)],
        };
        let patches = resident_structural_mapping_patches(&old, &inserted, &add).unwrap();
        assert_eq!(patches[0].0, 300 * 4);
        assert_eq!(apply(&old, inserted.len(), &patches), inserted);

        let mut removed = old.clone();
        removed.drain(300..302);
        let remove = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(300..302, 300..300)],
        };
        let patches = resident_structural_mapping_patches(&old, &removed, &remove).unwrap();
        assert_eq!(patches[0].0, 300 * 4);
        assert_eq!(apply(&old, removed.len(), &patches), removed);
    }

    #[test]
    fn opposing_splices_stop_uploading_after_logical_offset_recovers() {
        let old = (0..4096u32).collect::<Vec<_>>();
        let mut next = old.clone();
        next.splice(100..100, [60_000, 60_001]);
        next.drain(504..506); // original indices 502..504
        let delta = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(100..100, 100..102), edit(502..504, 504..504)],
        };
        let patches = resident_structural_mapping_patches(&old, &next, &delta).unwrap();
        assert!(patches.iter().all(|(start, bytes)| *start as usize + bytes.len() <= 504 * 4));
        assert_eq!(apply(&old, next.len(), &patches), next);
    }

    #[test]
    fn fragmented_splices_fall_back_to_bounded_general_diff() {
        let old = (0..1024u32).collect::<Vec<_>>();
        let mut next = old.clone();
        let edits = (0..18).map(|i| {
            let at = i * 40;
            next[at] += 10_000;
            edit(at..at + 1, at..at + 1)
        }).collect();
        let delta = StructuralDrawDelta { previous_count: old.len(), edits };
        assert!(resident_structural_mapping_patches(&old, &next, &delta).is_none());
        let patches = resident_mapping_patches(&old, &next);
        assert_eq!(apply(&old, next.len(), &patches), next);
        let malformed = StructuralDrawDelta {
            previous_count: old.len(),
            edits: vec![edit(50..51, 50..51), edit(40..41, 40..41)],
        };
        assert!(resident_structural_mapping_patches(&old, &next, &malformed).is_none());
    }
}

#[cfg(test)]
mod portal_visibility_tests {
    use super::*;

    #[test]
    fn physical_visibility_patches_restore_original_hiz_bits() {
        let original = BoundsRecordKey([0, 0, 0, 1, 0, 0, 0, 1.0f32.to_bits(), 0, 0, 0, 0]);
        let resident = vec![Some(original), Some(original)];
        let old = HashSet::from([0usize]);
        let updated = HashSet::from([1usize]);
        assert_eq!(
            plan_portal_visibility_words(&old, &updated, &resident, false),
            [(0, 1.0f32.to_bits()), (1, PORTAL_HIDDEN_WORD)]
        );
        assert_eq!(
            plan_portal_visibility_words(&updated, &updated, &resident, false),
            []
        );
        assert_eq!(
            plan_portal_visibility_words(&updated, &updated, &resident, true),
            [(1, PORTAL_HIDDEN_WORD)]
        );
        assert_eq!(
            plan_portal_visibility_words(&updated, &HashSet::new(), &resident, false),
            [(1, 1.0f32.to_bits())]
        );
    }

    #[test]
    fn adjacent_portal_masks_coalesce_into_one_driver_write() {
        let resident = (0..6)
            .map(|slot| Some(BoundsRecordKey([
                slot, 2, 3, 4, 5, 6, 7, 1.0f32.to_bits(), 9, 10, 11, 12,
            ])))
            .collect::<Vec<_>>();
        let patches = (1..=4)
            .map(|slot| (slot, PORTAL_HIDDEN_WORD))
            .collect::<Vec<_>>();
        let grouped = encode_portal_visibility_patches(&patches, &resident);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].0, BOUNDS_STRIDE as u64);
        assert_eq!(grouped[0].1.len(), BOUNDS_STRIDE * 4);
        for (i, record) in grouped[0].1.chunks_exact(BOUNDS_STRIDE).enumerate() {
            assert_eq!(u32::from_le_bytes(record[..4].try_into().unwrap()), i as u32 + 1);
            assert_eq!(
                u32::from_le_bytes(record[28..32].try_into().unwrap()),
                PORTAL_HIDDEN_WORD,
            );
            assert_eq!(u32::from_le_bytes(record[32..36].try_into().unwrap()), 9);
        }
    }

    #[test]
    fn isolated_portal_mask_updates_only_four_bytes() {
        let resident = vec![Some(BoundsRecordKey([0; 12])); 8];
        let grouped = encode_portal_visibility_patches(
            &[(1, PORTAL_HIDDEN_WORD), (6, 1.0f32.to_bits())],
            &resident,
        );
        assert_eq!(
            grouped.iter().map(|(offset, bytes)| (*offset, bytes.len())).collect::<Vec<_>>(),
            [(BOUNDS_STRIDE as u64 + PORTAL_WORD_OFFSET, 4),
             (6 * BOUNDS_STRIDE as u64 + PORTAL_WORD_OFFSET, 4)]
        );
    }

    #[test]
    fn mask_patch_byte_offset_is_the_existing_bounds_max_w_word() {
        assert_eq!(BOUNDS_STRIDE, 48);
        assert_eq!(PORTAL_WORD_OFFSET, 28);
        assert_eq!(PORTAL_HIDDEN_WORD, 2.0f32.to_bits());
    }
}

#[cfg(test)]
mod singleton_dispatch_tests {
    use super::*;

    #[test]
    fn generated_singletons_reduce_dispatch_groups_without_reordering() {
        assert_eq!(dispatch_groups(65_993, 0, true), (0, 1032));
        assert_eq!(dispatch_groups(65_993, 65_993, true), (65_993, 0));
        assert_eq!(dispatch_groups(65_993, 0, false), (65_993, 0));
        assert_eq!(dispatch_groups(1, 0, true), (1, 0));
        assert_eq!(dispatch_groups(64, 0, true), (64, 0));
        assert_eq!(dispatch_groups(65, 0, true), (0, 2));
    }

    #[test]
    fn mixed_quad_instancing_and_generated_sections_keep_both_dispatch_paths() {
        assert_eq!(dispatch_groups(65_993, 96, true), (96, 1030));
        assert_eq!(dispatch_groups(65_993, 96, false), (65_993, 0));
        assert_eq!(dispatch_groups(200, 180, true), (200, 0));
        assert_eq!(dispatch_groups(200, 135, true), (135, 2));
        assert_eq!(dispatch_groups(200, 200, true), (200, 0));
    }
}

#[cfg(test)]
fn encode_bounds(draws: &[PreparedDraw]) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode_bounds_into(draws, &mut bytes);
    bytes
}

#[cfg(test)]
fn encode_bounds_into(draws: &[PreparedDraw], bounds: &mut Vec<u8>) {
    bounds.clear();
    bounds.reserve(draws.len() * BOUNDS_STRIDE);
    for draw in draws {
        for value in [draw.bounds.min.x, draw.bounds.min.y, draw.bounds.min.z] {
            bounds.extend_from_slice(&value.to_le_bytes());
        }
        bounds.extend_from_slice(&draw.part.index_count().to_le_bytes());
        for value in [
            draw.bounds.max.x,
            draw.bounds.max.y,
            draw.bounds.max.z,
            if draw.depth_bias != 0.0 || draw.pixel_offset != crate::Vec2::ZERO {
                1.0
            } else {
                0.0
            },
        ] {
            bounds.extend_from_slice(&value.to_le_bytes());
        }
        let origin = draw.culling_origin;
        for value in [
            origin.map_or(0.0, |value| value.x),
            origin.map_or(0.0, |value| value.y),
            origin.map_or(0.0, |value| value.z),
            origin_flag(draw),
        ] {
            bounds.extend_from_slice(&value.to_le_bytes());
        }
    }
}

// Both culling kernels write batch.zw verbatim, even for invisible draws.
// The full encoder writes [0, first_instance] and the canonical tail [0, i].
fn linear_instance_layout(batches: &[DrawBatchRange]) -> bool {
    batches.iter().enumerate().all(|(i, b)| b.first_instance == i && b.instance_count == 1)
}

fn argument_usage(linear_instances: bool) -> BufferUsage {
    let mut usage = BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE | BufferUsage::INDIRECT;
    usage.set(BufferUsage::INDIRECT_LINEAR_INSTANCES, linear_instances);
    usage
}

// The DX11 linear base-constant pool covers 262144 rows. Keep the upper
// half for packed draws, without growing buffers on small views or other APIs.
fn run_storage(linear: bool, instances: usize, batches: usize) -> bool {
    linear && instances == batches && (4096..=131_072).contains(&instances)
}

// The DX12 ordered suffix holds up to one 32-byte native record per
// candidate. DX11 stores the fifth word in an unused continuation slot.
fn argument_bytes(batches: usize, packed: bool, ordered: bool) -> u64 {
    let stride = if ordered { 48 } else if packed { 32 } else { ARGUMENT_STRIDE };
    batches as u64 * stride
}

// DX12 reserves an ordered output suffix. Dense runs share the same
// per-instance span storage as the DX11 compactor.
fn ordered_storage(backend: BackendKind, batches: usize) -> bool {
    backend == BackendKind::Dx12 && (4096..=262_144).contains(&batches)
}

fn create_buffers(
    device: &mut dyn ExtensionDevice,
    instances: usize,
    batches: usize,
    memory_location: MemoryLocation,
    linear_instances: bool,
    ordered: bool,
) -> gpui::Result<[BufferId; 6]> {
    let read = BufferUsage::STORAGE | BufferUsage::COPY_DST;
    let write = BufferUsage::STORAGE | BufferUsage::STORAGE_WRITE;
    let packed = run_storage(linear_instances, instances, batches);
    let rows = if packed || ordered { batches * 2 } else { batches };
    let specs = [
        (instances as u64 * BOUNDS_STRIDE as u64, read),
        (rows as u64 * ARGUMENT_STRIDE, read),
        (
            argument_bytes(batches, packed, ordered),
            argument_usage(linear_instances && !ordered),
        ),
        (instances as u64 * if packed || ordered { 16 } else { 4 }, write),
        (48, BufferUsage::UNIFORM | BufferUsage::COPY_DST),
        (instances as u64 * 4, read),
    ];
    allocate_buffers(device, specs, memory_location)
}

fn allocate_buffers<const N: usize>(
    device: &mut dyn ExtensionDevice,
    specs: [(u64, BufferUsage); N],
    memory_location: MemoryLocation,
) -> gpui::Result<[BufferId; N]> {
    let mut buffers = Vec::with_capacity(N);
    for (size, usage) in specs {
        match device.create_buffer(&BufferDescriptor {
            label: Some("gpui_3d GPU culling".into()),
            size,
            usage,
            memory_location: if usage.contains(BufferUsage::UNIFORM) {
                memory_location
            } else {
                MemoryLocation::GpuOnly
            },
        }) {
            Ok(buffer) => buffers.push(buffer),
            Err(error) => {
                for buffer in buffers {
                    device.destroy_buffer(buffer)?;
                }
                return Err(error.into());
            }
        }
    }
    buffers
        .try_into()
        .map_err(|_| anyhow!("GPU culling buffer count mismatch"))
}

fn compute_binding(
    binding: u32,
    buffer: BufferId,
    size: u64,
    access: ComputeBufferAccess,
) -> ComputeBufferBinding {
    ComputeBufferBinding {
        binding,
        buffer: BufferBinding {
            buffer,
            offset: 0,
            size,
            stride: None,
        },
        access,
    }
}

/// Resolve the logical culling batch metadata once, with no intermediate
/// 16-byte-per-batch staging array.
fn batch_record_keys(
    draws: &[PreparedDraw],
    batches: &[DrawBatchRange],
    meshes: Option<&std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>>,
    keys: &mut Vec<BatchRecordKey>,
) -> gpui::Result<()> {
    keys.clear();
    keys.reserve(batches.len());
    for batch in batches {
        let end = batch
            .first_instance
            .checked_add(batch.instance_count)
            .ok_or_else(|| anyhow!("GPU batch range overflow"))?;
        draws
            .get(batch.first_instance..end)
            .filter(|draws| !draws.is_empty())
            .ok_or_else(|| anyhow!("GPU batch references invalid draw range"))?;
        let generated = meshes.is_some_and(|meshes| {
            meshes
                .get(&super::scene::mesh_key(&draws[batch.first_instance], true))
                .is_some_and(|mesh| mesh.generated.is_some())
        });
        if generated && batch.instance_count != 1 {
            return Err(anyhow!("generated mesh culling requires singleton batches"));
        }
        keys.push(BatchRecordKey([
            u32::from(generated),
            u32::try_from(batch.instance_count)?,
            0,
            u32::try_from(batch.first_instance)?,
        ]));
    }
    Ok(())
}

/// Generate only appended canonical GPU Batch descriptors. The indirect
/// Compute ABI consumes four u32 words per logical singleton draw; inserting
/// a Section in the middle does not affect any already-resident descriptor.
fn encode_generated_singleton_tail(
    previous_count: usize,
    next_count: usize,
    bytes: &mut Vec<u8>,
) -> gpui::Result<()> {
    // Verify bounds before the GPU upload, so later metadata commit cannot
    // fail after the native BufferWrite batch has succeeded.
    u32::try_from(next_count)
        .context("GPU generated batch index exceeds the u32 draw ABI")?;
    let tail_bytes = next_count.saturating_sub(previous_count)
        .checked_mul(ARGUMENT_STRIDE as usize)
        .ok_or_else(|| anyhow!("GPU generated batch upload byte count overflow"))?;
    bytes.clear();
    bytes.reserve(tail_bytes);
    for index in previous_count..next_count {
        for word in [1u32, 1, 0, index as u32] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    Ok(())
}

/// Commit only after every GPU write has succeeded. The physical culling
/// Batch descriptor at logical i does not depend on its Section identity;
/// only changes in the effective length must be reflected in the mirror.
fn commit_generated_singleton_tail(
    keys: &mut Vec<BatchRecordKey>,
    resident_bytes: &mut Vec<u8>,
    new_count: usize,
    encoded_tail: &[u8],
) {
    let old_count = keys.len();
    debug_assert_eq!(resident_bytes.len(), old_count * ARGUMENT_STRIDE as usize);
    debug_assert_eq!(
        encoded_tail.len(),
        new_count.saturating_sub(old_count) * ARGUMENT_STRIDE as usize,
    );
    keys.truncate(new_count);
    resident_bytes.truncate(new_count * ARGUMENT_STRIDE as usize);
    for index in old_count..new_count {
        keys.push(BatchRecordKey([1, 1, 0, index as u32]));
    }
    resident_bytes.extend_from_slice(encoded_tail);
}

/// Preserve the previous GPU Batch table and patch only records affected by
/// Section addition/removal or generated-mesh changes. An empty output when
/// keys/extent match is a sentinel for reusing the already committed buffer.
fn encode_batches_cached(
    draws: &[PreparedDraw],
    batches: &[DrawBatchRange],
    meshes: Option<&std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>>,
    previous: &[BatchRecordKey],
    previous_bytes: &[u8],
    next: &mut Vec<BatchRecordKey>,
    output: &mut Vec<u8>,
) -> gpui::Result<usize> {
    batch_record_keys(draws, batches, meshes, next)?;
    let size = batches.len()
        .checked_mul(ARGUMENT_STRIDE as usize)
        .ok_or_else(|| anyhow!("GPU batch descriptor size overflow"))?;
    // One sequential comparison finds the first genuinely dirty batch row.
    // Previous code separately counted all changed records, compared both
    // entire key vectors, then walked them a third time to encode changes.
    // On a stable 100K+ Section scene this returns without copying the
    // resident CPU snapshot; on deltas it visits no unaffected prefix twice.
    let first_dirty = next.iter().enumerate().position(|(index, key)| {
        previous.get(index) != Some(key)
            || previous_bytes.len() < (index + 1) * ARGUMENT_STRIDE as usize
    });
    output.clear();
    if first_dirty.is_none()
        && previous.len() == next.len()
        && previous_bytes.len() == size
    {
        return Ok(0);
    }
    output.extend_from_slice(previous_bytes);
    output.resize(size, 0);
    let mut dirty = 0;
    for (index, key) in next.iter().enumerate().skip(first_dirty.unwrap_or(next.len())) {
        if previous.get(index) != Some(key) {
            dirty += 1;
        } else if previous_bytes.len() >= (index + 1) * ARGUMENT_STRIDE as usize {
            continue;
        }
        let start = index * ARGUMENT_STRIDE as usize;
        for (word, value) in key.0.iter().enumerate() {
            output[start + word * 4..start + word * 4 + 4]
                .copy_from_slice(&value.to_le_bytes());
        }
    }
    Ok(dirty)
}

#[cfg(test)]
fn encode_batches_into(
    draws: &[PreparedDraw],
    batches: &[DrawBatchRange],
    meshes: Option<&std::collections::HashMap<(crate::MeshId, bool), super::gpu::MeshResources>>,
    bytes: &mut Vec<u8>,
) -> gpui::Result<()> {
    let mut keys = Vec::new();
    batch_record_keys(draws, batches, meshes, &mut keys)?;
    bytes.clear();
    bytes.reserve(keys.len() * ARGUMENT_STRIDE as usize);
    for key in keys {
        for word in key.0 {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "windows", target_os = "linux", target_os = "freebsd")))]
#[path = "culling_tests.rs"]
pub(super) mod tests;


#[cfg(test)]
mod bounds_cache_tests {
    use super::*;

    #[test]
    fn structural_generated_batch_mirror_matches_canonical_full_encoding() {
        let mut keys = Vec::new();
        let mut committed = Vec::new();
        let mut scratch = Vec::new();
        encode_generated_singleton_tail(0, 128, &mut scratch).unwrap();
        commit_generated_singleton_tail(&mut keys, &mut committed, 128, &scratch);
        assert_eq!(keys.len(), 128);
        let old_bytes = committed.clone();

        // An unload in the middle shifts the owning Section identity but
        // leaves [1,1,0,i] byte-for-byte identical for every surviving i.
        encode_generated_singleton_tail(128, 127, &mut scratch).unwrap();
        assert!(scratch.is_empty());
        commit_generated_singleton_tail(&mut keys, &mut committed, 127, &scratch);
        assert_eq!(&committed[..], &old_bytes[..127 * ARGUMENT_STRIDE as usize]);

        // A new Section at logical 0 appends one record at the tail only.
        encode_generated_singleton_tail(127, 128, &mut scratch).unwrap();
        commit_generated_singleton_tail(&mut keys, &mut committed, 128, &scratch);
        assert_eq!(committed, old_bytes);
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(key.0, [1, 1, 0, index as u32]);
        }
    }

    #[test]
    fn structural_generated_batches_only_encode_new_tail() {
        let mut bytes = Vec::new();
        encode_generated_singleton_tail(70_000, 70_002, &mut bytes).unwrap();
        assert_eq!(bytes.len(), 2 * ARGUMENT_STRIDE as usize);
        for (index, record) in bytes.chunks_exact(ARGUMENT_STRIDE as usize).enumerate() {
            let words = record.chunks_exact(4).map(|value| {
                u32::from_le_bytes(value.try_into().unwrap())
            }).collect::<Vec<_>>();
            assert_eq!(words, [1, 1, 0, 70_000 + index as u32]);
        }
        encode_generated_singleton_tail(70_002, 69_999, &mut bytes).unwrap();
        assert!(bytes.is_empty(), "Section unload needs no native Batch rewrite");
        encode_generated_singleton_tail(70_000, 70_000, &mut bytes).unwrap();
        assert!(bytes.is_empty());
    }
    use crate::{Camera, Mesh, Node, Scene, Transform, Vec3};
    use std::sync::Arc;

    fn sample_draws() -> Vec<PreparedDraw> {
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        for index in 0..16 {
            scene.insert(
                None,
                Node::new()
                    .with_mesh(mesh.clone())
                    .with_transform(Transform {
                        translation: Vec3::new(index as f32 * 0.6, 0.0, 0.0),
                        ..Transform::IDENTITY
                    }),
            ).unwrap();
        }
        let camera = Camera::perspective(
            Vec3::new(0.0, 0.0, 40.0), Vec3::ZERO, Vec3::Y, 1.0, 0.1, 100.0,
        );
        crate::PreparedScene::new(&scene, camera, 1.0).unwrap().draws
    }

    #[test]
    fn cached_bounds_match_canonical_encoder_on_shift_and_edit() {
        let draws = sample_draws();
        assert!(draws.len() >= 8);
        let mut old_keys = Vec::new();
        let mut next_keys = Vec::new();
        let mut encoded = Vec::new();
        let mut scratch = Vec::new();
        let first_count = encode_bounds_cached(
            &draws, &old_keys, &[], &mut next_keys, &mut encoded, &mut scratch,
        );
        assert_eq!(first_count, draws.len());
        assert_eq!(encoded, encode_bounds(&draws));

        let old_bytes = encoded.clone();
        let preserved_keys = next_keys.clone();
        let unchanged = encode_bounds_cached(
            &draws, &preserved_keys, &old_bytes,
            &mut next_keys, &mut encoded, &mut scratch,
        );
        assert_eq!(unchanged, 0);
        assert!(encoded.is_empty(),
            "unchanged bounds should reuse resident CPU staging without a full copy");
        assert_eq!(next_keys, preserved_keys);
        std::mem::swap(&mut old_keys, &mut next_keys);
        let mut shifted = draws.clone();
        shifted.remove(2);
        let count = encode_bounds_cached(
            &shifted, &old_keys, &old_bytes, &mut next_keys, &mut encoded, &mut scratch,
        );
        assert_eq!(count, 0, "shifted unchanged bounds should reuse resident bytes");
        assert_eq!(encoded, encode_bounds(&shifted));

        let shifted_bytes = encoded.clone();
        std::mem::swap(&mut old_keys, &mut next_keys);
        shifted[3].bounds.max.x += 0.5;
        let count = encode_bounds_cached(
            &shifted, &old_keys, &shifted_bytes, &mut next_keys, &mut encoded, &mut scratch,
        );
        assert_eq!(count, 1);
        assert_eq!(encoded, encode_bounds(&shifted));
    }

    #[test]
    fn bitwise_key_preserves_culling_record_bytes() {
        let draws = sample_draws();
        for draw in &draws {
            let key = BoundsRecordKey::from_draw(draw);
            let encoded_key = key.0.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>();
            assert_eq!(encoded_key, encode_bounds(std::slice::from_ref(draw)));
        }
    }
    #[test]
    fn incremental_batch_upload_only_encodes_changed_records() {
        let draws = sample_draws();
        let batches = (0..draws.len()).map(|i| DrawBatchRange {
            first_instance: i,
            instance_count: 1,
        }).collect::<Vec<_>>();
        let mut old_keys = Vec::new();
        let mut keys = Vec::new();
        let mut bytes = Vec::new();
        let mut reference = Vec::new();
        let first = encode_batches_cached(
            &draws, &batches, None, &[], &[],
            &mut keys, &mut bytes,
        ).unwrap();
        assert_eq!(first, batches.len());
        encode_batches_into(&draws, &batches, None, &mut reference).unwrap();
        assert_eq!(bytes, reference);
        let previous_bytes = bytes.clone();
        std::mem::swap(&mut old_keys, &mut keys);
        let identical = encode_batches_cached(
            &draws, &batches, None, &old_keys, &previous_bytes,
            &mut keys, &mut bytes,
        ).unwrap();
        assert_eq!(identical, 0);
        assert!(bytes.is_empty(), "unchanged batch input must reuse GPU-resident data");

        let mut appended = batches.clone();
        appended.push(DrawBatchRange { first_instance: 0, instance_count: 1 });
        let appended_count = encode_batches_cached(
            &draws, &appended, None, &old_keys, &previous_bytes,
            &mut keys, &mut bytes,
        ).unwrap();
        assert_eq!(appended_count, 1);
        encode_batches_into(&draws, &appended, None, &mut reference).unwrap();
        assert_eq!(bytes, reference);
        let ranges = super::super::uploads::changed_ranges_for_keys(
            &old_keys, &keys, previous_bytes.len(),
            ARGUMENT_STRIDE as usize, 12, 4,
        );
        assert_eq!(ranges, vec![previous_bytes.len()..reference.len()]);

        let removed = &batches[..batches.len() - 3];
        let removed_count = encode_batches_cached(
            &draws, removed, None, &old_keys, &previous_bytes,
            &mut keys, &mut bytes,
        ).unwrap();
        assert_eq!(removed_count, 0);
        encode_batches_into(&draws, removed, None, &mut reference).unwrap();
        assert_eq!(bytes, reference);
    }

    #[test]
    fn middle_section_batch_delta_encodes_only_changed_descriptor() {
        let draws = sample_draws();
        let batches = (0..draws.len()).map(|index| DrawBatchRange {
            first_instance: index,
            instance_count: 1,
        }).collect::<Vec<_>>();
        let mut keys = Vec::new();
        let mut encoded = Vec::new();
        encode_batches_cached(
            &draws, &batches, None, &[], &[], &mut keys, &mut encoded,
        ).unwrap();
        let prior_keys = keys.clone();
        let prior_bytes = encoded.clone();
        let mut reordered = batches.clone();
        reordered[8].first_instance = 3;
        let changed = encode_batches_cached(
            &draws, &reordered, None, &prior_keys, &prior_bytes,
            &mut keys, &mut encoded,
        ).unwrap();
        assert_eq!(changed, 1);
        let mut reference = Vec::new();
        encode_batches_into(&draws, &reordered, None, &mut reference).unwrap();
        assert_eq!(encoded, reference);
        assert_eq!(&encoded[..8 * ARGUMENT_STRIDE as usize],
                   &prior_bytes[..8 * ARGUMENT_STRIDE as usize]);
    }

    fn apply_sparse_patches(mut bytes: Vec<u8>, patches: &[(u64, Vec<u8>)], len: usize) -> Vec<u8> {
        bytes.resize(len, 0);
        for (offset, data) in patches {
            let start = *offset as usize;
            bytes[start..start + data.len()].copy_from_slice(data);
        }
        bytes
    }

    #[test]
    fn dirty_candidate_updates_only_its_gpu_physical_bounds_slot() {
        let original = sample_draws();
        let mut keys = Vec::new();
        let (slots, mapping) =
            plan_resident_bounds(&StableDrawSlots::default(), &original, &mut keys).unwrap();
        let batches = (0..original.len()).map(|index| DrawBatchRange {
            first_instance: index, instance_count: 1,
        }).collect::<Vec<_>>();
        let mut batch_keys = Vec::new();
        batch_record_keys(&original, &batches, None, &mut batch_keys).unwrap();
        let mut updated = original.clone();
        updated[3].bounds.max.x += 1.0;
        let patch = sparse_resident_bounds_patches(
            &updated, &batches, None, &[3],
            &slots, &mapping, &keys, &batch_keys,
        ).unwrap();
        assert_eq!(patch.len(), 1);
        assert_eq!(patch[0].0, mapping[3] as usize);
        let expected = BoundsRecordKey::from_draw(&updated[3]);
        assert_eq!(patch[0].1, expected);
        assert_eq!(patch[0].2.as_slice(),
                   encode_bounds(std::slice::from_ref(&updated[3])));
        let unchanged = sparse_resident_bounds_patches(
            &original, &batches, None, &[3],
            &slots, &mapping, &keys, &batch_keys,
        ).unwrap();
        assert!(unchanged.is_empty());
        // Identity changes must re-plan the slot instead of writing the
        // bounds of one mesh into another mesh's resident address.
        updated[3] = original[2].clone();
        assert!(sparse_resident_bounds_patches(
            &updated, &batches, None, &[3],
            &slots, &mapping, &keys, &batch_keys,
        ).is_none());
    }

    #[test]
    fn streamed_sections_keep_resident_gpu_bounds_across_reorder_and_removal() {
        let draws = sample_draws();
        let mut initial_keys = Vec::new();
        let (slots, first_map) =
            plan_resident_bounds(&StableDrawSlots::default(), &draws, &mut initial_keys).unwrap();
        assert_eq!(first_map.len(), draws.len());
        let first_upload = resident_bounds_patches(&[], &initial_keys);
        let first_bytes = apply_sparse_patches(
            Vec::new(), &first_upload, slots.high_water() * BOUNDS_STRIDE,
        );
        for (draw, &physical) in draws.iter().zip(&first_map) {
            let expected = encode_bounds(std::slice::from_ref(draw));
            let start = physical as usize * BOUNDS_STRIDE;
            assert_eq!(&first_bytes[start..start + BOUNDS_STRIDE], expected);
        }
        let mut reordered = draws.clone();
        reordered.reverse();
        reordered.remove(3);
        let mut next_keys = Vec::new();
        let (next_slots, next_map) =
            plan_resident_bounds(&slots, &reordered, &mut next_keys).unwrap();
        for (draw, &physical) in reordered.iter().zip(&next_map) {
            let original_index = draws.iter().position(|other| other.node == draw.node).unwrap();
            assert_eq!(physical, first_map[original_index]);
        }
        assert_eq!(next_slots.high_water(), slots.high_water());
        let changes = resident_bounds_patches(&initial_keys, &next_keys);
        assert!(changes.is_empty(), "retired Bounds rows must not be cleared before GPU completion");
        let next_bytes = apply_sparse_patches(
            first_bytes, &changes, next_slots.high_water() * BOUNDS_STRIDE,
        );
        for (draw, &physical) in reordered.iter().zip(&next_map) {
            let expected = encode_bounds(std::slice::from_ref(draw));
            let start = physical as usize * BOUNDS_STRIDE;
            assert_eq!(&next_bytes[start..start + BOUNDS_STRIDE], expected);
        }
        assert!(!resident_mapping_patches(&first_map, &next_map).is_empty());
        let empty_change = resident_bounds_patches(&next_keys, &next_keys);
        assert!(empty_change.is_empty(), "unchanged Section bounds must not be uploaded");
    }

    #[test]
    fn retired_gpu_bounds_are_never_overwritten_by_adjacent_dirty_uploads() {
        let mut original = sample_draws();
        original.truncate(3);
        let original_keys = original.iter()
            .map(|draw| Some(BoundsRecordKey::from_draw(draw)))
            .collect::<Vec<_>>();
        let mut next_keys = original_keys.clone();
        next_keys[1] = None; // Retired physical row still read by native GPU work.
        let mut changed = original[2].clone();
        changed.bounds.max.x += 1.0;
        next_keys[2] = Some(BoundsRecordKey::from_draw(&changed));
        let patches = resident_bounds_patches(&original_keys, &next_keys);
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].0, (2 * BOUNDS_STRIDE) as u64);
        assert_eq!(patches[0].1.len(), BOUNDS_STRIDE);
        assert!(resident_bounds_patches(&original_keys, &[
            original_keys[0], None, original_keys[2],
        ]).is_empty());

        let old_masked = HashSet::from([1usize]);
        let next_masked = HashSet::new();
        let visibility = plan_portal_visibility_words(
            &old_masked, &next_masked, &next_keys, false,
        );
        assert!(visibility.is_empty(), "Portal restore must not touch a retired row");
    }

    #[test]
    fn only_changed_section_bounds_are_uploaded_and_slots_reused() {
        let draws = sample_draws();
        let mut original_keys = Vec::new();
        let (original_slots, original_map) =
            plan_resident_bounds(&StableDrawSlots::default(), &draws, &mut original_keys).unwrap();
        let mut next = draws.clone();
        next[4].bounds.max.x += 0.125;
        let mut keys = Vec::new();
        let (slots, next_map) =
            plan_resident_bounds(&original_slots, &next, &mut keys).unwrap();
        assert_eq!(slots.high_water(), original_slots.high_water());
        assert_eq!(next_map, original_map);
        let changed = resident_bounds_patches(&original_keys, &keys);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, original_map[4] as u64 * BOUNDS_STRIDE as u64);
        assert_eq!(changed[0].1.len(), BOUNDS_STRIDE);
        assert!(resident_mapping_patches(&original_map, &next_map).is_empty());
        // A removed culling Bounds row must not be rebound while the
        // previous DrawIndirect GPU read is still in flight.
        next.remove(0);
        let (removed, _) = plan_resident_bounds(&slots, &next, &mut keys).unwrap();
        next.push(draws[0].clone());
        let (inflight, unsafe_mapping) =
            plan_resident_bounds(&removed, &next, &mut keys).unwrap();
        assert!(inflight.high_water() > original_slots.high_water());
        assert_ne!(unsafe_mapping.last(), original_map.first());
        // The actual matching consumer fence releases the address; only
        // then may the next Section insertion reuse the physical Bounds row.
        let mut completed = removed;
        let fence = gfx_core::SubmissionId::from_parts(15, 1);
        completed.submission_accepted(fence);
        completed.submission_completed(fence);
        let (restored, restored_mapping) =
            plan_resident_bounds(&completed, &next, &mut keys).unwrap();
        assert_eq!(restored.high_water(), original_slots.high_water());
        assert_eq!(restored_mapping.last(), original_map.first());
    }

}
