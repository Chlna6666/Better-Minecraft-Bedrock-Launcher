//! Stable physical GPU draw slots for streamed voxel sections.
//!
//! The prepared scene keeps a dense logical order for transparent sorting and
//! culling. DrawParams and Instance records live at stable physical addresses;
//! a compact u32 logical-to-physical table decouples GPU storage from ordering.
//! Reusable slots have a completed GPU fence. Newly retired physical rows
//! are quarantined until a real submission-completion proof is received.

use super::*;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct BaseIdentity {
    node: NodeId,
    mesh: MeshId,
    // A reused MeshId with a new GPU allocation generation is not the same
    // physical DrawIndirect resource. Preserve the old row until its reader
    // fence completes instead of overwriting it in place.
    mesh_generation: u64,
    material: MaterialId,
    first_index: u32,
    index_count: u32,
    material_slot: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct SlotIdentity {
    base: BaseIdentity,
    occurrence: u32,
}

impl BaseIdentity {
    fn of(draw: &PreparedDraw) -> Self {
        Self {
            node: draw.node,
            mesh: draw.mesh.id(),
            mesh_generation: draw.mesh.generation(),
            material: draw.material.id(),
            first_index: draw.part.first_index(),
            index_count: draw.part.index_count(),
            material_slot: draw.part.material_slot(),
        }
    }
}

/// One accepted native DrawIndirect read. Every active physical slot is a
/// potential reader because GPU culling resolves visibility after submission.
/// An epoch avoids attributing submissions to slots created after that draw.
#[derive(Clone, Copy)]
struct NativeDrawUse {
    submission: gfx_core::SubmissionId,
    epoch: u64,
}

/// A retired set of physical rows and ALL native fences that might still read
/// them. The rows are Arc-backed to keep full scene replans inexpensive.
#[derive(Clone)]
struct RetiredSlotCohort {
    slots: Arc<[usize]>,
    pending: Vec<gfx_core::SubmissionId>,
    /// Exact native buffer allocation reads/writes captured for these slots.
    gpu_dependency: gfx_core::GpuRetirementDependencies,
    /// True if at least one native read had no completion handle. Only a
    /// subsequent, explicitly ordered GPU-owner submission can seal this gap.
    needs_ordered_fallback: bool,
}

#[derive(Clone, Default)]
pub(in crate::scene_view) struct StableDrawSlots {
    occupied: HashMap<SlotIdentity, usize>,
    identities: Vec<Option<SlotIdentity>>,
    /// First producer epoch that is allowed to reference this allocation.
    /// Retaining an identity across logical reorders preserves its epoch;
    /// reassigning a completed physical address begins a new lifetime.
    slot_first_use_epoch: Vec<u64>,
    free: Vec<usize>,
    /// Rows without an outstanding tracked producer. Even in this case an
    /// upload/unknown producer may be queued, so require an ordered fence.
    retired_unbound: Vec<usize>,
    retired_by_submission: Vec<RetiredSlotCohort>,
    in_flight_draws: Vec<NativeDrawUse>,
    /// Actual resident GPU allocation IDs and their per-physical-slot strides.
    /// This is not scene/material policy; only native resource bytes matter.
    resident_buffers: Vec<(gfx_core::BufferId, u64)>,
    gpu_dependencies: gfx_core::GpuSubmissionDependencyGraph,
    submission_epoch: u64,
    /// Native work without a reliable SubmissionId cannot be proven finished
    /// by completing any unrelated tracked producer.
    untracked_draw_use: bool,
}

impl StableDrawSlots {
    pub(in crate::scene_view) fn with_resident_buffers(
        buffers: &[(gfx_core::BufferId, u64)],
    ) -> Self {
        let mut slots = Self::default();
        slots.set_resident_buffers(buffers);
        slots
    }

    /// Associate physical slot storage with its current GPU buffer allocations.
    /// Replacing a backing buffer changes the allocation identity; old buffers
    /// are retired separately by the GPU owner, never silently aliased.
    pub(in crate::scene_view) fn set_resident_buffers(
        &mut self,
        buffers: &[(gfx_core::BufferId, u64)],
    ) {
        self.resident_buffers.clear();
        self.resident_buffers.extend_from_slice(buffers);
    }

    /// Snapshot a range of removed physical rows against the exact native
    /// byte ranges. Disjoint buffers cannot keep each other's slots alive.
    fn resource_retirement(&self, slots: &[usize]) -> gfx_core::GpuRetirementDependencies {
        let Some((&min_slot, &max_slot)) = slots.iter().min().zip(slots.iter().max()) else {
            return Default::default();
        };
        let regions = self
            .resident_buffers
            .iter()
            .filter_map(|&(buffer, stride)| {
                let start = (min_slot as u64).checked_mul(stride)?;
                let length = (max_slot as u64)
                    .checked_sub(min_slot as u64)?
                    .checked_add(1)?
                    .checked_mul(stride)?;
                gfx_core::GpuResourceSpan::buffer(buffer, start, length).ok()
            })
            .collect::<Vec<_>>();
        // A malformed/overflowed span cannot establish an early-release
        // proof. All buffers are validated and u32-addressed at allocation.
        self.gpu_dependencies.retirement(&regions)
    }

    /// Future multi-queue producers can register validated native resource
    /// reads/writes here, including their actual GPU-side wait prerequisites.
    /// This remains a single device-owner operation, without CPU waiting.
    pub(in crate::scene_view) fn register_native_access(
        &mut self,
        record: gfx_core::GpuSubmissionRecord,
    ) -> gfx_core::Result<()> {
        self.gpu_dependencies.register(record)
    }

    /// Called only AFTER the native owner has accepted an actual producer.
    /// Keep all outstanding readers: neither later acceptance nor a later
    /// fence completing can prove an independent earlier queue is finished.
    pub(in crate::scene_view) fn draw_producer_submitted(
        &mut self,
        submission: Option<gfx_core::SubmissionId>,
    ) {
        if let Some(submission) = submission {
            self.submission_epoch = self.submission_epoch.saturating_add(1);
            if !self
                .in_flight_draws
                .iter()
                .any(|reader| reader.submission == submission)
            {
                self.in_flight_draws.push(NativeDrawUse {
                    submission,
                    epoch: self.submission_epoch,
                });
            }
            if !self.resident_buffers.is_empty()
                && !self.gpu_dependencies.contains_submission(submission)
            {
                // The per-slot NativeDrawUse epoch is more precise than
                // recording a whole-buffer Graphics read here. A newly
                // allocated physical slot must not inherit an older frame's
                // DrawIndirect reader merely because it shares BufferId.
                // Register an ordering-only queue submission in the generic
                // graph; per-slot Graphics readers remain in in_flight_draws.
                if self
                    .register_native_access(gfx_core::GpuSubmissionRecord::new(
                        submission,
                        gfx_core::GpuQueueId::PRIMARY,
                        gfx_core::GpuWorkStage::Graphics,
                        Vec::new(),
                    ))
                    .is_err()
                {
                    // Fail closed rather than publish a corrupt native proof.
                    self.untracked_gpu_access_submitted();
                }
            }
        } else {
            self.untracked_gpu_access_submitted();
        }
    }

    /// Record a native Compute/Transfer operation with no exported fence.
    /// It may still read or write physical rows after host API return.
    /// Never infer its completion from an unrelated DrawIndirect fence.
    pub(in crate::scene_view) fn untracked_gpu_access_submitted(&mut self) {
        self.submission_epoch = self.submission_epoch.saturating_add(1);
        self.untracked_draw_use = true;
        for &(buffer, _) in &self.resident_buffers {
            self.gpu_dependencies.register_untracked(
                gfx_core::GpuQueueId::PRIMARY,
                gfx_core::GpuSubmissionAccess {
                    span: gfx_core::GpuResourceSpan::WholeBuffer(buffer),
                    access: gfx_core::GpuAccess::ReadBuffer,
                },
            );
        }
    }

    /// Snapshot the native GPU readers of each physical allocation, not the
    /// most recent SceneView producer or a single GUI texture consumer. A
    /// cohort is shared across rows with the same dependency set; there is no
    /// per-draw per-frame tracking or additional CPU/GPU synchronization.
    fn quarantine(&mut self, slots: Vec<usize>) {
        if slots.is_empty() {
            return;
        }
        let mut groups = HashMap::<Vec<gfx_core::SubmissionId>, Vec<usize>>::new();
        for slot in slots {
            let first_use = self.slot_first_use_epoch.get(slot).copied().unwrap_or(0);
            let pending = self
                .in_flight_draws
                .iter()
                .filter(|reader| reader.epoch >= first_use)
                .map(|reader| reader.submission)
                .collect::<Vec<_>>();
            groups.entry(pending).or_default().push(slot);
        }
        for (pending, slots) in groups {
            // One dependency query per retired cohort, NEVER per physical
            // Draw. Bulk Section unloads can remove 100K+ slots at once.
            let gpu_dependency = self.resource_retirement(&slots);
            if pending.is_empty() && gpu_dependency.safe_to_reuse() {
                self.retired_unbound.extend(slots);
                continue;
            }
            self.retired_by_submission.push(RetiredSlotCohort {
                slots: Arc::from(slots),
                pending,
                gpu_dependency,
                needs_ordered_fallback: self.untracked_draw_use,
            });
        }
    }

    pub(in crate::scene_view) fn has_retired_slots(&self) -> bool {
        !self.retired_unbound.is_empty() || !self.retired_by_submission.is_empty()
    }

    /// Only the same ordered GPU-owner Graphics queue may supply this
    /// fallback (the Sidecar uses its primary queue). A separate physical
    /// queue would instead require an explicit native semaphore dependency
    /// or GPU-global completion, never a coincidental consumer fence.
    pub(in crate::scene_view) fn submission_accepted(
        &mut self,
        submission: gfx_core::SubmissionId,
    ) {
        if !self.resident_buffers.is_empty()
            && !self.gpu_dependencies.contains_submission(submission)
            && (self.untracked_draw_use
                || !self.retired_unbound.is_empty()
                || self
                    .retired_by_submission
                    .iter()
                    .any(|cohort| !cohort.gpu_dependency.untracked_queues().is_empty()))
        {
            // An accepted primary-queue consumer is an ordered checkpoint,
            // not a new DrawParams read. The owner alone guarantees this queue.
            let _ = self
                .gpu_dependencies
                .register(gfx_core::GpuSubmissionRecord::new(
                    submission,
                    gfx_core::GpuQueueId::PRIMARY,
                    gfx_core::GpuWorkStage::Graphics,
                    Vec::new(),
                ));
        }
        if self.gpu_dependencies.contains_submission(submission) {
            let _ = self
                .gpu_dependencies
                .seal_untracked_queue(gfx_core::GpuQueueId::PRIMARY, submission);
        }
        if !self.retired_unbound.is_empty() {
            let slots = std::mem::take(&mut self.retired_unbound);
            let gpu_dependency = self.resource_retirement(&slots);
            self.retired_by_submission.push(RetiredSlotCohort {
                slots: Arc::from(slots),
                pending: vec![submission],
                gpu_dependency,
                needs_ordered_fallback: false,
            });
        }
        for cohort in &mut self.retired_by_submission {
            let _ = cohort.gpu_dependency.seal_ordered_queue(
                &self.gpu_dependencies,
                gfx_core::GpuQueueId::PRIMARY,
                submission,
            );
            if cohort.needs_ordered_fallback {
                if !cohort.pending.contains(&submission) {
                    cohort.pending.push(submission);
                }
                cohort.needs_ordered_fallback = false;
            }
        }
        self.untracked_draw_use = false;
    }

    /// Out-of-order GPU completions are legal; a row cannot be recycled until
    /// every snapshotted native reader AND any required fallback is finished.
    pub(in crate::scene_view) fn submission_completed(
        &mut self,
        submission: gfx_core::SubmissionId,
    ) {
        let proof = self.gpu_dependencies.complete(submission).ok();
        self.in_flight_draws.retain(|reader| {
            reader.submission != submission
                && !proof
                    .as_ref()
                    .is_some_and(|done| done.finished().contains(&reader.submission))
        });
        let mut index = 0;
        while index < self.retired_by_submission.len() {
            let cohort = &mut self.retired_by_submission[index];
            if let Some(proof) = &proof {
                cohort.gpu_dependency.mark_finished(proof);
            }
            cohort.pending.retain(|pending| {
                *pending != submission
                    && !proof
                        .as_ref()
                        .is_some_and(|done| done.finished().contains(pending))
            });
            if cohort.pending.is_empty()
                && !cohort.needs_ordered_fallback
                && cohort.gpu_dependency.safe_to_reuse()
            {
                let completed = self.retired_by_submission.swap_remove(index);
                self.free.extend(completed.slots.iter().copied());
            } else {
                index += 1;
            }
        }
    }

    /// This callback MUST mean that the owner has verified all GPU work is
    /// idle, not merely that a frame was accepted or a GUI surface vanished.
    pub(in crate::scene_view) fn gpu_work_completed(&mut self) {
        // A GUI owner may only have drained its primary Graphics queue.
        // That does NOT prove an independently scheduled Compute/Transfer
        // submission finished. Preserve every retirement cohort and its
        // resource dependencies until that queue's own native fence reports
        // completion or a true device-wide idle guarantee is established.
        if self.gpu_dependencies.has_independent_queue_work()
            || self.gpu_dependencies.has_untracked_work()
            || self.untracked_draw_use
        {
            // A Compute/Transfer submitted after the last tracked Graphics
            // fence can still be executing even though GPUI has drained its
            // known submission list. Await the next real native checkpoint.
            return;
        }
        self.free.append(&mut self.retired_unbound);
        for cohort in self.retired_by_submission.drain(..) {
            self.free.extend(cohort.slots.iter().copied());
        }
        self.in_flight_draws.clear();
        self.gpu_dependencies.reset_after_gpu_idle();
        self.untracked_draw_use = false;
    }
}

impl StableDrawSlots {
    pub(in crate::scene_view) fn high_water(&self) -> usize {
        self.identities.len()
    }

    /// Reclaim the unused *trailing* physical index space after a successful
    /// GPU publication. Interior holes remain stable/reusable; compacting them
    /// would relocate live DrawParams/Instance records and invalidate bindings.
    ///
    /// Delay this O(trailing holes) operation until occupancy falls below half
    /// of a reasonably large high-water mark, avoiding resize churn during
    /// ordinary camera streaming. The backing GPU buffer is not destroyed here.
    pub(in crate::scene_view) fn trim_unused_tail(&mut self) -> usize {
        let previous = self.identities.len();
        if previous < 256 || previous <= self.occupied.len().saturating_mul(2) {
            return previous;
        }
        // The physical tail cannot shrink while any retired row still has
        // an outstanding GPU reader. This O(1) conservative guard avoids
        // scanning potentially 100K+ retired slots on every streaming frame.
        // Once all matching fences complete, the regular trailing-hole trim
        // resumes without moving any live physical DrawParams/Instance row.
        if self.has_retired_slots() {
            return previous;
        }
        let next = self
            .identities
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        if next < previous {
            self.identities.truncate(next);
            self.slot_first_use_epoch.truncate(next);
            self.free.retain(|&slot| slot < next);
        }
        next
    }

    /// Validate a retained physical slot before applying a sparse Section
    /// change. Material, mesh and part identity changes require a complete
    /// transactional re-plan (including duplicate occurrence assignment).
    pub(in crate::scene_view) fn matches_resident_draw(
        &self,
        slot: u32,
        draw: &PreparedDraw,
    ) -> bool {
        self.identities
            .get(slot as usize)
            .and_then(Option::as_ref)
            .is_some_and(|identity| identity.base == BaseIdentity::of(draw))
    }

    /// Construct a transactional next state. No slot may be recycled until
    /// all draws from the previous scene have been accounted for.
    pub(in crate::scene_view) fn plan(
        &self,
        draws: &[PreparedDraw],
    ) -> gpui::Result<(Self, Vec<u32>)> {
        let mut occurrences = HashMap::<BaseIdentity, u32>::new();
        let mut wanted = Vec::with_capacity(draws.len());
        let mut live_slots = vec![false; self.identities.len()];
        for draw in draws {
            let base = BaseIdentity::of(draw);
            let count = occurrences.entry(base).or_default();
            let identity = SlotIdentity {
                base,
                occurrence: *count,
            };
            *count = count
                .checked_add(1)
                .ok_or_else(|| anyhow!("GPUI 3D duplicate draw identity overflow"))?;
            let old_slot = self.occupied.get(&identity).copied();
            if let Some(slot) = old_slot {
                live_slots[slot] = true;
            }
            wanted.push((identity, old_slot));
        }

        // Clone only compact physical metadata. The previous HashMap clone
        // rehashed every resident draw before removing missing ones; construct
        // only the live successor entries instead.
        let mut next = Self {
            occupied: HashMap::with_capacity(wanted.len()),
            identities: self.identities.clone(),
            slot_first_use_epoch: self.slot_first_use_epoch.clone(),
            free: self.free.clone(),
            retired_unbound: self.retired_unbound.clone(),
            retired_by_submission: self.retired_by_submission.clone(),
            in_flight_draws: self.in_flight_draws.clone(),
            resident_buffers: self.resident_buffers.clone(),
            gpu_dependencies: self.gpu_dependencies.clone(),
            submission_epoch: self.submission_epoch,
            untracked_draw_use: self.untracked_draw_use,
        };
        // Gather genuinely removed physical rows while rebuilding only the
        // compact metadata. Newly added draws may use only already completed
        // free slots; they cannot borrow these retiring GPU addresses.
        let mut retired = Vec::new();
        for (index, identity) in next.identities.iter_mut().enumerate() {
            if identity.is_some() && !live_slots[index] {
                *identity = None;
                retired.push(index);
            }
        }
        next.quarantine(retired);

        let mut mapping = Vec::with_capacity(wanted.len());
        let first_use = next.submission_epoch.saturating_add(1);
        for (id, old_slot) in wanted {
            let slot = old_slot.unwrap_or_else(|| {
                next.free.pop().unwrap_or_else(|| {
                    let slot = next.identities.len();
                    next.identities.push(None);
                    next.slot_first_use_epoch.push(first_use);
                    slot
                })
            });
            if old_slot.is_none() {
                next.slot_first_use_epoch[slot] = first_use;
            }
            next.identities[slot] = Some(id);
            let replaced = next.occupied.insert(id, slot);
            debug_assert!(replaced.is_none(), "draw occurrences must be unique");
            mapping.push(
                u32::try_from(slot).map_err(|_| anyhow!("GPUI 3D draw slot index exceeds u32"))?,
            );
        }
        Ok((next, mapping))
    }
}

/// Transactional structural GPU slot plan. Only changed Sections are hashed
/// into/out of the resident slot registry; untouched identities retain their
/// exact physical addresses, even if their dense logical indices move.
pub(in crate::scene_view) struct StructuralSlotPlan {
    pub mapping: Vec<u32>,
    pub high_water: usize,
    retired: Vec<(SlotIdentity, usize)>,
    added: Vec<(SlotIdentity, usize, usize)>,
    free: Vec<usize>,
}

impl StructuralSlotPlan {
    pub(in crate::scene_view) fn removed_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.retired.iter().map(|(_, slot)| *slot)
    }

    pub(in crate::scene_view) fn updated_slots(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.added
            .iter()
            .map(|(_, slot, logical)| (*slot, *logical))
    }

    /// Small NodeId/physical-slot delta for the GPU portal visibility index.
    /// A Section insertion/removal changes only its own node mappings, so
    /// camera masks do not need an O(all Draws) index rebuild per stream event.
    pub(in crate::scene_view) fn retired_node_slots(
        &self,
    ) -> impl Iterator<Item = (NodeId, usize)> + '_ {
        self.retired
            .iter()
            .map(|(identity, slot)| (identity.base.node, *slot))
    }

    pub(in crate::scene_view) fn added_node_slots(
        &self,
    ) -> impl Iterator<Item = (NodeId, usize)> + '_ {
        self.added
            .iter()
            .map(|(identity, slot, _)| (identity.base.node, *slot))
    }

    /// Called only after the GPU mapping and bounds writes have succeeded.
    pub(in crate::scene_view) fn commit(self, slots: &mut StableDrawSlots) {
        // Keep identities that merely changed logical index in their
        // original physical location; quarantine only genuinely unused rows.
        let retired = self
            .retired
            .iter()
            .map(|(_, slot)| *slot)
            .collect::<Vec<_>>();
        let old_identities = self
            .retired
            .iter()
            .map(|(identity, slot)| (*slot, *identity))
            .collect::<HashMap<_, _>>();
        for (identity, slot) in self.retired {
            debug_assert_eq!(slots.occupied.remove(&identity), Some(slot));
            slots.identities[slot] = None;
        }
        slots.identities.resize(self.high_water, None);
        slots
            .slot_first_use_epoch
            .resize(self.high_water, slots.submission_epoch.saturating_add(1));
        for (identity, slot, _) in self.added {
            debug_assert!(slots.identities[slot].is_none());
            if old_identities.get(&slot) != Some(&identity) {
                slots.slot_first_use_epoch[slot] = slots.submission_epoch.saturating_add(1);
            }
            slots.identities[slot] = Some(identity);
            debug_assert!(slots.occupied.insert(identity, slot).is_none());
        }
        let genuinely_removed = retired
            .into_iter()
            .filter(|&slot| slots.identities[slot].is_none())
            .collect::<Vec<_>>();
        slots.quarantine(genuinely_removed);
        slots.free = self.free;
    }
}

