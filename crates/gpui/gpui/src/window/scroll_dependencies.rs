//! Scroll dependencies use state versions, not per-getter executable probes.
//! StateVersion follows longbridge/gpui-fast fast/dependencies.rs (Apache-2.0;
//! Copyright 2022-2025 Zed Industries, Inc.; Copyright 2026 Longbridge).
use crate::{EntityId, Pixels, Point, Window, StateRead, StateReadStatus, StateReadValidation, StateMutationCursor, state_generation};
use smallvec::SmallVec;
pub(crate) use crate::StateVersion;
use std::{
    cell::{Ref, RefCell, RefMut},
    ops::{Deref, DerefMut},
};

/// Shared offset storage records actual changes at every mutable borrow,
/// including wheel, clamping, and uniform-list writes.
#[derive(Debug)]
pub(crate) struct ScrollOffset {
    value: RefCell<Point<Pixels>>,
    pub(crate) version: StateVersion,
}

impl Default for ScrollOffset {
    fn default() -> Self {
        Self {
            value: RefCell::default(),
            version: StateVersion::placement(),
        }
    }
}

impl ScrollOffset {
    pub(crate) fn borrow(&self) -> Ref<'_, Point<Pixels>> {
        self.value.borrow()
    }

    pub(crate) fn borrow_mut(&self) -> OffsetWrite<'_> {
        let value = self.value.borrow_mut();
        let before = *value;
        OffsetWrite { value, before, version: &self.version }
    }
}

pub(crate) struct OffsetWrite<'a> {
    value: RefMut<'a, Point<Pixels>>,
    before: Point<Pixels>,
    version: &'a StateVersion,
}

impl Deref for OffsetWrite<'_> {
    type Target = Point<Pixels>;
    fn deref(&self) -> &Self::Target { &self.value }
}

impl DerefMut for OffsetWrite<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.value }
}

impl Drop for OffsetWrite<'_> {
    fn drop(&mut self) {
        self.version.bump_if(*self.value != self.before);
    }
}

/// The existing native capture key, not a second capture owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MountedScrollBinding {
    Row(u64),
    View(u64),
}

#[derive(Clone)]
pub(crate) struct MountedScrollSource {
    listener_index: usize,
    owner: EntityId,
    read: StateRead,
    binding: Option<MountedScrollBinding>,
}

impl MountedScrollSource {
    fn new(listener_index: usize, owner: EntityId, version: &StateVersion) -> Self {
        Self { listener_index, owner, read: StateRead::new(version), binding: None }
    }

    pub(super) fn owner(&self) -> EntityId {
        self.owner
    }

    pub(super) fn binding(&self) -> Option<MountedScrollBinding> {
        self.binding
    }

    pub(super) fn changed_for(&self, owner: EntityId, version: &StateVersion) -> bool {
        self.owner == owner && self.read.belongs_to(version)
            && self.read.status() == StateReadStatus::Changed
    }

    pub(super) fn unchanged(&self) -> bool {
        self.read.status() == StateReadStatus::Unchanged
    }

    /// A boundary may move a wheel listener but must retain its exact
    /// mounted state identity and owning Entity.
    pub(super) fn matches_relocated(
        &self, previous: &Self, mouse: &super::RecordSplicePlan,
    ) -> bool {
        self.owner == previous.owner && self.read.id() == previous.read.id()
            && self.binding == previous.binding
            && previous.listener_index.checked_add(1)
                .and_then(|end| mouse.retained_range(previous.listener_index..end))
                .is_some_and(|range| range.start == self.listener_index)
    }

    pub(super) fn acknowledge(&mut self, version: &StateVersion) {
        debug_assert!(self.read.belongs_to(version));
        self.read = StateRead::new(version);
    }
}

