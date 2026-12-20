use crate::{GlobalElementId, ImageElementState};
use collections::{FxHashMap, FxHashSet};
use std::any::{Any, TypeId};

pub(super) type ElementStateKey = (GlobalElementId, TypeId);

#[derive(Default)]
pub(super) struct ElementStates {
    slots: FxHashMap<ElementStateKey, Slot>,
    generation: u64,
    accessed: usize,
    boundary: Option<BoundaryStates>,
    // Counts belong to native slots; a committed frame may carry
    // them through paired direct callbacks and retained replay.
    access_refs_valid: bool,
    committed_slots: usize,
    open_accesses: usize,
    bootstrap_accesses: Option<usize>,
    boundary_slots_validated: bool,
}

/// Only newly materialized states are held here. Never move a committed
/// non-Clone value into a speculative boundary callback.
#[derive(Default)]
struct BoundaryStates {
    fresh: FxHashMap<ElementStateKey, Box<dyn Any>>,
    conflict: bool,
}

/// Prepared under exclusive Window ownership. No callbacks or fallible
/// admission may run between preparation and final transfer.
pub(super) struct PreparedBoundaryStates {
    changes: BoundaryStateChanges,
    retired: Vec<Box<dyn Any>>,
}

enum BoundaryStateChanges {
    Full(Vec<ElementStateKey>),
    Delta(FxHashMap<ElementStateKey, usize>),
}

struct Slot {
    value: Option<Box<dyn Any>>,
    generation: u64,
    access_refs: usize,
}

impl ElementStates {
    pub(super) fn begin_frame(&mut self) {
        debug_assert!(self.boundary.is_none());
        if self.bootstrap_accesses.take().is_some() { self.access_refs_valid = false; }
        self.committed_slots = self.slots.len();
        self.open_accesses = 0;
        self.boundary_slots_validated = false;
        self.generation += 1;
        self.accessed = 0;
    }

    /// An empty committed log and empty slot store authenticate without
    /// a cold scan. The caller certifies the empty source log.
    pub(super) fn authenticate_empty(&mut self) {
        if self.slots.is_empty() {
            self.access_refs_valid = true;
            self.bootstrap_accesses = Some(0);
        }
    }

    pub(super) fn is_bootstrapping(&self) -> bool { self.bootstrap_accesses.is_some() }

    /// Initial direct stores counted their native references in place.
    /// Only a complete, unedited direct log can authenticate them.
    pub(super) fn finish_initial_accesses(&mut self, log_len: Option<usize>) -> Option<Vec<Box<dyn Any>>> {
        let count = self.bootstrap_accesses.take()?;
        if self.access_refs_valid && self.open_accesses == 0 && log_len == Some(count) {
            self.boundary_slots_validated = true;
            Some(Vec::new())
        } else {
            self.access_refs_valid = false;
            None
        }
    }

    pub(super) fn has_access_refs(&self) -> bool { self.access_refs_valid }

    pub(super) fn abandon_frame(&mut self) {
        self.bootstrap_accesses = None;
        self.access_refs_valid = false;
    }