impl StableDrawSlots {
    /// Plan ordered old/new Section splices while copying only the compact
    /// logical u32 mapping for unaffected ranges. No O(all meshes) identity
    /// lookup, HashMap clone or physical Draw/Instance relocation is needed.
    ///
    /// Malformed or overlapping edits return None, allowing the established
    /// full transactional planner to handle mixed or reordered layouts.
    #[cfg(test)]
    pub(in crate::scene_view) fn plan_structural(
        &self,
        draws: &[PreparedDraw],
        old_mapping: &[u32],
        delta: &crate::prepare::StructuralDrawDelta,
    ) -> gpui::Result<Option<StructuralSlotPlan>> {
        self.plan_structural_reusing(draws, old_mapping, delta, &mut Vec::new())
    }

    /// Reuse the *previously committed* mapping's allocation as scratch after
    /// the last successful upload. A dense GPU logical indirection table still
    /// needs contiguous words, but we no longer allocate another 100K+ entry
    /// Vec for every Section splice. GPU commit remains transactional.
    pub(in crate::scene_view) fn plan_structural_reusing(
        &self,
        draws: &[PreparedDraw],
        old_mapping: &[u32],
        delta: &crate::prepare::StructuralDrawDelta,
        next_mapping: &mut Vec<u32>,
    ) -> gpui::Result<Option<StructuralSlotPlan>> {
        if delta.previous_count != old_mapping.len() || delta.edits.is_empty() {
            return Ok(None);
        }
        next_mapping.clear();
        next_mapping.reserve(draws.len());
        let mut retired = Vec::<(SlotIdentity, usize)>::new();
        let mut additions = Vec::<(SlotIdentity, usize)>::new();
        let mut occurrences = HashMap::<BaseIdentity, u32>::new();
        let mut old_cursor = 0usize;
        let mut new_cursor = 0usize;
        for edit in &delta.edits {
            if edit.old.start < old_cursor
                || edit.new.start < new_cursor
                || edit.old.end > old_mapping.len()
                || edit.new.end > draws.len()
                || edit.old.start > edit.old.end
                || edit.new.start > edit.new.end
                || edit.old.start - old_cursor != edit.new.start - new_cursor
            {
                return Ok(None);
            }
            next_mapping.extend_from_slice(&old_mapping[old_cursor..edit.old.start]);
            for &physical in &old_mapping[edit.old.clone()] {
                let slot = physical as usize;
                let Some(identity) = self.identities.get(slot).copied().flatten() else {
                    return Ok(None);
                };
                retired.push((identity, slot));
            }
            for logical in edit.new.clone() {
                let base = BaseIdentity::of(&draws[logical]);
                let occurrence = occurrences.entry(base).or_default();
                let identity = SlotIdentity {
                    base,
                    occurrence: *occurrence,
                };
                *occurrence = occurrence.checked_add(1).ok_or_else(|| {
                    anyhow!("GPUI 3D changed Section duplicate draw occurrence overflow")
                })?;
                additions.push((identity, logical));
                next_mapping.push(0); // Filled only after all retired slots are known.
            }
            old_cursor = edit.old.end;
            new_cursor = edit.new.end;
        }
        if old_mapping.len() - old_cursor != draws.len() - new_cursor {
            return Ok(None);
        }
        next_mapping.extend_from_slice(&old_mapping[old_cursor..]);
        if next_mapping.len() != draws.len() {
            return Ok(None);
        }

        // Recycle only retired Section slots. An identity that survives its
        // own replacement keeps the same slot (including duplicate parts).
        let retired_lookup = retired.iter().copied().collect::<HashMap<_, _>>();
        if retired_lookup.len() != retired.len() {
            return Ok(None);
        }
        let mut seen = std::collections::HashSet::with_capacity(additions.len());
        for &(identity, _) in &additions {
            if !seen.insert(identity) {
                return Ok(None);
            }
            if retired_lookup.contains_key(&identity) {
                // The identical draw survives at its existing address.
            } else if self.occupied.contains_key(&identity) {
                // An allegedly inserted identity belongs to an untouched
                // Section; the splice description was incomplete.
                return Ok(None);
            }
        }
        // Retired rows not retained by an identical draw are quarantined
        // on commit; do not put them into this transaction's free-list.
        let mut free = self.free.clone();
        let mut high_water = self.identities.len();
        let mut added = Vec::with_capacity(additions.len());
        for (identity, logical) in additions {
            let slot = if let Some(&slot) = retired_lookup.get(&identity) {
                slot
            } else if let Some(slot) = free.pop() {
                slot
            } else {
                let slot = high_water;
                high_water = high_water
                    .checked_add(1)
                    .ok_or_else(|| anyhow!("GPU physical Draw Slot overflow"))?;
                slot
            };
            next_mapping[logical] = u32::try_from(slot)
                .map_err(|_| anyhow!("GPU physical Draw Slot exceeds u32 index"))?;
            added.push((identity, slot, logical));
        }
        Ok(Some(StructuralSlotPlan {
            mapping: std::mem::take(next_mapping),
            high_water,
            retired,
            added,
            free,
        }))
    }
}