/// Sparse index over the committed mounted sources, not a second source
/// registry. Small windows keep the existing allocation-free epoch path.
#[derive(Default)]
pub(super) struct MountedScrollRouting {
    index: Vec<(usize, usize)>,
    cursor: Option<StateMutationCursor>,
    dirty: SmallVec<[usize; 4]>,
    validation: StateReadValidation,
    exact_bindings: bool,
}

impl MountedScrollRouting {
    const SPARSE_THRESHOLD: usize = 16;

    pub(super) fn reset_frame(&mut self, source_count: usize) {
        self.index.clear();
        self.exact_bindings = false;
        self.cursor = None;
        self.dirty.clear();
        self.validation = Default::default();
        // Keep ordinary frame churn allocation-free, but release capacity
        // inherited from a much larger previous page.
        let target = source_count.max(Self::SPARSE_THRESHOLD);
        if self.index.capacity() > target.saturating_mul(4) {
            self.index.shrink_to(target);
        }
        if self.dirty.capacity() > target.saturating_mul(4) {
            self.dirty.shrink_to_fit();
        }
    }

    /// Certify the capture-to-source relation on an ordinary Frame commit.
    /// Partial publication preserves source ordinals and capture keys.
    pub(super) fn bind_frame(&mut self, frame: &mut super::Frame) {
        let sources = &mut frame.mounted_scroll_sources;
        self.reset_frame(sources.len());
        for source in sources.iter_mut() {
            // Replay carries native source records, but direct capture
            // admission must be established for this Frame again.
            source.binding = None;
        }
        let exact = frame.scroll_rows.bind_mounted_sources(self, sources)
            && frame.scroll_views.bind_mounted_sources(self, sources);
        self.exact_bindings = exact;
    }

    pub(super) fn exact_bindings(&self) -> bool {
        self.exact_bindings
    }

    /// Require both the native state identity and the actual capture
    /// snapshot. A listener registered after an intervening write cannot
    /// certify the earlier geometry. Ambiguous sources use normal discovery.
    pub(super) fn bind(
        &mut self, sources: &mut [MountedScrollSource], owner: EntityId,
        read: &StateRead, binding: MountedScrollBinding,
    ) -> bool {
        let mut found = None;
        let mut consider = |index: usize| {
            let source = &sources[index];
            if source.owner == owner && source.read.id() == read.id() {
                found.replace(index).is_none()
            } else {
                true
            }
        };
        let unique = if sources.len() < Self::SPARSE_THRESHOLD {
            (0..sources.len()).all(&mut consider)
        } else {
            if self.index.is_empty() {
                self.index.extend(sources.iter().enumerate()
                    .map(|(index, source)| (source.read.id(), index)));
                self.index.sort_unstable();
            }
            let start = self.index.partition_point(|&(identity, _)| identity < read.id());
            let end = self.index.partition_point(|&(identity, _)| identity <= read.id());
            self.index[start..end].iter().all(|&(_, index)| consider(index))
        };
        if !unique { return false; }
        let Some(source) = found.and_then(|index| sources.get_mut(index)) else { return false; };
        if &source.read != read || source.binding.is_some() { return false; }
        source.binding = Some(binding);
        true
    }

    /// Called only after the placement transaction accounts for every
    /// changed source and replaces its snapshot. The identity index remains
    /// valid and later mutations still appear after the prepared cursor.
    pub(super) fn acknowledge_all(&mut self) {
        self.dirty.clear();
        self.validation = Default::default();
    }