    /// Adopt changed references after mixed replay and direct callbacks.
    /// Preserve ordinary liveness if a direct store was cancelled or
    /// otherwise unlogged: reject exact accounting and use the old sweep.
    /// The caller retains retired values through Frame publication.
    pub(super) fn finish_replayed_delta<'a>(
        &mut self, removed: impl Iterator<Item = &'a ElementStateKey>,
        inserted: impl Iterator<Item = &'a ElementStateKey>,
    ) -> Option<Vec<Box<dyn Any>>> {
        if !self.access_refs_valid || self.open_accesses != 0 || self.boundary.is_some()
            || self.bootstrap_accesses.is_some() { return None; }
        let changes = self.reference_changes(removed, inserted)?;
        let mut new_referenced = 0;
        for (key, &count) in &changes {
            let slot = self.slots.get(key)?;
            if slot.value.is_none() { return None; }
            if count == 0 && slot.generation == self.generation {
                // A direct store is live in the ordinary frame even if
                // its speculative log record was subsequently cancelled.
                return None;
            }
            if slot.access_refs == 0 && count != 0 { new_referenced += 1; }
        }
        if new_referenced != self.slots.len().checked_sub(self.committed_slots)? {
            // A newly stored slot without any surviving log occurrence
            // cannot be authenticated without changing liveness semantics.
            return None;
        }
        let mut retired = Vec::new();
        retired.try_reserve_exact(changes.values().filter(|&&count| count == 0).count()).ok()?;
        self.apply_reference_changes(changes, &mut retired);
        // Preserve the ordinary liveness sweep's bounded capacity policy
        // after large replay-only retirements, without trimming hot slots.
        if !retired.is_empty() { self.trim(16, false); }
        self.boundary_slots_validated = true;
        Some(retired)
    }

    pub(super) fn contains(&self, key: &ElementStateKey) -> bool {
        self.slots.contains_key(key)
            || self.boundary.as_ref().is_some_and(|boundary| boundary.fresh.contains_key(key))
    }

    pub(super) fn take(&mut self, key: &ElementStateKey) -> Option<Box<dyn Any>> {
        if let Some(boundary) = self.boundary.as_mut() {
            if self.slots.contains_key(key) {
                boundary.conflict = true;
                return None;
            }
            return boundary.fresh.remove(key);
        }
        self.boundary_slots_validated = false;
        if self.access_refs_valid { self.open_accesses += 1; }
        self.slots.get_mut(key).and_then(|slot| slot.value.take())
    }

    pub(super) fn store(&mut self, key: ElementStateKey, value: Box<dyn Any>) {
        if let Some(boundary) = self.boundary.as_mut() {
            if self.slots.contains_key(&key) {
                boundary.conflict = true;
            }
            boundary.fresh.insert(key, value);
            return;
        }
        self.boundary_slots_validated = false;
        if self.access_refs_valid {
            if let Some(open) = self.open_accesses.checked_sub(1) {
                self.open_accesses = open;
            } else {
                // Production direct access always pairs take and store.
                // Unpaired internal callers cannot certify the log.
                self.access_refs_valid = false;
            }
        }
        let slot = self.slots.entry(key).or_insert(Slot {
            value: None,
            generation: 0,
            access_refs: 0,
        });
        slot.value = Some(value);
        if self.access_refs_valid && let Some(count) = &mut self.bootstrap_accesses {
            // The existing slot lookup is also the first-frame counter.
            // No second traversal of the initial log is necessary.
            if let (Some(refs), Some(total)) = (slot.access_refs.checked_add(1), count.checked_add(1)) {
                slot.access_refs = refs;
                *count = total;
            } else {
                self.access_refs_valid = false;
            }
        }
        if slot.generation != self.generation {
            slot.generation = self.generation;
            self.accessed += 1;
        }
    }

    /// Begin an isolated fresh-state transaction. Existing states must be
    /// retained by their access records, not lent to an entering row.
    #[allow(dead_code)]
    pub(super) fn begin_boundary(&mut self) -> Option<()> {
        if self.boundary.is_some() { return None; }
        if !self.boundary_slots_validated {
            if self.slots.values().any(|slot| slot.value.is_none()) { return None; }
            self.boundary_slots_validated = true;
        }
        self.boundary = Some(BoundaryStates::default());
        Some(())
    }

    pub(super) fn boundary_is_untouched(&self) -> bool {
        self.boundary.as_ref().is_some_and(|boundary| !boundary.conflict && boundary.fresh.is_empty())
    }

    #[allow(dead_code)]
    pub(super) fn cancel_boundary(&mut self) {
        self.boundary = None;
    }

    /// Reserve every destination and validate the candidate access log
    /// before transferring ownership. Retire values into caller-owned
    /// storage so destructors cannot reenter before Frame publication.
    #[allow(dead_code)]
    pub(super) fn prepare_boundary<'a>(
        &mut self, accesses: impl Iterator<Item = &'a ElementStateKey>,
    ) -> Option<PreparedBoundaryStates> {
        let boundary = self.boundary.as_ref()?;
        if boundary.conflict { return None; }
        let mut live = FxHashSet::default();
        for key in accesses {
            if !self.slots.contains_key(key) && !boundary.fresh.contains_key(key) {
                return None;
            }
            live.insert(key);
        }
        let mut retired_keys = Vec::new();
        for key in self.slots.keys() {
            if !live.contains(key) { retired_keys.push(key.clone()); }
        }
        // All fresh values must have a native access record.
        if !boundary.fresh.keys().all(|key| live.contains(key)) { return None; }
        let fresh_count = boundary.fresh.len();
        self.slots.try_reserve(fresh_count).ok()?;
        let mut retired = Vec::new();
        retired.try_reserve_exact(retired_keys.len()).ok()?;
        Some(PreparedBoundaryStates { changes: BoundaryStateChanges::Full(retired_keys), retired })
    }

    /// A cold boundary authenticates the committed log once. Keep the
    /// ordinary frame's early-exit liveness path unchanged. A failed
    /// authentication never makes partially initialized counts observable.
    fn initialize_access_refs<'a>(
        &mut self, committed: impl Iterator<Item = &'a ElementStateKey>,
    ) -> Option<()> {
        if self.access_refs_valid { return Some(()); }
        for slot in self.slots.values_mut() {
            slot.access_refs = 0;
        }
        let mut referenced = 0;
        for key in committed {
            let slot = self.slots.get_mut(key)?;
            if slot.value.is_none() { return None; }
            if slot.access_refs == 0 { referenced += 1; }
            slot.access_refs = slot.access_refs.checked_add(1)?;
        }
        // Custom elements may leave unlogged state. Do not infer their
        // retirement from an incomplete access log.
        if referenced != self.slots.len() { return None; }
        self.access_refs_valid = true;
        Some(())
    }

    /// Only edited accesses and fresh values participate after cold
    /// authentication. Shared slots survive until their last reference
    /// retires. Candidate counts stay private until the publication lease.
    pub(super) fn prepare_boundary_delta<'a>(
        &mut self,
        committed: impl Iterator<Item = &'a ElementStateKey>,
        removed: impl Iterator<Item = &'a ElementStateKey>,
        inserted: impl Iterator<Item = &'a ElementStateKey>,
    ) -> Option<PreparedBoundaryStates> {
        if self.boundary.as_ref()?.conflict { return None; }
        self.initialize_access_refs(committed)?;
        let boundary = self.boundary.as_ref()?;
        let changes = self.reference_changes(removed, inserted)?;
        if !boundary.fresh.keys().all(|key| changes.get(key).is_some_and(|count| *count != 0)) { return None; }
        let retired_count = changes.values().filter(|&&count| count == 0).count();
        self.slots.try_reserve(boundary.fresh.len()).ok()?;
        let mut retired = Vec::new();
        retired.try_reserve_exact(retired_count).ok()?;
        Some(PreparedBoundaryStates { changes: BoundaryStateChanges::Delta(changes), retired })
    }

    fn reference_changes<'a>(
        &self, removed: impl Iterator<Item = &'a ElementStateKey>,
        inserted: impl Iterator<Item = &'a ElementStateKey>,
    ) -> Option<FxHashMap<ElementStateKey, usize>> {
        let mut changes = FxHashMap::<ElementStateKey, usize>::default();
        for key in removed {
            let current = changes.entry(key.clone()).or_insert_with(||
                self.slots.get(key).map_or(0, |slot| slot.access_refs));
            *current = current.checked_sub(1)?;
        }
        for key in inserted {
            if !self.slots.contains_key(key)
                && !self.boundary.as_ref().is_some_and(|boundary| boundary.fresh.contains_key(key))
            { return None; }
            let current = changes.entry(key.clone()).or_insert_with(||
                self.slots.get(key).map_or(0, |slot| slot.access_refs));
            *current = current.checked_add(1)?;
        }
        // A key can occur in both retired and entering streams. Its
        // native slot needs no publication when the final count is equal.
        changes.retain(|key, count| self.slots.get(key)
            .is_none_or(|slot| slot.access_refs != *count));
        Some(changes)
    }

    fn apply_reference_changes(&mut self, changes: FxHashMap<ElementStateKey, usize>, retired: &mut Vec<Box<dyn Any>>) {
        debug_assert!(self.access_refs_valid);
        for (key, count) in changes {
            if count == 0 {
                let slot = self.slots.remove(&key).expect("validated retired state");
                retired.extend(slot.value);
            } else {
                self.slots.get_mut(&key).expect("validated state").access_refs = count;
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn commit_boundary(&mut self, mut prepared: PreparedBoundaryStates) -> Vec<Box<dyn Any>> {
        let boundary = self.boundary.take().expect("validated boundary");
        debug_assert!(!boundary.conflict);
        for (key, value) in boundary.fresh {
            self.slots.insert(key, Slot {
                value: Some(value), generation: self.generation, access_refs: 0,
            });
        }
        match prepared.changes {
            BoundaryStateChanges::Full(keys) => {
                for key in keys {
                    if let Some(slot) = self.slots.remove(&key) {
                        prepared.retired.extend(slot.value);
                    }
                }
                self.access_refs_valid = false;
            }
            BoundaryStateChanges::Delta(changes) => {
                self.apply_reference_changes(changes, &mut prepared.retired);
            }
        }
        // A boundary does not advance the ordinary state generation.
        self.accessed = self.slots.len();
        self.boundary_slots_validated = true;
        prepared.retired
    }

    #[cfg(test)]
    fn adopt_boundary<'a>(&mut self, accesses: impl Iterator<Item = &'a ElementStateKey>) -> Option<Vec<Box<dyn Any>>> {
        let prepared = self.prepare_boundary(accesses)?;
        Some(self.commit_boundary(prepared))
    }

    /// Retained views and scroll rows keep their states live by replaying access ranges.
    /// A rejected frame skips this sweep, preserving both unvisited states and values
    /// returned by element callbacks before the abort.
    pub(super) fn finish_frame<'a>(
        &mut self,
        retained_accesses: impl Iterator<Item = &'a ElementStateKey>,
    ) {
        debug_assert!(self.boundary.is_none());
        self.bootstrap_accesses = None;
        self.access_refs_valid = false;
        if self.accessed == self.slots.len() {
            return;
        }
        for key in retained_accesses {
            if let Some(slot) = self.slots.get_mut(key)
                && slot.value.is_some()
                && slot.generation != self.generation
            {
                slot.generation = self.generation;
                self.accessed += 1;
                if self.accessed == self.slots.len() {
                    return;
                }
            }
        }
        self.slots
            .retain(|_, slot| slot.generation == self.generation && slot.value.is_some());
        self.trim(16, false);
    }

    pub(super) fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    pub(super) fn trim(&mut self, floor: usize, eager: bool) {
        let target = floor.max(self.slots.len());
        if eager || self.slots.capacity() > target.saturating_mul(4) {
            self.slots.shrink_to(target);
        }
    }

    pub(super) fn release_image_bitmaps(&mut self) {
        if self.boundary.is_some() { return; }
        for ((_, type_id), slot) in &mut self.slots {
            if *type_id == TypeId::of::<ImageElementState>()
                && let Some(state) = slot
                    .value
                    .as_deref_mut()
                    .and_then(|state| state.downcast_mut::<Option<ImageElementState>>())
                    .and_then(Option::as_mut)
            {
                state.current_image = None;
                state.current_frame = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_state_collision_does_not_move_committed_value() {
        let key = (GlobalElementId::default(), TypeId::of::<u32>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(key.clone(), Box::new(7_u32));
        states.finish_frame(std::iter::empty());
        states.begin_boundary().unwrap();
        assert!(states.take(&key).is_none());
        states.store(key.clone(), Box::new(99_u32));
        assert!(states.adopt_boundary([&key].into_iter()).is_none());
        states.cancel_boundary();
        assert_eq!(*states.take(&key).unwrap().downcast::<u32>().unwrap(), 7);
    }

    #[test]
    fn boundary_delta_counts_shared_owners_in_native_slots() {
        let shared = (GlobalElementId::default(), TypeId::of::<u64>());
        let fresh = (GlobalElementId::default(), TypeId::of::<u32>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(shared.clone(), Box::new(8_u64));
        states.finish_frame(std::iter::empty());
        states.begin_boundary().unwrap();
        states.store(fresh.clone(), Box::new(9_u32));
        let prepared = states.prepare_boundary_delta(
            [&shared, &shared].into_iter(), [&shared].into_iter(), [&fresh].into_iter(),
        ).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&shared].access_refs, 1);
        states.begin_boundary().unwrap();
        // A second transaction must not traverse the full committed log.
        let prepared = states.prepare_boundary_delta(
            std::iter::from_fn(|| -> Option<&ElementStateKey> { panic!("full log scanned") }),
            [&shared].into_iter(), std::iter::empty(),
        ).unwrap();
        let retired = states.commit_boundary(prepared);
        assert_eq!(retired.len(), 1);
        assert!(!states.slots.contains_key(&shared));
        assert!(states.slots.contains_key(&fresh));
        assert_eq!(states.slots[&fresh].access_refs, 1);
    }

    #[test]
    fn rejected_reference_authentication_and_delta_do_not_publish_counts() {
        let a = (GlobalElementId::default(), TypeId::of::<u32>());
        let b = (GlobalElementId::default(), TypeId::of::<u64>());
        let missing = (GlobalElementId::default(), TypeId::of::<String>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(a.clone(), Box::new(1_u32));
        states.store(b.clone(), Box::new(2_u64));
        states.finish_frame(std::iter::empty());
        states.begin_boundary().unwrap();
        assert!(states.prepare_boundary_delta([&a, &missing].into_iter(),
            std::iter::empty(), std::iter::empty()).is_none());
        assert!(!states.access_refs_valid);
        assert!(states.prepare_boundary_delta([&a].into_iter(),
            std::iter::empty(), std::iter::empty()).is_none());
        assert!(!states.access_refs_valid);
        assert!(states.prepare_boundary_delta([&a, &b].into_iter(),
            [&a, &a].into_iter(), std::iter::empty()).is_none());
        assert!(states.access_refs_valid);
        assert_eq!(states.slots[&a].access_refs, 1);
        let prepared = states.prepare_boundary_delta(
            std::iter::from_fn(|| -> Option<&ElementStateKey> { panic!("cold scan repeated") }),
            [&a].into_iter(), [&b].into_iter(),
        ).unwrap();
        drop(prepared);
        states.cancel_boundary();
        assert_eq!(states.slots[&a].access_refs, 1);
        assert_eq!(states.slots[&b].access_refs, 1);
        assert!(states.slots.contains_key(&a));
        states.begin_frame();
        let a_value = states.take(&a).unwrap();
        assert!(states.access_refs_valid);
        assert_eq!(states.open_accesses, 1);
        states.store(a.clone(), a_value);
        states.finish_frame([&a, &b, &b].into_iter());
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta([&a, &b, &b].into_iter(),
            [&b].into_iter(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&b].access_refs, 1);
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta(
            std::iter::from_fn(|| -> Option<&ElementStateKey> { panic!("cold scan repeated") }),
            [&b].into_iter(), [&b].into_iter(),
        ).unwrap();
        assert!(matches!(&prepared.changes, BoundaryStateChanges::Delta(changes) if changes.is_empty()));
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&b].access_refs, 1);
    }

    #[test]
    fn exact_replayed_frame_keeps_native_counts_without_liveness_scan() {
        let key = (GlobalElementId::default(), TypeId::of::<u64>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(key.clone(), Box::new(8_u64));
        states.finish_frame(std::iter::empty());
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta([&key, &key].into_iter(),
            std::iter::empty(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());

        states.begin_frame();
        assert!(states.finish_replayed_delta(std::iter::empty(), std::iter::empty()).unwrap().is_empty());
        assert_eq!(states.slots[&key].access_refs, 2);
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta(
            std::iter::from_fn(|| -> Option<&ElementStateKey> { panic!("replay lost authenticated counts") }),
            [&key].into_iter(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&key].access_refs, 1);

        states.begin_frame();
        states.abandon_frame();
        assert!(states.finish_replayed_delta(std::iter::empty(), std::iter::empty()).is_none());
    }

    #[test]
    fn replayed_frame_publishes_only_changed_native_references() {
        let kept = (GlobalElementId::default(), TypeId::of::<u64>());
        let gone = (GlobalElementId::default(), TypeId::of::<u32>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(kept.clone(), Box::new(8_u64));
        states.store(gone.clone(), Box::new(9_u32));
        states.finish_frame(std::iter::empty());
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta([&kept, &kept, &gone].into_iter(),
            std::iter::empty(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());

        states.begin_frame();
        assert!(states.finish_replayed_delta([&gone, &gone].into_iter(),
            std::iter::empty()).is_none());
        assert_eq!(states.slots[&gone].access_refs, 1);
        let retired = states.finish_replayed_delta([&gone, &kept].into_iter(),
            [&kept, &kept].into_iter()).unwrap();
        assert_eq!(retired.len(), 1);
        assert_eq!(states.slots[&kept].access_refs, 3);
        assert!(!states.slots.contains_key(&gone));
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta(
            std::iter::from_fn(|| -> Option<&ElementStateKey> { panic!("replay lost authenticated counts") }),
            [&kept].into_iter(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&kept].access_refs, 2);
    }

    #[test]
    fn initial_direct_counts_reject_edited_log_without_retiring_values() {
        let key = (GlobalElementId::default(), TypeId::of::<u32>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.authenticate_empty();
        assert!(states.take(&key).is_none());
        states.store(key.clone(), Box::new(7_u32));
        let value = states.take(&key).unwrap();
        states.store(key.clone(), value);
        assert_eq!(states.slots[&key].access_refs, 2);
        assert!(states.finish_initial_accesses(None).is_none());
        states.finish_frame(std::iter::empty());
        assert!(!states.access_refs_valid);
        assert!(states.slots.contains_key(&key));
        states.begin_boundary().unwrap();
        let prepared = states.prepare_boundary_delta([&key].into_iter(),
            std::iter::empty(), std::iter::empty()).unwrap();
        assert!(states.commit_boundary(prepared).is_empty());
        assert_eq!(states.slots[&key].access_refs, 1);
    }

    #[test]
    fn mixed_direct_state_refs_start_empty_and_preserve_ordinary_liveness() {
        let kept = (GlobalElementId::default(), TypeId::of::<u64>());
        let fresh = (GlobalElementId::default(), TypeId::of::<u32>());
        let cancelled = (GlobalElementId::default(), TypeId::of::<String>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.authenticate_empty();
        assert!(states.take(&kept).is_none());
        states.store(kept.clone(), Box::new(8_u64));
        assert!(states.finish_initial_accesses(Some(1)).unwrap().is_empty());
        assert_eq!(states.slots[&kept].access_refs, 1);

        states.begin_frame();
        let value = states.take(&kept).unwrap();
        states.store(kept.clone(), value);
        assert!(states.take(&fresh).is_none());
        states.store(fresh.clone(), Box::new(9_u32));
        assert!(states.finish_replayed_delta([&kept].into_iter(),
            [&kept, &kept, &fresh].into_iter()).unwrap().is_empty());
        assert_eq!(states.slots[&kept].access_refs, 2);
        assert_eq!(states.slots[&fresh].access_refs, 1);

        states.begin_frame();
        let value = states.take(&kept).unwrap();
        states.store(kept.clone(), value);
        // An existing directly accessed slot with all occurrences
        // cancelled remains live on the ordinary fallback path.
        assert!(states.finish_replayed_delta([&kept, &kept].into_iter(),
            std::iter::empty()).is_none());
        assert_eq!(states.slots[&kept].access_refs, 2);
        assert!(states.take(&cancelled).is_none());
        states.store(cancelled.clone(), Box::new(String::from("cancelled")));
        // A new unlogged slot also forces conservative fallback.
        assert!(states.finish_replayed_delta(std::iter::empty(), std::iter::empty()).is_none());
        states.finish_frame([&fresh].into_iter());
        assert!(!states.access_refs_valid);
        assert!(states.slots.contains_key(&kept));
        assert!(states.slots.contains_key(&cancelled));
    }

    #[test]
    fn boundary_adopts_new_states_and_defers_retirement() {
        use std::{cell::Cell, rc::Rc};
        struct Owner(Rc<Cell<usize>>);
        impl Drop for Owner {
            fn drop(&mut self) { self.0.set(self.0.get() + 1); }
        }
        let kept = (GlobalElementId::default(), TypeId::of::<u64>());
        let gone = (GlobalElementId::default(), TypeId::of::<Owner>());
        let fresh = (GlobalElementId::default(), TypeId::of::<u32>());
        let drops = Rc::new(Cell::new(0));
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(kept.clone(), Box::new(8_u64));
        states.store(gone.clone(), Box::new(Owner(drops.clone())));
        states.finish_frame(std::iter::empty());
        let before = states.slots[&kept].value.as_ref().unwrap().as_ref() as *const dyn Any;
        states.begin_boundary().unwrap();
        states.store(fresh.clone(), Box::new(9_u32));
        assert!(states.adopt_boundary([&kept].into_iter()).is_none());
        let retired = states.adopt_boundary([&kept, &fresh, &kept].into_iter()).unwrap();
        assert_eq!(drops.get(), 0);
        assert!(!states.slots.contains_key(&gone));
        let after = states.slots[&kept].value.as_ref().unwrap().as_ref() as *const dyn Any;
        assert!(std::ptr::addr_eq(before, after));
        drop(retired);
        assert_eq!(drops.get(), 1);
        assert_eq!(*states.take(&fresh).unwrap().downcast::<u32>().unwrap(), 9);
    }

    #[test]
    fn retains_shared_state_and_releases_unreferenced_state_on_commit() {
        let direct = (GlobalElementId::default(), TypeId::of::<u32>());
        let replayed = (GlobalElementId::default(), TypeId::of::<u64>());
        let gone = (GlobalElementId::default(), TypeId::of::<String>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(direct.clone(), Box::new(1_u32));
        states.store(replayed.clone(), Box::new(2_u64));
        states.store(gone.clone(), Box::new(String::from("old page")));
        let before = states.slots[&replayed].value.as_ref().unwrap().as_ref() as *const dyn Any;
        states.finish_frame(std::iter::empty());

        states.begin_frame();
        let direct_value = states.take(&direct).unwrap();
        states.store(direct.clone(), direct_value);
        states.finish_frame([&direct, &replayed, &replayed].into_iter());

        let after = states.slots[&replayed].value.as_ref().unwrap().as_ref() as *const dyn Any;
        assert!(std::ptr::addr_eq(before, after));
        assert!(!states.slots.contains_key(&gone));
    }

    #[test]
    fn abandoned_frame_preserves_unvisited_and_moved_values() {
        let visited = (GlobalElementId::default(), TypeId::of::<u32>());
        let unvisited = (GlobalElementId::default(), TypeId::of::<u64>());
        let mut states = ElementStates::default();
        states.begin_frame();
        states.store(visited.clone(), Box::new(1_u32));
        states.store(unvisited.clone(), Box::new(2_u64));
        states.finish_frame(std::iter::empty());

        states.begin_frame();
        let mut value = states.take(&visited).unwrap();
        *value.downcast_mut::<u32>().unwrap() = 3;
        states.store(visited.clone(), value);

        states.begin_frame();
        assert_eq!(
            *states.take(&visited).unwrap().downcast::<u32>().unwrap(),
            3
        );
        assert_eq!(
            *states.take(&unvisited).unwrap().downcast::<u64>().unwrap(),
            2
        );
    }
}