fn retain_physical_key_prefix<K: Clone>(previous: &[K], high_water: usize, next: &mut Vec<K>) {
    next.clear();
    next.extend_from_slice(&previous[..previous.len().min(high_water)]);
}

impl SceneResources {
    /// Encode only the exact physical Instance rows referenced by the last
    /// fixed-layout Section Delta. Unchanged GPU data is never visited or
    /// copied, and no CPU mirror is changed before GPU upload succeeds.
    pub(super) fn encode_resident_instance_delta(
        &self,
        mapping: &[u32],
        dirty: &[usize],
        previous: &[instance_cache::InstanceSlotKey],
        previous_bytes: &[u8],
        scratch: &mut Vec<u8>,
    ) -> gpui::Result<
        Vec<(
            usize,
            instance_cache::InstanceSlotKey,
            [u8; INSTANCE_STRIDE as usize],
        )>,
    > {
        const STRIDE: usize = INSTANCE_STRIDE as usize;
        if mapping.len() != self.prepared.draws.len()
            || previous_bytes.len() != previous.len() * STRIDE
        {
            return Err(
                anyhow!("GPUI 3D dirty Instance requires committed resident layout").into(),
            );
        }
        let mut patches = Vec::with_capacity(dirty.len());
        let mut seen = std::collections::HashSet::with_capacity(dirty.len());
        for &logical in dirty {
            if !seen.insert(logical) {
                continue;
            }
            let draw = self
                .prepared
                .draws
                .get(logical)
                .ok_or_else(|| anyhow!("dirty Instance logical index outside scene"))?;
            let physical = *mapping
                .get(logical)
                .ok_or_else(|| anyhow!("missing resident Instance slot"))?
                as usize;
            let key = self.instance_key(draw, true)?;
            if previous.get(physical) == Some(&key)
                && previous_bytes.len() >= (physical + 1) * STRIDE
            {
                continue;
            }
            // A structural insert can allocate beyond the previous
            // high-water mark; the new record must be encoded even if no
            // previous key/byte range exists for that physical slot.
            scratch.clear();
            instance_cache::encode_draw_instances(
                std::slice::from_ref(draw), std::slice::from_ref(&key), scratch,
            )?;
            let bytes: [u8; STRIDE] = scratch
                .get(..STRIDE)
                .ok_or_else(|| anyhow!("incomplete dirty Instance record"))?
                .try_into()
                .expect("a validated Instance record has the full stride");
            patches.push((physical, key, bytes));
        }
        Ok(patches)
    }