    pub(super) fn changed_indices(&mut self, sources: &[MountedScrollSource]) -> &[usize] {
        if sources.len() < Self::SPARSE_THRESHOLD {
            self.dirty.clear();
            let dirty = &mut self.dirty;
            self.validation.poll(
                sources.iter().enumerate().map(|(index, source)| (index, &source.read)),
                |index, _| dirty.push(index),
            );
            return &self.dirty;
        }

        if let Some(cursor) = self.cursor {
            let index = &self.index;
            let dirty = &mut self.dirty;
            if let Some(next) = cursor.visit_since(sources.len() / 2, |id| {
                let start = index.partition_point(|&(identity, _)| identity < id);
                let end = index.partition_point(|&(identity, _)| identity <= id);
                dirty.extend(index[start..end].iter().map(|&(_, source)| source));
            }) {
                self.cursor = Some(next);
                dirty.sort_unstable();
                dirty.dedup();
                dirty.retain(|source| !sources[*source].unchanged());
                return &self.dirty;
            }
        }

        // The first committed observation (or overflow) is authoritative.
        // Build the immutable identity-to-index table only on a new frame.
        if self.index.is_empty() {
            self.index.extend(sources.iter().enumerate().map(|(index, source)| (source.read.id(), index)));
            self.index.sort_unstable();
        }
        self.dirty.clear();
        self.dirty.extend(sources.iter().enumerate()
            .filter_map(|(index, source)| (!source.unchanged()).then_some(index)));
        self.cursor = Some(StateMutationCursor::current());
        &self.dirty
    }
}

/// Copy only the sources belonging to a replayed listener span. Indices
/// stay ordered and speculative frames never mutate the committed probes.
pub(crate) fn carry_scroll_sources(
    source: &[MountedScrollSource],
    target: &mut Vec<MountedScrollSource>,
    listeners: std::ops::Range<usize>,
    target_start: usize,
) {
    if source.is_empty() || listeners.is_empty() {
        return;
    }
    let start = source.partition_point(|entry| entry.listener_index < listeners.start);
    let end = source.partition_point(|entry| entry.listener_index < listeners.end);
    target.extend(source[start..end].iter().map(|entry| MountedScrollSource {
        listener_index: target_start + (entry.listener_index - listeners.start),
        owner: entry.owner,
        read: entry.read.clone(),
        binding: entry.binding,
    }));
}

impl Window {
    /// Read the pending mounted identities through the committed frame's
    /// existing mutation cursor, including any unacknowledged changes.
    pub(super) fn changed_mounted_scroll_sources(&self) -> SmallVec<[(usize, &MountedScrollSource); 4]> {
        let sources = &self.rendered_frame.mounted_scroll_sources;
        self.mounted_scroll_routing.borrow_mut().changed_indices(sources).iter()
            .map(|&index| (index, &sources[index])).collect()
    }

    /// Register immediately before the native wheel listener is appended.
    /// Its committed snapshot survives whole-view and deferred paint replay.
    pub(crate) fn watch_mounted_scroll(&mut self, owner: EntityId, version: &StateVersion) {
        self.next_frame.mounted_scroll_sources.push(MountedScrollSource::new(
            self.next_frame.mouse_listeners.len(), owner, version,
        ));
    }

    /// Scrolling is window-owned state, not a write to an application entity.
    /// Real model writes or user notifications still travel through App.
    pub(crate) fn invalidate_native_scroll(&mut self, owner: EntityId) {
        self.record_frame_request_reason(super::state::FrameRequestReason::Input);
        if self.invalidator.invalidate_scroll_views(std::iter::once(owner)) {
            self.schedule_dirty_frame();
        }
    }