    /// Encode only GPU-visible instance rows whose stable physical identity
    /// changed; removing or inserting a section does not touch resident rows.
    pub(super) fn encode_stable_instances(
        &self,
        mapping: &[u32],
        high_water: usize,
        previous: &[instance_cache::InstanceSlotKey],
        previous_bytes: &[u8],
        next: &mut Vec<instance_cache::InstanceSlotKey>,
        output: &mut Vec<u8>,
        scratch: &mut Vec<u8>,
    ) -> gpui::Result<usize> {
        const STRIDE: usize = INSTANCE_STRIDE as usize;
        // Compacting the physical slot tail must also discard retired key
        // identities. Otherwise dirty byte ranges can extend beyond the
        // smaller encoded GPU instance table after streaming unloads.
        retain_physical_key_prefix(previous, high_water, next);
        if mapping.len() != self.prepared.draws.len() {
            return Err(anyhow!("GPUI 3D instance mapping length mismatch").into());
        }
        // Resolve exact physical record identities first. When none changed,
        // the last committed dense CPU snapshot can be moved after successful
        // GPU/BindGroup work instead of copied at all.
        let mut dirty = Vec::new();
        for (logical, &physical) in mapping.iter().enumerate() {
            let physical = physical as usize;
            if physical >= high_water {
                return Err(anyhow!("GPUI 3D instance slot outside physical table").into());
            }
            let draw = &self.prepared.draws[logical];
            let key = self.instance_key(draw, true)?;
            let start = physical * STRIDE;
            let end = start + STRIDE;
            if previous.get(physical) != Some(&key) || previous_bytes.get(start..end).is_none() {
                dirty.push((logical, physical));
            }
            if physical >= next.len() {
                next.resize(physical + 1, key);
            }
            next[physical] = key;
        }
        output.clear();
        if dirty.is_empty()
            && next == previous
            && previous_bytes.len() == high_water.max(1) * STRIDE
        {
            return Ok(0);
        }
        output.extend_from_slice(previous_bytes);
        output.resize(high_water.max(1) * STRIDE, 0);
        for &(logical, physical) in &dirty {
            let start = physical * STRIDE;
            let draw = &self.prepared.draws[logical];
            scratch.clear();
            instance_cache::encode_draw_instances(
                std::slice::from_ref(draw), std::slice::from_ref(&next[physical]), scratch,
            )?;
            output[start..start + STRIDE].copy_from_slice(scratch);
        }
        Ok(dirty.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Camera, Material, Mesh, Node, PreparedScene, Scene, Vec3};
    use std::sync::Arc;

    fn draws(count: usize) -> Vec<PreparedDraw> {
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let material = Arc::new(Material::new());
        for _ in 0..count {
            scene
                .insert(
                    None,
                    Node::new()
                        .with_mesh(mesh.clone())
                        .with_materials([material.clone()]),
                )
                .unwrap();
        }
        let camera =
            Camera::perspective(Vec3::new(0., 0., 20.), Vec3::ZERO, Vec3::Y, 1., 0.1, 200.);
        PreparedScene::new(&scene, camera, 1.).unwrap().draws
    }

    #[test]
    fn compacted_instance_table_discards_retired_physical_key_tail() {
        // Regression: 30,745 keys backed by only 29,173 encoded rows used
        // to produce an out-of-bounds 144-byte GPU upload slice.
        let previous: Vec<usize> = (0..30_745).collect();
        let mut next = Vec::new();
        retain_physical_key_prefix(&previous, 29_173, &mut next);
        assert_eq!(next.len(), 29_173);
        assert_eq!(next.last(), Some(&29_172));
        assert_eq!(next.len() * INSTANCE_STRIDE as usize, 4_200_912);
    }

    #[test]
    fn same_mesh_id_new_geometry_generation_must_use_new_physical_draw_slot() {
        let original = draws(1);
        let (mut slots, mapping) = StableDrawSlots::default().plan(&original).unwrap();
        let producer = gfx_core::SubmissionId::from_parts(40, 1);
        slots.draw_producer_submitted(Some(producer));
        let mut edited = original.clone();
        let prior_mesh = &original[0].mesh;
        edited[0].mesh = Arc::new(Mesh::cube().with_identity(
            prior_mesh.id(),
            prior_mesh.generation().checked_add(1).unwrap(),
        ));
        let (mut next, remapped) = slots.plan(&edited).unwrap();
        assert_ne!(mapping, remapped);
        assert_eq!(next.high_water(), 2);
        assert!(next.free.is_empty());
        assert_eq!(
            next.retired_by_submission[0].pending.as_slice(),
            &[producer]
        );
        next.submission_completed(producer);
        assert_eq!(next.free, vec![mapping[0] as usize]);
        assert_eq!(next.occupied.len(), 1);
    }

    #[test]
    fn draw_slot_retirement_prefers_actual_last_producer_over_gui_consumer() {
        let original = draws(32);
        let (mut slots, mapping) = StableDrawSlots::default().plan(&original).unwrap();
        let producer = gfx_core::SubmissionId::from_parts(20, 1);
        let consumer = gfx_core::SubmissionId::from_parts(21, 1);
        slots.draw_producer_submitted(Some(producer));
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        assert!(slots.retired_unbound.is_empty());
        assert_eq!(slots.retired_by_submission.len(), 1);
        assert_eq!(
            slots.retired_by_submission[0].pending.as_slice(),
            &[producer]
        );
        assert_eq!(
            slots.retired_by_submission[0].slots.as_ref(),
            &[mapping[0] as usize]
        );
        // Attaching a later GPUI Consumer does not change the actual
        // native DrawIndirect last-reader fence of this physical address.
        slots.submission_accepted(consumer);
        slots.submission_completed(consumer);
        assert!(slots.free.is_empty());
        assert!(slots.has_retired_slots());
        slots.submission_completed(producer);
        assert_eq!(slots.free, vec![mapping[0] as usize]);
        assert!(!slots.has_retired_slots());
    }

    #[test]
    fn overlapping_native_producer_readers_must_all_complete_before_slot_reuse() {
        let original = draws(8);
        let (mut slots, map) = StableDrawSlots::default().plan(&original).unwrap();
        let first = gfx_core::SubmissionId::from_parts(100, 1);
        let second = gfx_core::SubmissionId::from_parts(101, 1);
        slots.draw_producer_submitted(Some(first));
        slots.draw_producer_submitted(Some(second));
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        assert_eq!(slots.retired_by_submission[0].pending, vec![first, second]);
        slots.submission_completed(second);
        assert!(
            slots.free.is_empty(),
            "a faster second queue cannot release the first reader"
        );
        let (_, before) = slots.plan(&original).unwrap();
        assert_ne!(before[0], map[0]);
        slots.submission_completed(first);
        assert_eq!(slots.free, vec![map[0] as usize]);
        slots.submission_completed(first);
        assert_eq!(slots.free.len(), 1);
    }

    #[test]
    fn native_buffer_id_does_not_override_physical_slot_allocation_epoch() {
        let buffer = gfx_core::BufferId::from_parts(720, 1);
        let original = draws(2);
        let (mut slots, _) = StableDrawSlots::with_resident_buffers(&[(buffer, 80)])
            .plan(&original[..1])
            .unwrap();
        let old = gfx_core::SubmissionId::from_parts(721, 1);
        let recent = gfx_core::SubmissionId::from_parts(722, 1);
        slots.draw_producer_submitted(Some(old));
        let (mut slots, map) = slots.plan(&original).unwrap();
        slots.draw_producer_submitted(Some(recent));
        let (mut slots, _) = slots.plan(&original[..1]).unwrap();
        assert_eq!(slots.retired_by_submission.len(), 1);
        assert_eq!(slots.retired_by_submission[0].pending, vec![recent]);
        assert_eq!(
            slots.retired_by_submission[0]
                .gpu_dependency
                .pending()
                .len(),
            0
        );
        slots.submission_completed(recent);
        assert_eq!(slots.free, vec![map[1] as usize]);
        slots.submission_completed(old);
    }

    #[test]
    fn allocation_birth_does_not_inherit_older_inflight_native_readers() {
        let original = draws(2);
        let (mut slots, _) = StableDrawSlots::default().plan(&original[..1]).unwrap();
        let older = gfx_core::SubmissionId::from_parts(110, 1);
        let newer = gfx_core::SubmissionId::from_parts(111, 1);
        slots.draw_producer_submitted(Some(older));
        let (mut slots, mapping) = slots.plan(&original).unwrap();
        slots.draw_producer_submitted(Some(newer));
        let (mut slots, _) = slots.plan(&original[..1]).unwrap();
        assert_eq!(slots.retired_by_submission[0].pending, vec![newer]);
        slots.submission_completed(newer);
        assert_eq!(slots.free, vec![mapping[1] as usize]);
        assert_eq!(slots.in_flight_draws.len(), 1);
        slots.submission_completed(older);
    }

    #[test]
    fn unknown_native_work_requires_ordered_owner_fence_as_well_as_known_readers() {
        let original = draws(4);
        let (mut slots, _) = StableDrawSlots::default().plan(&original).unwrap();
        let reader = gfx_core::SubmissionId::from_parts(120, 1);
        let consumer = gfx_core::SubmissionId::from_parts(121, 1);
        slots.draw_producer_submitted(Some(reader));
        slots.draw_producer_submitted(None);
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        assert!(slots.retired_by_submission[0].needs_ordered_fallback);
        slots.submission_accepted(consumer);
        slots.submission_completed(reader);
        assert!(
            slots.free.is_empty(),
            "the unknown native reader is not completed"
        );
        slots.submission_completed(consumer);
        assert_eq!(slots.free, vec![0]);
    }

    #[test]
    fn graphics_owner_global_callback_cannot_clear_independent_reader_fence() {
        use gfx_core::{
            GpuAccess, GpuQueueId, GpuResourceSpan, GpuSubmissionAccess, GpuSubmissionRecord,
            GpuWorkStage,
        };
        let buffer = gfx_core::BufferId::from_parts(500, 1);
        let original = draws(3);
        let (mut slots, _) = StableDrawSlots::with_resident_buffers(&[(buffer, 80)])
            .plan(&original)
            .unwrap();
        let foreign = gfx_core::SubmissionId::from_parts(501, 1);
        slots
            .register_native_access(GpuSubmissionRecord::new(
                foreign,
                GpuQueueId {
                    family: 4,
                    index: 1,
                },
                GpuWorkStage::Compute,
                vec![GpuSubmissionAccess {
                    span: GpuResourceSpan::buffer(buffer, 0, 80).unwrap(),
                    access: GpuAccess::StorageReadWrite,
                }],
            ))
            .unwrap();
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        slots.gpu_work_completed(); // Simulate UI queue-only completion.
        assert!(slots.free.is_empty());
        assert!(slots.has_retired_slots());
        slots.submission_completed(foreign);
        assert_eq!(slots.free, vec![0]);
    }

    #[test]
    fn independent_compute_buffer_writer_pins_removed_physical_row() {
        use gfx_core::{
            GpuAccess, GpuQueueId, GpuResourceSpan, GpuSubmissionAccess, GpuSubmissionRecord,
            GpuWorkStage,
        };
        let buffer = gfx_core::BufferId::from_parts(321, 1);
        let foreign = gfx_core::BufferId::from_parts(322, 1);
        let mut slots = StableDrawSlots::with_resident_buffers(&[(buffer, 80)]);
        let original = draws(4);
        let (mut slots, _) = slots.plan(&original).unwrap();
        let async_queue = GpuQueueId {
            family: 7,
            index: 1,
        };
        let compute = gfx_core::SubmissionId::from_parts(170, 1);
        slots
            .register_native_access(GpuSubmissionRecord::new(
                compute,
                async_queue,
                GpuWorkStage::Compute,
                vec![GpuSubmissionAccess {
                    span: GpuResourceSpan::buffer(buffer, 0, 80).unwrap(),
                    access: GpuAccess::StorageReadWrite,
                }],
            ))
            .unwrap();
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        assert!(slots.free.is_empty());
        assert_eq!(slots.retired_by_submission.len(), 1);
        assert_eq!(
            slots.retired_by_submission[0]
                .gpu_dependency
                .pending()
                .len(),
            1
        );

        // An unrelated GUI consumer on the primary queue cannot authorize
        // recycling the physical row still owned by async Compute.
        let ui = gfx_core::SubmissionId::from_parts(171, 1);
        slots.submission_accepted(ui);
        slots.submission_completed(ui);
        assert!(slots.free.is_empty());
        slots.submission_completed(compute);
        assert_eq!(slots.free, vec![0]);

        // Matching index on a different BufferId must not create a hazard.
        let mut separate = StableDrawSlots::with_resident_buffers(&[(foreign, 80)]);
        let (mut separate, _) = separate.plan(&original).unwrap();
        separate
            .register_native_access(GpuSubmissionRecord::new(
                compute,
                async_queue,
                GpuWorkStage::Compute,
                vec![GpuSubmissionAccess {
                    span: GpuResourceSpan::buffer(buffer, 0, 80).unwrap(),
                    access: GpuAccess::StorageReadWrite,
                }],
            ))
            .unwrap();
        let (separate, _) = separate.plan(&original[1..]).unwrap();
        assert!(separate.retired_by_submission.is_empty());
        assert_eq!(separate.retired_unbound, vec![0]);
    }

    #[test]
    fn untracked_new_producer_does_not_reuse_stale_completed_reader_fence() {
        let original = draws(16);
        let (mut slots, _) = StableDrawSlots::default().plan(&original).unwrap();
        let old = gfx_core::SubmissionId::from_parts(29, 1);
        slots.draw_producer_submitted(Some(old));
        // Some backends do not export individual producer SubmissionIds.
        slots.draw_producer_submitted(None);
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        assert_eq!(slots.retired_by_submission.len(), 1);
        assert_eq!(slots.retired_by_submission[0].pending, vec![old]);
        assert!(slots.retired_by_submission[0].needs_ordered_fallback);
        slots.submission_completed(old);
        // Completing the tracked reader alone does not prove the untracked
        // producer has stopped using the retired physical address.
        assert!(slots.free.is_empty());
        assert!(slots.retired_by_submission[0].needs_ordered_fallback);
        let future_consumer = gfx_core::SubmissionId::from_parts(30, 1);
        slots.submission_accepted(future_consumer);
        assert!(slots.free.is_empty());
        slots.submission_completed(future_consumer);
        assert_eq!(slots.free, vec![0]);
    }

    #[test]
    fn different_native_fences_retire_only_their_own_physical_slots() {
        let original = draws(24);
        let (slots, _) = StableDrawSlots::default().plan(&original).unwrap();
        let (mut slots, _) = slots.plan(&original[1..]).unwrap();
        let first_fence = gfx_core::SubmissionId::from_parts(3, 1);
        let second_fence = gfx_core::SubmissionId::from_parts(4, 1);
        slots.submission_accepted(first_fence);
        assert!(slots.free.is_empty());
        assert!(slots.has_retired_slots());

        // Another Section is removed in the next owner frame, while the
        // first native GPU draw is still in flight.
        let (mut slots, _) = slots.plan(&original[2..]).unwrap();
        slots.submission_accepted(second_fence);
        assert_eq!(slots.retired_by_submission.len(), 2);
        assert!(slots.retired_unbound.is_empty());

        // Different graphics submissions may complete out of order.
        slots.submission_completed(second_fence);
        assert_eq!(slots.free, vec![1]);
        assert_eq!(slots.retired_by_submission.len(), 1);
        // The first removal's slot is still forbidden even though a later
        // producer finished.
        let (_updated, mapping) = slots.plan(&original).unwrap();
        assert!(!mapping.contains(&0));
        assert!(slots.has_retired_slots());

        slots.submission_completed(first_fence);
        assert!(slots.free.contains(&0));
        assert!(slots.free.contains(&1));
        assert!(!slots.has_retired_slots());
        // Duplicate completion notifications must not double-release slots.
        let free_count = slots.free.len();
        slots.submission_completed(first_fence);
        assert_eq!(slots.free.len(), free_count);
    }

    #[test]
    fn missing_native_submission_id_uses_only_full_gpu_completion_proof() {
        let original = draws(512);
        let (slots, mapping) = StableDrawSlots::default().plan(&original).unwrap();
        let (mut slots, remaining) = slots.plan(&original[..32]).unwrap();
        assert_eq!(remaining, mapping[..32]);
        assert!(slots.has_retired_slots());
        assert!(slots.free.is_empty());
        assert_eq!(slots.trim_unused_tail(), 512);
        // No fence handle is available on some backend fallbacks, so a new
        // Section must grow the table rather than alias an in-flight row.
        let (unfenced, slots_before) = slots.plan(&original[..33]).unwrap();
        assert_eq!(unfenced.high_water(), 513);
        assert_eq!(slots_before[32], 512);
        slots.gpu_work_completed(); // Explicit GPU Owner global completion.
        assert!(!slots.has_retired_slots());
        assert_eq!(slots.trim_unused_tail(), 32);
    }

    #[test]
    fn structural_splices_keep_survivor_slots_and_reuse_retired_storage() {
        let original = draws(96);
        let (mut resident, map) = StableDrawSlots::default().plan(&original).unwrap();
        // Delete a middle Section. All remaining physical addresses should
        // survive even though their compact logical indices have shifted.
        let mut removed = original.clone();
        removed.remove(19);
        let plan = resident
            .plan_structural(
                &removed,
                &map,
                &crate::prepare::StructuralDrawDelta {
                    previous_count: original.len(),
                    edits: vec![crate::prepare::StructuralDrawEdit {
                        old: 19..20,
                        new: 19..19,
                    }],
                },
            )
            .unwrap()
            .unwrap();
        let mapping = plan.mapping.clone();
        assert_eq!(mapping[..19], map[..19]);
        assert_eq!(mapping[19..], map[20..]);
        assert_eq!(plan.high_water, resident.high_water());
        plan.commit(&mut resident);
        assert!(resident.free.is_empty());
        assert_eq!(resident.retired_unbound, vec![19]);
        // Before GPU completion a new Section must NOT reuse this slot.
        let mut return_before_fence = removed.clone();
        return_before_fence.insert(31, original[19].clone());
        let (pending, pending_mapping) = resident.plan(&return_before_fence).unwrap();
        assert_eq!(pending.high_water(), 97);
        assert_ne!(pending_mapping[31], map[19]);
        // Match the exact accepted final GUI consumer, not an unrelated
        // submission or mere acceptance.
        let consumer = gfx_core::SubmissionId::from_parts(8, 1);
        let unrelated = gfx_core::SubmissionId::from_parts(9, 1);
        resident.submission_accepted(consumer);
        resident.submission_completed(unrelated);
        assert!(resident.free.is_empty());
        resident.submission_completed(consumer);
        assert_eq!(resident.free, vec![19]);

        // Once the owner reports the real fence completed, the retired
        // physical row is reused without relocating survivors.
        // Prepared draw order is not NodeId order: the final sorted draw
        // may refer to an earlier node rather than the newly created one.
        let extra = draws(97)
            .into_iter()
            .find(|candidate| !original.iter().any(|draw| draw.node == candidate.node))
            .expect("the 97th scene must contain a previously unseen node");
        let mut inserted = removed.clone();
        inserted.insert(31, extra);
        let plan = resident
            .plan_structural(
                &inserted,
                &mapping,
                &crate::prepare::StructuralDrawDelta {
                    previous_count: removed.len(),
                    edits: vec![crate::prepare::StructuralDrawEdit {
                        old: 31..31,
                        new: 31..32,
                    }],
                },
            )
            .unwrap()
            .unwrap();
        let next_mapping = plan.mapping.clone();
        assert_eq!(&next_mapping[..31], &mapping[..31]);
        assert_eq!(&next_mapping[32..], &mapping[31..]);
        assert_eq!(next_mapping[31], map[19]);
        plan.commit(&mut resident);
        assert_eq!(resident.high_water(), 96);
        assert!(resident.free.is_empty());
        for (draw, slot) in inserted.iter().zip(next_mapping) {
            assert!(resident.matches_resident_draw(slot, draw));
        }
    }

    #[test]
    fn structural_splices_can_move_one_identity_without_reassigning_its_slot() {
        let original = draws(40);
        let (mut resident, map) = StableDrawSlots::default().plan(&original).unwrap();
        let mut shifted = original.clone();
        let moved = shifted.remove(12);
        shifted.insert(0, moved);
        let delta = crate::prepare::StructuralDrawDelta {
            previous_count: original.len(),
            edits: vec![
                crate::prepare::StructuralDrawEdit {
                    old: 0..0,
                    new: 0..1,
                },
                crate::prepare::StructuralDrawEdit {
                    old: 12..13,
                    new: 13..13,
                },
            ],
        };
        let plan = resident
            .plan_structural(&shifted, &map, &delta)
            .unwrap()
            .unwrap();
        assert_eq!(plan.mapping[0], map[12]);
        assert_eq!(&plan.mapping[1..13], &map[..12]);
        assert_eq!(&plan.mapping[13..], &map[13..]);
        let next_map = plan.mapping.clone();
        plan.commit(&mut resident);
        assert!(resident.free.is_empty());
        for (draw, slot) in shifted.iter().zip(next_map) {
            assert!(resident.matches_resident_draw(slot, draw));
        }
    }

    #[test]
    fn structural_splices_reject_invalid_ranges_without_committing_slots() {
        let original = draws(32);
        let (resident, map) = StableDrawSlots::default().plan(&original).unwrap();
        let invalid = crate::prepare::StructuralDrawDelta {
            previous_count: original.len(),
            edits: vec![crate::prepare::StructuralDrawEdit {
                old: 15..16,
                new: 14..15,
            }],
        };
        assert!(
            resident
                .plan_structural(&original, &map, &invalid)
                .unwrap()
                .is_none()
        );
        assert_eq!(resident.occupied.len(), original.len());
    }

    #[test]
    fn stable_slots_survive_reordering_insertion_and_removal() {
        let original = draws(80);
        let (first, assigned) = StableDrawSlots::default().plan(&original).unwrap();
        assert_eq!(first.high_water(), 80);
        let mut changed = original.clone();
        changed.remove(15);
        changed.reverse();
        let (second, remapped) = first.plan(&changed).unwrap();
        assert_eq!(second.high_water(), 80);
        for (draw, &slot) in changed.iter().zip(&remapped) {
            let old_index = original
                .iter()
                .position(|old| old.node == draw.node)
                .unwrap();
            assert_eq!(
                slot, assigned[old_index],
                "existing draw must retain its physical slot"
            );
        }
        assert!(second.free.is_empty());
        assert_eq!(second.retired_unbound.len(), 1);
        let mut extended = changed.clone();
        extended.push(original[15].clone());
        let (unfenced, unsafe_mapping) = second.plan(&extended).unwrap();
        assert_eq!(unfenced.high_water(), 81);
        assert_ne!(unsafe_mapping.last(), Some(&assigned[15]));
        let mut completed = second;
        completed.gpu_work_completed();
        let (third, restored) = completed.plan(&extended).unwrap();
        assert_eq!(third.high_water(), 80, "completed slot must be reused");
        assert_eq!(restored.last(), Some(&assigned[15]));
    }

    #[test]
    fn indirect_mapping_recovers_exact_draw_and_instance_bytes_after_reorder() {
        let original = draws(48);
        let (first, map) = StableDrawSlots::default().plan(&original).unwrap();
        // Representative immutable GPU record bytes for two different strides.
        // No physical row is touched when an existing Section merely moves.
        for stride in [DRAW_PARAMS_STRIDE as usize, INSTANCE_STRIDE as usize] {
            let mut physical = vec![0u8; first.high_water() * stride];
            for (logical, &slot) in map.iter().enumerate() {
                physical[slot as usize * stride..(slot as usize + 1) * stride]
                    .fill(logical as u8 + 1);
            }
            let mut moved = original.clone();
            moved.remove(5);
            moved.rotate_left(11);
            let (second, new_map) = first.plan(&moved).unwrap();
            assert_eq!(second.high_water(), first.high_water());
            assert!(second.free.is_empty());
            assert_eq!(second.retired_unbound.len(), 1);
            for (logical, &slot) in new_map.iter().enumerate() {
                let original_index = original
                    .iter()
                    .position(|draw| draw.node == moved[logical].node)
                    .unwrap();
                assert_eq!(
                    &physical[slot as usize * stride..(slot as usize + 1) * stride],
                    &physical[map[original_index] as usize * stride
                        ..(map[original_index] as usize + 1) * stride],
                    "indirection must preserve every byte of a moved Section"
                );
            }
        }
    }

    #[test]
    fn structural_planner_reuses_large_mapping_allocation() {
        let original = draws(512);
        let (resident, mapping) = StableDrawSlots::default().plan(&original).unwrap();
        let mut next = original.clone();
        next.remove(200);
        let delta = crate::prepare::StructuralDrawDelta {
            previous_count: original.len(),
            edits: vec![crate::prepare::StructuralDrawEdit {
                old: 200..201,
                new: 200..200,
            }],
        };
        let mut scratch = Vec::with_capacity(4096);
        let plan = resident
            .plan_structural_reusing(&next, &mapping, &delta, &mut scratch)
            .unwrap()
            .unwrap();
        assert!(plan.mapping.capacity() >= 4096);
        assert!(scratch.is_empty());
        assert_eq!(plan.mapping[..200], mapping[..200]);
        assert_eq!(plan.mapping[200..], mapping[201..]);
    }

    #[test]
    fn bulk_unload_reclaims_only_trailing_free_slot_metadata() {
        let original = draws(1024);
        let (mut resident, old_map) = StableDrawSlots::default().plan(&original).unwrap();
        let survivors = original[..128].to_vec();
        let (next, mapping) = resident.plan(&survivors).unwrap();
        resident = next;
        assert_eq!(mapping, old_map[..128]);
        assert_eq!(resident.high_water(), 1024);
        assert_eq!(
            resident.trim_unused_tail(),
            1024,
            "pending GPU readers pin the tail"
        );
        assert!(resident.free.is_empty());
        assert_eq!(resident.occupied.len(), 128);
        resident.gpu_work_completed();
        assert_eq!(resident.trim_unused_tail(), 128);
        assert!(resident.free.is_empty());

        let added = original[..129].to_vec();
        let (restored, remap) = resident.plan(&added).unwrap();
        assert_eq!(remap[..128], mapping);
        assert_eq!(remap[128], 128);
        assert_eq!(restored.high_water(), 129);
    }

    #[test]
    fn middle_holes_survive_tail_compaction_without_relocation() {
        let original = draws(1024);
        let (mut resident, old_map) = StableDrawSlots::default().plan(&original).unwrap();
        let mut survivors = original[..300].to_vec();
        survivors.remove(21);
        let (next, mapping) = resident.plan(&survivors).unwrap();
        resident = next;
        assert_eq!(mapping[..21], old_map[..21]);
        assert_eq!(mapping[21..], old_map[22..300]);
        assert_eq!(resident.trim_unused_tail(), 1024);
        resident.gpu_work_completed();
        assert_eq!(resident.trim_unused_tail(), 300);
        assert_eq!(resident.free, vec![21]);
        assert!(resident.identities[21].is_none());
    }

    #[test]
    fn structural_bulk_tail_retirement_retains_first_physical_slots() {
        let original = draws(512);
        let (mut resident, old_map) = StableDrawSlots::default().plan(&original).unwrap();
        let survivors = original[..64].to_vec();
        let plan = resident
            .plan_structural(
                &survivors,
                &old_map,
                &crate::prepare::StructuralDrawDelta {
                    previous_count: 512,
                    edits: vec![crate::prepare::StructuralDrawEdit {
                        old: 64..512,
                        new: 64..64,
                    }],
                },
            )
            .unwrap()
            .unwrap();
        let mapping = plan.mapping.clone();
        plan.commit(&mut resident);
        assert_eq!(mapping, old_map[..64]);
        assert_eq!(resident.trim_unused_tail(), 512);
        resident.gpu_work_completed();
        assert_eq!(resident.trim_unused_tail(), 64);
        assert!(resident.free.is_empty());
    }

    #[test]
    fn duplicate_draw_identities_receive_distinct_physical_slots() {
        let mut draws = draws(1);
        draws.push(draws[0].clone());
        let (first, mapping) = StableDrawSlots::default().plan(&draws).unwrap();
        assert_eq!(mapping.len(), 2);
        assert_ne!(mapping[0], mapping[1]);
        let (_, second) = first.plan(&draws).unwrap();
        assert_eq!(mapping, second);
    }

    #[test]
    fn slot_replacement_reuses_storage_only_after_completed_fence() {
        let first_draws = draws(8);
        let (first, _) = StableDrawSlots::default().plan(&first_draws).unwrap();
        let other_draws = draws(8);
        let (mut next, mapping) = first.plan(&other_draws).unwrap();
        // Retiring an entire Section does not make its GPU addresses safe
        // for immediate reuse: a prior upload may still be in flight.
        assert_eq!(next.high_water(), 16);
        assert_eq!(mapping.len(), 8);
        assert!(next.free.is_empty());
        assert_eq!(next.retired_unbound.len(), 8);
        let owner = gfx_core::SubmissionId::from_parts(50, 1);
        next.submission_accepted(owner);
        assert!(next.free.is_empty());
        next.submission_completed(owner);
        assert_eq!(next.free.len(), 8);

        // A subsequent replacement can consume proven-completed rows
        // without growing the resident allocation again.
        let replacement = draws(8);
        let (recycled, recycled_mapping) = next.plan(&replacement).unwrap();
        assert_eq!(recycled.high_water(), 16);
        assert!(recycled_mapping.iter().all(|&slot| slot < 8));
    }
    #[test]
    fn physical_draw_encoder_avoids_intermediate_table_and_keeps_dirty_rows() {
        let original = draws(40);
        let (slots, first_map) = StableDrawSlots::default().plan(&original).unwrap();
        let mut cache = DrawRecordCache::default();
        let mut keys = Vec::new();
        let mut bytes = Vec::new();
        let mut scratch = Vec::new();
        let encoded = cache
            .encode_stable(
                &original,
                &first_map,
                slots.high_water(),
                &[],
                &[],
                &mut keys,
                &mut bytes,
                &mut scratch,
            )
            .unwrap();
        assert_eq!(encoded, 40);
        let mut baseline = Vec::new();
        let mut baseline_keys = Vec::new();
        DrawRecordCache::default()
            .encode(&original, &mut baseline, &mut baseline_keys)
            .unwrap();
        for (logical, &physical) in first_map.iter().enumerate() {
            let stride = DRAW_PARAMS_STRIDE as usize;
            assert_eq!(
                &bytes[physical as usize * stride..(physical as usize + 1) * stride],
                &baseline[logical * stride..(logical + 1) * stride]
            );
        }

        let mut reordered = original.clone();
        reordered.reverse();
        reordered.remove(11);
        let (next_slots, remap) = slots.plan(&reordered).unwrap();
        let mut next_keys = Vec::new();
        let mut next_bytes = Vec::new();
        let unchanged = cache
            .encode_stable(
                &reordered,
                &remap,
                next_slots.high_water(),
                &keys,
                &bytes,
                &mut next_keys,
                &mut next_bytes,
                &mut scratch,
            )
            .unwrap();
        assert_eq!(unchanged, 0);
        assert!(
            next_bytes.is_empty(),
            "logical reorder must not copy the physical table"
        );
        assert_eq!(next_keys, keys);

        // One immutable Arc snapshot changes while every other physical
        // DrawParams record and material identity remains resident.
        Arc::make_mut(&mut reordered[3].material).base_color = [0.3, 0.2, 0.7, 1.0];
        let (last_slots, last_map) = next_slots.plan(&reordered).unwrap();
        let dirty = cache
            .encode_stable(
                &reordered,
                &last_map,
                last_slots.high_water(),
                &keys,
                &bytes,
                &mut next_keys,
                &mut next_bytes,
                &mut scratch,
            )
            .unwrap();
        assert_eq!(
            dirty, 1,
            "only the modified material's slot should be rebuilt"
        );
        for &slot in &last_map {
            let stride = DRAW_PARAMS_STRIDE as usize;
            let start = slot as usize * stride;
            if slot != last_map[3] {
                assert_eq!(
                    &next_bytes[start..start + stride],
                    &bytes[start..start + stride],
                    "unchanged physical records are bit-for-bit reused"
                );
            } else {
                assert_ne!(
                    &next_bytes[start..start + stride],
                    &bytes[start..start + stride]
                );
            }
        }
    }

    #[test]
    fn structural_new_slot_emits_material_record_without_previous_gpu_snapshot() {
        let original = draws(32);
        let (slots, map) = StableDrawSlots::default().plan(&original).unwrap();
        let mut cache = DrawRecordCache::default();
        let mut keys = Vec::new();
        let mut bytes = Vec::new();
        let mut scratch = Vec::new();
        cache
            .encode_stable(
                &original,
                &map,
                slots.high_water(),
                &[],
                &[],
                &mut keys,
                &mut bytes,
                &mut scratch,
            )
            .unwrap();
        let mut next = original.clone();
        next.push(draws(33).pop().unwrap());
        let (_next_slots, next_map) = slots.plan(&next).unwrap();
        assert_eq!(next_map[32], 32);
        let patches = cache
            .encode_resident_delta(&next, &next_map, &[32], &keys, &bytes, &mut scratch)
            .unwrap();
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].0, 32);
        let canonical =
            crate::scene_view::gpu::encode_draw_records(std::slice::from_ref(&next[32])).unwrap();
        assert_eq!(patches[0].2.as_slice(), canonical.as_slice());
    }

    #[test]
    fn drawparam_delta_encodes_only_changed_physical_material_record() {
        let original = draws(40);
        let (slots, mapping) = StableDrawSlots::default().plan(&original).unwrap();
        let mut cache = DrawRecordCache::default();
        let mut keys = Vec::new();
        let mut baseline = Vec::new();
        let mut scratch = Vec::new();
        cache
            .encode_stable(
                &original,
                &mapping,
                slots.high_water(),
                &[],
                &[],
                &mut keys,
                &mut baseline,
                &mut scratch,
            )
            .unwrap();
        assert!(
            cache
                .encode_resident_delta(&original, &mapping, &[], &keys, &baseline, &mut scratch,)
                .unwrap()
                .is_empty()
        );
        let mut changed = original.clone();
        Arc::make_mut(&mut changed[8].material).base_color = [0.2, 0.4, 0.6, 1.0];
        let patches = cache
            .encode_resident_delta(&changed, &mapping, &[8], &keys, &baseline, &mut scratch)
            .unwrap();
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].0, mapping[8] as usize);
        assert_ne!(patches[0].1, keys[mapping[8] as usize]);
        let canonical =
            crate::scene_view::gpu::encode_draw_records(std::slice::from_ref(&changed[8])).unwrap();
        assert_eq!(patches[0].2.as_slice(), canonical.as_slice());
        let mut patched = baseline.clone();
        let start = patches[0].0 * DRAW_PARAMS_STRIDE as usize;
        patched[start..start + DRAW_PARAMS_STRIDE as usize].copy_from_slice(&patches[0].2);
        let mut next_keys = Vec::new();
        let mut full = Vec::new();
        DrawRecordCache::default()
            .encode_stable(
                &changed,
                &mapping,
                slots.high_water(),
                &[],
                &[],
                &mut next_keys,
                &mut full,
                &mut scratch,
            )
            .unwrap();
        assert_eq!(
            patched, full,
            "sparse GPU patch must match a forced full encode, not a no-op reuse"
        );
    }

    #[test]
    fn incremental_plan_keeps_exact_one_to_one_resident_slot_state() {
        let original = draws(128);
        let (mut slots, _) = StableDrawSlots::default().plan(&original).unwrap();
        for round in 0..7 {
            let mut changed = original.clone();
            let rotate = (round * 13) % changed.len();
            changed.rotate_left(rotate);
            changed.drain(5..(9 + round));
            changed.push(changed[0].clone());
            let (next, mapping) = slots.plan(&changed).unwrap();
            assert_eq!(next.occupied.len(), changed.len());
            assert_eq!(mapping.len(), changed.len());
            for (&slot, draw) in mapping.iter().zip(&changed) {
                let expected = BaseIdentity::of(draw);
                let resident = next.identities[slot as usize]
                    .expect("active physical slot must have identity");
                assert_eq!(resident.base, expected);
                assert_eq!(next.occupied.get(&resident), Some(&(slot as usize)));
            }
            for &hole in &next.free {
                assert!(next.identities[hole].is_none());
            }
            slots = next;
        }
    }
}