    /// Poll mounted sources and actual Render reads at existing frame boundaries.
    /// No timer, new platform event, strong handle ownership or Notify effect.
    pub(crate) fn invalidate_scroll_reads(&mut self) {
        if !self.invalidator.not_drawing() {
            return;
        }
        let generation = state_generation();
        if self.checked_scroll_generation == Some(generation) {
            return;
        }
        self.checked_scroll_generation = Some(generation);
        let mut scrolled = smallvec::SmallVec::<[EntityId; 4]>::new();
        {
            let sources = &self.rendered_frame.mounted_scroll_sources;
            let mut routing = self.mounted_scroll_routing.borrow_mut();
            for &index in routing.changed_indices(sources) {
                let source = &sources[index];
                if source.read.status() == StateReadStatus::Changed && !scrolled.contains(&source.owner) {
                    scrolled.push(source.owner);
                }
            }
        }
        self.invalidator.invalidate_scroll_views(scrolled);
        let mut changed = smallvec::SmallVec::<[EntityId; 4]>::new();
        if self.invalidator.changed_state_owners(&mut changed) {
            self.invalidator.set_dirty(true);
        } else {
            self.invalidator.invalidate_dependent_views(changed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppDependencies;

    #[test]
    fn reads_keep_earliest_version_and_do_not_own_state() {
        let state = StateVersion::default();
        let mut dependencies = AppDependencies::default();
        let scope = dependencies.begin_state_reads();
        state.read();
        state.bump();
        state.read();
        drop(scope);
        let sets = dependencies.into_sets();
        let reads = &sets[&None].states;
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].status(), StateReadStatus::Changed);
        drop(state);
        assert_eq!(reads[0].status(), StateReadStatus::Dead);
    }

    #[test]
    fn offset_only_bumps_on_change() {
        let state = ScrollOffset::default();
        let mut dependencies = AppDependencies::default();
        let scope = dependencies.begin_state_reads();
        state.version.read();
        *state.borrow_mut() = Point::default();
        drop(scope);
        let sets = dependencies.into_sets();
        let reads = &sets[&None].states;
        assert_eq!(reads[0].status(), StateReadStatus::Unchanged);
        state.borrow_mut().y = crate::px(10.);
        assert_eq!(reads[0].status(), StateReadStatus::Changed);
    }

    #[test]
    fn boundary_mounted_source_matches_identity_and_relocated_listener() {
        let state = StateVersion::placement();
        let other = StateVersion::placement();
        let owner = EntityId::from(1);
        let original = MountedScrollSource::new(4, owner, &state);
        let plan = super::super::RecordSplicePlan::new(6, 2, &[(1..2, 0..2)]).unwrap();
        assert!(MountedScrollSource::new(5, owner, &state).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(4, owner, &state).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(5, owner, &other).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(5, EntityId::from(2), &state).matches_relocated(&original, &plan));
        let retired = super::super::RecordSplicePlan::new(6, 0, &[(4..5, 0..0)]).unwrap();
        assert!(!MountedScrollSource::new(4, owner, &state).matches_relocated(&original, &retired));
    }

    #[test]
    fn sparse_mounted_routes_match_full_scan_through_acknowledgement_and_overflow() {
        let mut states: Vec<_> = (0..32).map(|_| Some(StateVersion::placement())).collect();
        let owner = EntityId::from(1);
        let mut sources: Vec<_> = states.iter().enumerate().map(|(index, state)| {
            MountedScrollSource::new(index, owner, state.as_ref().unwrap())
        }).collect();
        // One state can own multiple mounted listener routes.
        sources.push(MountedScrollSource::new(32, owner, states[7].as_ref().unwrap()));
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&sources).is_empty());
        states[7].as_ref().unwrap().bump();
        states[7].as_ref().unwrap().bump();
        states[12].as_ref().unwrap().bump();
        assert_eq!(routing.changed_indices(&sources), &[7, 12, 32]);
        assert_eq!(routing.changed_indices(&sources), &[7, 12, 32]);
        for index in [7, 12, 32] {
            let state = states[if index == 32 { 7 } else { index }].as_ref().unwrap();
            sources[index].acknowledge(state);
        }
        routing.acknowledge_all();
        assert!(routing.changed_indices(&sources).is_empty());
        drop(states[3].take());
        assert_eq!(routing.changed_indices(&sources), &[3]);
        for _ in 0..300 {
            states[15].as_ref().unwrap().bump();
        }
        let expected: Vec<_> = sources.iter().enumerate()
            .filter_map(|(index, source)| (!source.unchanged()).then_some(index)).collect();
        assert_eq!(routing.changed_indices(&sources), expected.as_slice());
        routing.reset_frame(sources.len());
        assert_eq!(routing.changed_indices(&sources), expected.as_slice());
    }

    #[test]
    fn mounted_capture_binding_requires_unique_owner_and_sample() {
        for count in [4, 64] {
            let states: Vec<_> = (0..count).map(|_| StateVersion::placement()).collect();
            let owner = EntityId::from(1);
            let other = EntityId::from(2);
            let mut sources: Vec<_> = states.iter().enumerate()
                .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
            let read = StateRead::new(&states[1]);
            let mut routing = MountedScrollRouting::default();
            assert!(!routing.bind(&mut sources, other, &read, MountedScrollBinding::Row(8)));
            assert!(routing.bind(&mut sources, owner, &read, MountedScrollBinding::Row(8)));
            assert_eq!(sources[1].binding(), Some(MountedScrollBinding::Row(8)));
            assert!(!routing.bind(&mut sources, owner, &read, MountedScrollBinding::View(9)));
            states[2].bump();
            assert!(!routing.bind(&mut sources, owner, &StateRead::new(&states[2]),
                MountedScrollBinding::View(10)));
            sources.push(MountedScrollSource::new(count, owner, &states[3]));
            routing.reset_frame(sources.len());
            assert!(!routing.bind(&mut sources, owner, &StateRead::new(&states[3]),
                MountedScrollBinding::Row(11)));

            let mut candidate = Vec::new();
            carry_scroll_sources(&sources, &mut candidate, 0..count + 1, 1);
            let plan = super::super::RecordSplicePlan::new(count + 1, 1, &[(0..0, 0..1)]).unwrap();
            assert!(candidate.iter().zip(&sources)
                .all(|(next, previous)| next.matches_relocated(previous, &plan)));
            candidate[1].binding = Some(MountedScrollBinding::View(8));
            assert!(!candidate[1].matches_relocated(&sources[1], &plan));
        }
    }

    #[test]
    fn sparse_mounted_routes_survive_listener_relocation_and_acknowledgement() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let sources: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&sources).is_empty());
        states[7].bump();
        assert_eq!(routing.changed_indices(&sources), &[7]);

        let mut candidate = Vec::new();
        carry_scroll_sources(&sources, &mut candidate, 0..64, 1);
        let plan = super::super::RecordSplicePlan::new(64, 1, &[(0..0, 0..1)]).unwrap();
        assert!(candidate.iter().zip(&sources)
            .all(|(next, previous)| next.matches_relocated(previous, &plan)));
        candidate[7].acknowledge(&states[7]);
        routing.acknowledge_all();

        states[41].bump();
        assert_eq!(routing.changed_indices(&candidate), &[41]);
        assert_eq!(routing.changed_indices(&candidate), &[41]);
    }

    #[test]
    fn mounted_scroll_sources_follow_replayed_listener_spans() {
        let state = StateVersion::default();
        let owner = EntityId::from(1);
        let source = vec![
            MountedScrollSource::new(2, owner, &state),
            MountedScrollSource::new(5, owner, &state),
            MountedScrollSource::new(9, owner, &state),
        ];
        let mut target = Vec::new();
        carry_scroll_sources(&source, &mut target, 3..9, 11);
        assert_eq!(target.len(), 1);
        assert_eq!(target[0].listener_index, 13);
        state.bump();
        assert_eq!(target[0].read.status(), StateReadStatus::Changed);
    }

    #[test]
    fn nested_scopes_restore_outer_capture() {
        let a = StateVersion::default();
        let b = StateVersion::default();
        let mut outer = AppDependencies::default();
        let outer_scope = outer.begin_state_reads();
        a.read();
        let mut inner = AppDependencies::default();
        let inner_scope = inner.begin_state_reads();
        b.read();
        drop(inner_scope);
        assert_eq!(inner.into_sets()[&None].states.len(), 1);
        b.read();
        drop(outer_scope);
        assert_eq!(outer.into_sets()[&None].states.len(), 2);
    }
}
