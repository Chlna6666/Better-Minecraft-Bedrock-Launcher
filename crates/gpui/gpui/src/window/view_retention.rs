//! Whole-view retained replay.
//!
//! A view that was not notified, read nothing that changed, and inherits the same context can be
//! drawn again from the committed frame: its persistent Taffy nodes are claimed as they are, and
//! its prepaint and paint ranges are copied into the new frame. Nothing in the view's subtree is
//! built, measured, prepainted or painted again.
//!
//! This is the retention boundary the element-level proofs cannot provide. A view's contents are
//! derived by its own `Render`; when that did not have to run, no element inside it can have a
//! different answer than last frame, no matter how small the elements are.

use super::draw_reuse::{rebase_paint_range, rebase_prepaint_range};
use super::frame::{AccessSpan, RecordId, RecordPages, RecordSpan, StateAccessLog, StateBoundarySpan, MouseListenerStore, MouseSpan};
use super::*;
use crate::layout::{ClaimBlockMap, LayoutClaimBlocks, SpanRelocations};
use crate::{TextAccessContext, TextAccessRange, TextAccessSource};
use super::native_occurrences::OccurrenceSpan;
use super::frame::{HitboxStore, InputHandlerStore};

/// State values remain uniquely owned by the frame map. These blocks only
/// describe which access-log entries keep those values alive on publication.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StateAccessBlocks(smallvec::SmallVec<[Range<usize>; 1]>);

impl StateAccessBlocks {
    pub(crate) fn from_range(range: Range<usize>) -> Self {
        let mut result = Self::default();
        result.push(range);
        result
    }

    pub(crate) fn push(&mut self, range: Range<usize>) {
        if !range.is_empty() { self.0.push(range); }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Range<usize>> { self.0.iter() }

    pub(crate) fn resolve(&self, moves: &SpanRelocations) -> Self {
        let mut result = self.clone();
        result.resolve_in_place(moves);
        result
    }

    fn resolve_in_place(&mut self, moves: &SpanRelocations) {
        for span in &mut self.0 {
            *span = moves.resolve(span);
        }
    }

    fn normalize(&mut self) {
        if self.0.len() <= 1 { return; }
        self.0.sort_unstable_by_key(|span| span.start);
        let mut len = 0;
        for index in 0..self.0.len() {
            let span = self.0[index].clone();
            if len > 0 && self.0[len - 1].end >= span.start {
                self.0[len - 1].end = self.0[len - 1].end.max(span.end);
            } else {
                self.0[len] = span;
                len += 1;
            }
        }
        self.0.truncate(len);
    }

    pub(crate) fn covers(&self, child: &Self) -> bool {
        child.iter().all(|span| {
            let index = self.0.partition_point(|block| block.end <= span.start);
            self.0.get(index).is_some_and(|block| block.start <= span.start && block.end >= span.end)
        })
    }

    pub(crate) fn project(&self, map: &ClaimBlockMap, complete: bool) -> Option<Self> {
        let mut result = Self::default();
        for span in self.iter() {
            map.project_range(span, complete, |range| result.push(range))?;
        }
        Some(result)
    }

    fn between(&self, target: &Self) -> Option<ClaimBlockMap> {
        let mut map = ClaimBlockMap::default();
        let mut source = self.0.iter();
        let mut dest = target.0.iter();
        let (mut s, mut t) = (source.next(), dest.next());
        let (mut a, mut b) = (0, 0);
        while let (Some(old), Some(new)) = (s, t) {
            let len = (old.len() - a).min(new.len() - b);
            map.record(old.start + a..old.start + a + len, new.start + b);
            a += len; b += len;
            if a == old.len() { s = source.next(); a = 0; }
            if b == new.len() { t = dest.next(); b = 0; }
        }
        if s.is_some() || t.is_some() { return None; }
        map.sort_by_source();
        Some(map)
    }
}

/// A committed layout access owns logical occurrences, not absolute
/// StateAccessLog ranks. Builder relocations still use StateAccessBlocks
/// until the actual request-layout stream has been finalized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StoredStateAccessBlocks(smallvec::SmallVec<[AccessSpan; 1]>);

impl StoredStateAccessBlocks {
    fn capture(log: &StateAccessLog, blocks: &StateAccessBlocks) -> Option<Self> {
        let mut result = Self::default();
        for range in blocks.iter() {
            result.0.push(log.capture_span(range.clone())?);
        }
        Some(result)
    }

    fn resolve(&self, log: &StateAccessLog) -> Option<StateAccessBlocks> {
        let mut result = StateAccessBlocks::default();
        for &span in &self.0 {
            result.push(log.resolve_span(span)?);
        }
        Some(result)
    }

    /// Independent row edits must preserve request-layout occurrences.
    /// Check the splice proof and endpoint identities at its destination
    /// directly; do not allocate or rebuild an unchanged descriptor list.
    fn preserved_by(&self, old: &StateAccessLog, target: &StateAccessLog,
        plan: &RecordSplicePlan,
    ) -> Option<()> {
        for &span in &self.0 {
            let range = old.resolve_span(span)?;
            let range = plan.retained_range(range)?;
            if !target.span_matches(span, range) { return None; }
        }
        Some(())
    }
}

/// Identity and effective inherited values at RequestLayout, distinct from Prepaint.
pub(crate) struct ViewRebuild {
    pub(super) view: crate::AnyWeakView,
    pub(super) application_id: GlobalElementId,
    pub(super) parent_layout_key: Option<u64>,
    pub(super) layout: Rc<RetainedPaintContext>,
    pub(super) splice_supported: bool,
    pub(crate) passive: Option<Box<crate::PassiveView>>,
    pub(crate) column: Option<Box<crate::ViewColumn>>,
}

/// Everything needed to draw one view subtree again without building it.
#[derive(Clone)]
pub(crate) struct RetainedViewRecord<P = Range<PaintIndex>, F = Range<usize>, S = StateAccessBlocks, R = Range<PrepaintStateIndex>> {
    /// The view's committed layout root, still owned by the layered layout engine.
    pub(crate) layout_root: LayoutId,
    /// Every persistent node the subtree claimed, in claim order.
    pub(crate) layout_claims: LayoutClaimBlocks,
    pub(crate) prepaint_range: R,
    pub(crate) paint_range: P,
    pub(crate) bounds: Bounds<Pixels>,
    /// Unrounded device-space origin and extent. Rounded bounds alone cannot
    /// certify descendant placement during fractional layout animation.
    pub(crate) layout_geometry: [f32; 4],
    /// The inherited context the ranges were recorded under.
    pub(crate) context: Rc<RetainedPaintContext>,
    pub(crate) rebuild: Option<Rc<ViewRebuild>>,
    pub(crate) splice_safe: bool,
    /// Number of following descendant slots in prepaint order. Moving
    /// this subtree as a unit never changes the stored extent.
    pub(crate) descendant_count: usize,
    /// Descendant damage segments in paint order (the enclosing view's own segment follows).
    pub(crate) scene_segments: F,
    /// Only states taken during request layout. Prepaint and paint replay their own spans.
    pub(crate) layout_state_range: S,
}

/// Committed prepaint ranges carry native identities for all spliced streams.
#[derive(Clone, PartialEq)]
pub(crate) struct RetainedPrepaintRange {
    pub(super) side: Range<PrepaintStateIndex<(), (), (), ()>>,
    hitboxes: OccurrenceSpan,
    dispatch: OccurrenceSpan,
    states: StateBoundarySpan,
    text: TextAccessRange,
}

impl RetainedPrepaintRange {
    pub(super) fn capture(log: &StateAccessLog, hitboxes: &HitboxStore, dispatch: &DispatchTree, text: TextAccessContext<'_>, range: Range<PrepaintStateIndex>) -> Option<Self> {
        let states = StateBoundarySpan::capture(log,
            range.start.accessed_element_states_index..range.end.accessed_element_states_index)?;
        let text = text.capture(range.start.line_layout_index.clone()..range.end.line_layout_index.clone())?;
        let hitboxes = hitboxes.capture_span(range.start.hitboxes_index..range.end.hitboxes_index)?;
        let dispatch = dispatch.capture_span(range.start.dispatch_tree_index..range.end.dispatch_tree_index)?;
        Some(Self { side: range.start.with_states(()).with_text(()).with_input((), ())
            ..range.end.with_states(()).with_text(()).with_input((), ()), hitboxes, dispatch, states, text })
    }

    pub(super) fn state_span(&self, log: &StateAccessLog) -> Option<Range<usize>> {
        self.states.resolve(log)
    }

    pub(super) fn text_range(&self, text: TextAccessContext<'_>) -> Option<Range<LineLayoutIndex>> { text.resolve(self.text) }

    pub(super) fn hitbox_span(&self, store: &HitboxStore) -> Option<Range<usize>> {
        store.resolve_span(self.hitboxes)
    }

    pub(super) fn dispatch_span(&self, tree: &DispatchTree) -> Option<Range<usize>> {
        tree.resolve_span(self.dispatch)
    }

    /// Compare forward endpoints at coordinates certified by the splice
    /// planner. This does not certify interior ownership by itself.
    pub(super) fn matches_at(&self, log: &StateAccessLog, hitboxes: &HitboxStore,
        dispatch: &DispatchTree, text: TextAccessContext<'_>, range: &Range<PrepaintStateIndex>,
    ) -> bool {
        StateBoundarySpan::capture(log, range.start.accessed_element_states_index..range.end.accessed_element_states_index) == Some(self.states)
            && hitboxes.capture_span(range.start.hitboxes_index..range.end.hitboxes_index) == Some(self.hitboxes)
            && dispatch.capture_span(range.start.dispatch_tree_index..range.end.dispatch_tree_index) == Some(self.dispatch)
            && text.capture(range.start.line_layout_index.clone()..range.end.line_layout_index.clone()) == Some(self.text)
            && self.side.start == range.start.clone().with_states(()).with_text(()).with_input((), ())
            && self.side.end == range.end.clone().with_states(()).with_text(()).with_input((), ())
    }

    pub(super) fn resolve(&self, log: &StateAccessLog, hitboxes: &HitboxStore, dispatch: &DispatchTree, text: TextAccessContext<'_>) -> Option<Range<PrepaintStateIndex>> {
        let states = self.state_span(log)?;
        let text = self.text_range(text)?;
        let hitboxes = self.hitbox_span(hitboxes)?;
        let dispatch = self.dispatch_span(dispatch)?;
        Some(self.side.start.clone().with_states(states.start).with_text(text.start).with_input(hitboxes.start, dispatch.start)
            ..self.side.end.clone().with_states(states.end).with_text(text.end).with_input(hitboxes.end, dispatch.end))
    }
}

/// Stored root view records use relative Scene, state, mouse, IME and text
/// identities. Zero-sized side fields cannot store their absolute ranks.
#[derive(Clone, PartialEq)]
pub(crate) struct RetainedPaintRange {
    pub(super) side: Range<PaintIndex<(), (), (), (), ()>>,
    ime: OccurrenceSpan,
    text: TextAccessRange,
    scene: super::frame::FragmentSceneSpan,
    states: StateBoundarySpan,
    mouse: MouseSpan,
}

impl RetainedPaintRange {
    pub(super) fn capture(scene: &crate::scene::Scene, log: &StateAccessLog, mouse: &MouseListenerStore, ime: &InputHandlerStore<crate::PlatformInputHandler>, text: TextAccessContext<'_>, paint: Range<PaintIndex>) -> Option<Self> {
        let span = super::frame::FragmentSceneSpan::capture(
            scene, paint.start.scene_index..paint.end.scene_index,
        )?;
        let states = StateBoundarySpan::capture(log, paint.start.accessed_element_states_index..paint.end.accessed_element_states_index)?;
        let mouse = mouse.capture_span(paint.start.mouse_listeners_index..paint.end.mouse_listeners_index)?;
        let text = text.capture(paint.start.line_layout_index.clone()..paint.end.line_layout_index.clone())?;
        let ime = ime.capture_span(paint.start.input_handlers_index..paint.end.input_handlers_index)?;
        Some(Self::with_span(paint, span, states, mouse, ime, text))
    }

    fn with_span(paint: Range<PaintIndex>, scene: super::frame::FragmentSceneSpan, states: StateBoundarySpan, mouse: MouseSpan, ime: OccurrenceSpan, text: TextAccessRange) -> Self {
        Self { side: paint.start.with_coordinates((), (), ()).with_text(()).with_ime(())..paint.end.with_coordinates((), (), ()).with_text(()).with_ime(()), scene, states, mouse, ime, text }
    }

    pub(super) fn mouse_span(&self, store: &MouseListenerStore) -> Option<Range<usize>> {
        store.resolve_span(self.mouse)
    }

    pub(super) fn has_mouse_listeners(&self) -> bool { !self.mouse.is_empty() }

    pub(super) fn ime_span(&self, store: &InputHandlerStore<crate::PlatformInputHandler>) -> Option<Range<usize>> { store.resolve_span(self.ime) }

    pub(super) fn state_span(&self, log: &StateAccessLog) -> Option<Range<usize>> {
        self.states.resolve(log)
    }

    pub(super) fn scene_range(&self, scene: &crate::scene::Scene) -> Option<Range<usize>> {
        self.scene.resolve(scene)
    }

    /// The target ranks are already known. Compare their native
    /// descriptors without reverse-searching interleaved occurrences.
    pub(super) fn matches_at(&self, scene: &crate::scene::Scene, log: &StateAccessLog,
        mouse: &MouseListenerStore, ime: &InputHandlerStore<crate::PlatformInputHandler>,
        text: TextAccessContext<'_>, range: &Range<PaintIndex>,
    ) -> bool {
        let scene_range = range.start.scene_index..range.end.scene_index;
        let scene_matches = match &self.scene {
            super::frame::FragmentSceneSpan::Relative(_) =>
                super::frame::FragmentSceneSpan::capture(scene, scene_range).as_ref() == Some(&self.scene),
            #[cfg(test)]
            super::frame::FragmentSceneSpan::Fixture(saved) => *saved == scene_range,
        };
        scene_matches
            && StateBoundarySpan::capture(log, range.start.accessed_element_states_index..range.end.accessed_element_states_index) == Some(self.states)
            && mouse.capture_span(range.start.mouse_listeners_index..range.end.mouse_listeners_index) == Some(self.mouse)
            && ime.capture_span(range.start.input_handlers_index..range.end.input_handlers_index) == Some(self.ime)
            && text.capture(range.start.line_layout_index.clone()..range.end.line_layout_index.clone()) == Some(self.text)
            && self.side.start == range.start.clone().with_coordinates((), (), ()).with_text(()).with_ime(())
            && self.side.end == range.end.clone().with_coordinates((), (), ()).with_text(()).with_ime(())
    }

    pub(super) fn resolve(&self, scene: &crate::scene::Scene, log: &StateAccessLog, mouse: &MouseListenerStore, ime: &InputHandlerStore<crate::PlatformInputHandler>, text: TextAccessContext<'_>) -> Option<Range<PaintIndex>> {
        let range = self.scene_range(scene)?;
        let states = self.state_span(log)?;
        let mouse = self.mouse_span(mouse)?;
        let ime = self.ime_span(ime)?;
        let text = self.text_range(text)?;
        Some(self.side.start.clone().with_coordinates(range.start, states.start, mouse.start).with_text(text.start).with_ime(ime.start)
            ..self.side.end.clone().with_coordinates(range.end, states.end, mouse.end).with_text(text.end).with_ime(ime.end))
    }

    pub(super) fn text_range(&self, text: TextAccessContext<'_>) -> Option<Range<LineLayoutIndex>> { text.resolve(self.text) }

    fn project_scene(
        &self, target: &crate::scene::Scene, range: Range<usize>, retained: bool,
    ) -> Option<super::frame::FragmentSceneSpan> {
        #[cfg(test)]
        if matches!(&self.scene, super::frame::FragmentSceneSpan::Fixture(_)) {
            return Some(super::frame::FragmentSceneSpan::Fixture(range));
        }
        if retained && self.scene_range(target).as_ref() == Some(&range) {
            return Some(self.scene.clone());
        }
        super::frame::FragmentSceneSpan::capture(target, range)
    }

    pub(super) fn project(&self, target: &crate::scene::Scene, log: &StateAccessLog, mouse: &MouseListenerStore, ime: &InputHandlerStore<crate::PlatformInputHandler>, text: TextAccessContext<'_>, paint: Range<PaintIndex>) -> Option<Self> {
        let scene = self.project_scene(target, paint.start.scene_index..paint.end.scene_index, true)?;
        let states = self.states.project(log, paint.start.accessed_element_states_index..paint.end.accessed_element_states_index)?;
        let mouse = mouse.capture_span(paint.start.mouse_listeners_index..paint.end.mouse_listeners_index)?;
        let text = text.capture(paint.start.line_layout_index.clone()..paint.end.line_layout_index.clone())?;
        let ime = ime.capture_span(paint.start.input_handlers_index..paint.end.input_handlers_index)?;
        Some(Self::with_span(paint, scene, states, mouse, ime, text))
    }

    #[cfg(test)]
    fn fixture(paint: Range<PaintIndex>) -> Self {
        let scene = super::frame::FragmentSceneSpan::Fixture(paint.start.scene_index..paint.end.scene_index);
        let states = StateBoundarySpan::capture(&StateAccessLog::default(), 0..0).unwrap();
        let mouse = MouseListenerStore::default().capture_span(0..0).unwrap();
        let text = TextAccessContext::fixture().capture(paint.start.line_layout_index.clone()..paint.end.line_layout_index.clone()).unwrap();
        Self::with_span(paint, scene, states, mouse, OccurrenceSpan::EmptyAfter(None), text)
    }
}

pub(crate) type StoredViewRecord = RetainedViewRecord<RetainedPaintRange, RecordSpan, StoredStateAccessBlocks, RetainedPrepaintRange>;

impl<P, F, S, R> RetainedViewRecord<P, F, S, R> {
    fn map_coordinates<Q, G, A, B>(self, prepaint_range: B, paint_range: Q, scene_segments: G, layout_state_range: A) -> RetainedViewRecord<Q, G, A, B> {
        RetainedViewRecord {
            layout_root: self.layout_root, layout_claims: self.layout_claims,
            prepaint_range, paint_range, bounds: self.bounds,
            layout_geometry: self.layout_geometry,
            context: self.context, rebuild: self.rebuild, splice_safe: self.splice_safe,
            descendant_count: self.descendant_count, scene_segments,
            layout_state_range,
        }
    }

    pub(super) fn nested_span(&self, position: usize) -> Option<Range<usize>> {
        let start = position.checked_add(1)?;
        Some(start..start.checked_add(self.descendant_count)?)
    }

    fn own_scene_segment<'a>(
        &self,
        owner: EntityId,
        segments: &'a RecordPages<RetainedSceneSegment>,
        scene: &crate::scene::Scene,
        range: Range<usize>,
        descendant_end: usize,
    ) -> Option<&'a RetainedSceneSegment> {
        if range.is_empty() {
            return None;
        }
        segments.get(descendant_end)
            .filter(|segment| segment.entity_id == owner && segment.scene_range(scene).as_ref() == Some(&range))
    }
}

impl RetainedViewRecord<RetainedPaintRange, RecordSpan, StoredStateAccessBlocks, RetainedPrepaintRange> {
    pub(super) fn resolved(&self, frame: &Frame, text: TextAccessContext<'_>) -> Option<RetainedViewRecord> {
        // Resolve and clone the side endpoints only once. The source
        // relative descriptor is not needed in the transient replay plan.
        Some(RetainedViewRecord {
            layout_root: self.layout_root,
            layout_claims: self.layout_claims.clone(),
            prepaint_range: self.prepaint_range.resolve(&frame.accessed_element_states, &frame.hitboxes, &frame.dispatch_tree, text)?,
            paint_range: self.paint_range.resolve(frame.scene(), &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, text)?,
            bounds: self.bounds,
            layout_geometry: self.layout_geometry,
            context: self.context.clone(),
            rebuild: self.rebuild.clone(),
            splice_safe: self.splice_safe,
            descendant_count: self.descendant_count,
            scene_segments: self.scene_segments.resolve(&frame.retained_scene_segments)?,
            layout_state_range: self.layout_state_range.resolve(&frame.accessed_element_states)?,
        })
    }
}

/// Prepaint order is also record order. A reservation without a paint commit
/// remains a hole, and cannot be selected as a rebuild/replay source.
pub(crate) struct ViewRecordSlot {
    pub(crate) key: u64,
    pub(crate) owner: EntityId,
    pub(crate) record: Option<StoredViewRecord>,
}

/// Register only completed paint records. A duplicate identity remains
/// ambiguous until the next certified slot publication.
fn register_slot(lookup: &mut FxHashMap<u64, RecordId>, key: u64, identity: RecordId) {
    lookup.entry(key).and_modify(|slot| *slot = RecordId::AMBIGUOUS).or_insert(identity);
}

impl Frame {
    /// Placement changes only the splice eligibility bit. Reuse already
    /// certified scene coverage without invalidating coordinate proofs.
    pub(super) fn invalidate_view_splice_for_marker(&mut self, marker: usize) {
        let (scene, records) = self.scene_and_view_records_mut();
        records.visit_boundary_metadata_mut(
            |proof| proof.excludes_scene_marker(scene, marker),
            |slot| {
                if let Some(record) = &mut slot.record
                    && record.paint_range.scene_range(scene).is_none_or(|range| range.contains(&marker))
                {
                    record.splice_safe = false;
                }
            },
        );
    }

    /// Build once per committed topology. Repeated mounts have no unique patch target.
    pub(super) fn unique_view_position(&self, owner: EntityId) -> Option<usize> {
        let positions = self.view_positions.get_or_init(|| {
            let mut positions = FxHashMap::default();
            positions.reserve(self.view_retention_records.len());
            for (i, slot) in self.view_retention_records.iter().enumerate() {
                positions.entry(slot.owner).and_modify(|value| *value = usize::MAX).or_insert(i);
            }
            positions
        });
        positions.get(&owner).copied().filter(|i| *i != usize::MAX)
    }

    pub(super) fn view_record_position(&self, key: u64) -> Option<usize> {
        let (position, slot) = self.view_retention_records.resolve(*self.view_retentions.get(&key)?)?;
        (slot.key == key && slot.record.is_some()).then_some(position)
    }
}

/// Structural slot adoption is separate from the view's layout, paint,
/// dependencies and scene segment coordinates. The outer transaction must
/// certify those stores before consuming this candidate.
#[allow(dead_code)]
// These are native subtree aggregates, not a second ordering or owner
// index. Relative extents and cross-stream identities survive relocation.
// Uncertified domains cannot hide a malformed individual record.
#[derive(Clone)]
pub(in crate::window) struct StructuralRecordProof {
    extent: Option<usize>,
    owners: Option<(u64, u64)>,
    scene: Option<super::frame::FragmentSceneSpan>,
    fragments: Option<RecordSpan>,
}

impl StructuralRecordProof {
    fn empty() -> Self { Self { extent: Some(0), owners: None, scene: None, fragments: None } }

    fn include_owner(&mut self, owner: EntityId) {
        let id = owner.as_u64();
        self.owners = Some(self.owners.map_or((id, id), |(first, last)| (first.min(id), last.max(id))));
    }

    fn exclude_owners(&self, owners: &[u64]) -> bool {
        self.owners.is_none_or(|(first, last)| {
            let index = owners.partition_point(|&owner| owner < first);
            owners.get(index).is_none_or(|&owner| owner > last)
        })
    }

    fn slot_page(frame: &Frame, base: usize, slots: &[ViewRecordSlot]) -> Self {
        let mut result = Self::empty();
        let mut scene = None;
        let mut fragments = None;
        let mut scene_valid = true;
        let mut fragments_valid = true;
        for (offset, slot) in slots.iter().enumerate() {
            let Some(record) = &slot.record else { continue; };
            result.include_owner(slot.owner);
            result.extent = result.extent.and_then(|extent| {
                let end = offset.checked_add(1)?.checked_add(record.descendant_count)?;
                (base.checked_add(end)? <= frame.view_retention_records.len()).then_some(extent.max(end))
            });
            let source_scene = record.paint_range.scene_range(frame.scene());
            #[cfg(test)]
            if matches!(&record.paint_range.scene, super::frame::FragmentSceneSpan::Fixture(_)) {
                scene_valid = false;
            }
            match source_scene {
                Some(span) if span.start <= span.end && span.end <= frame.scene().len() =>
                    cover_optional(&mut scene, Some(span)),
                _ => scene_valid = false,
            }
            #[cfg(test)]
            if matches!(&record.scene_segments, RecordSpan::Fixture(_)) {
                fragments_valid = false;
            }
            match record.scene_segments.resolve(&frame.retained_scene_segments) {
                Some(mut span) => {
                    // Include a potential own fragment as well as all
                    // descendants; own-fragment classification cannot
                    // change under a skipped structural transaction.
                    if span.end < frame.retained_scene_segments.len() { span.end += 1; }
                    cover_optional(&mut fragments, Some(span));
                }
                None => fragments_valid = false,
            }
        }
        if scene_valid {
            result.scene = scene.and_then(|range| super::frame::FragmentSceneSpan::capture(frame.scene(), range));
        }
        if fragments_valid {
            result.fragments = fragments.and_then(|range| RecordSpan::capture(&frame.retained_scene_segments, range));
        }
        result
    }

    pub(in crate::window) fn fragment_page(frame: &Frame, _base: usize, segments: &[RetainedSceneSegment]) -> Self {
        let mut result = Self::empty();
        let mut scene = None;
        let mut valid = true;
        for segment in segments {
            result.include_owner(segment.entity_id);
            #[cfg(test)]
            if matches!(&segment.scene_span, super::frame::FragmentSceneSpan::Fixture(_)) {
                valid = false;
            }
            match segment.scene_range(frame.scene()) {
                Some(span) if span.start <= span.end && span.end <= frame.scene().len() =>
                    cover_optional(&mut scene, Some(span)),
                _ => valid = false,
            }
        }
        if valid {
            result.scene = scene.and_then(|range| super::frame::FragmentSceneSpan::capture(frame.scene(), range));
        }
        result
    }

    pub(in crate::window) fn merge(
        frame: &Frame, page: &Self, left: Option<&Self>, right: Option<&Self>,
        left_len: usize, page_len: usize,
    ) -> Self {
        let mut result = Self::empty();
        let mut scene = None;
        let mut fragments = None;
        let mut scene_valid = true;
        let mut fragments_valid = true;
        for (proof, offset) in [(left, 0), (Some(page), left_len), (right, left_len + page_len)] {
            let Some(proof) = proof else { continue; };
            if let Some((first, last)) = proof.owners {
                result.owners = Some(result.owners.map_or((first, last), |(a,b)| (a.min(first), b.max(last))));
                result.extent = result.extent.zip(proof.extent).and_then(|(extent, next)| {
                    Some(extent.max(offset.checked_add(next)?))
                });
                match proof.scene.as_ref().and_then(|span| span.resolve(frame.scene())) {
                    Some(span) => cover_optional(&mut scene, Some(span)),
                    None => scene_valid = false,
                }
                match proof.fragments.as_ref().and_then(|span| span.resolve(&frame.retained_scene_segments)) {
                    Some(span) => cover_optional(&mut fragments, Some(span)),
                    None => fragments_valid = false,
                }
            }
        }
        if scene_valid {
            result.scene = scene.and_then(|range| super::frame::FragmentSceneSpan::capture(frame.scene(), range));
        }
        if fragments_valid {
            result.fragments = fragments.and_then(|range| RecordSpan::capture(&frame.retained_scene_segments, range));
        }
        result
    }

    fn preserves_extent(&self, range: Range<usize>, plan: &RecordSplicePlan) -> bool {
        self.extent.and_then(|extent| range.start.checked_add(extent))
            .is_some_and(|end| plan.retained_range(range.start..range.end.max(end)).is_some())
    }

    pub(in crate::window) fn preserves_scene(
        &self, old: &Frame, target: &crate::scene::Scene, scene: &RecordSplicePlan,
    ) -> bool {
        if self.owners.is_none() { return true; }
        let Some(span) = &self.scene else { return false; };
        let Some(range) = span.resolve(old.scene()) else { return false; };
        scene.preserves_closed_coverage(range.clone(), false)
            && span.resolve(target).is_some_and(|mapped| Some(mapped) == scene.retained_span(range))
    }

    fn preserves_fragment_extent(
        &self, old: &Frame, fragments: &RecordSplicePlan,
        candidate: &super::frame::SegmentSplice<'_>,
        enclosing: &[(usize, Range<usize>, Bounds<ScaledPixels>)],
    ) -> bool {
        if self.owners.is_none() { return true; }
        let Some(range) = self.fragments.as_ref().and_then(|span| span.resolve(&old.retained_scene_segments)) else { return false; };
        let at = enclosing.partition_point(|(index, _, _)| *index < range.start);
        if enclosing.get(at).is_some_and(|(index, _, _)| *index <= range.end) { return false; }
        candidate.preserves_coverage(range, fragments)
    }
}

fn excludes_structural_ancestors(range: &Range<usize>, ancestors: &[(usize, Range<usize>)]) -> bool {
    let at = ancestors.partition_point(|(index, _)| *index < range.start);
    ancestors.get(at).is_none_or(|(index, _)| *index >= range.end)
}

impl Frame {
    /// Discover all recorded slots of the exact ancestor owners without
    /// building another Entity-to-Slot index. Min/max owner summaries
    /// prune unrelated native pages; interleaved IDs conservatively descend.
    pub(super) fn structural_ancestor_slots(&self, owners: &[EntityId]) -> Option<Vec<usize>> {
        let mut keys: Vec<_> = owners.iter().map(|owner| owner.as_u64()).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut result = Vec::new();
        self.view_retention_records.visit_structure_proven(false,
            |base, slots| StructuralRecordProof::slot_page(self, base, slots),
            |page, left, right, left_len, page_len| StructuralRecordProof::merge(self, page, left, right, left_len, page_len),
            |_, proof| proof.exclude_owners(&keys),
            |index, slot| {
                if slot.record.is_some() && keys.binary_search(&slot.owner.as_u64()).is_ok() {
                    result.push(index);
                }
                Some(())
            },
        )?;
        Some(result)
    }
}

pub(super) struct ViewSlotSplice<'a> {
    owners: super::frame::RecordOwnerSplice<'a, ViewRecordSlot>,
    nested: Vec<(usize, usize)>,
    lookup_changes: FxHashMap<u64, Option<RecordId>>,
    #[cfg(test)]
    projected_slots: usize,
    #[cfg(test)]
    highest_retained_projection: Option<usize>,
}

#[allow(dead_code)]
impl<'a> ViewSlotSplice<'a> {
    /// Each explicit ownership interval belongs to a retained ancestor's
    /// descendant span. A replacement subtree must be wholly contained in
    /// one edit, including its own slot and all descendant reservations.
    pub(super) fn prepare(
        old: &mut Frame,
        replacement: &Frame,
        plan: &'a RecordSplicePlan,
        ancestor_edits: &[(usize, Range<usize>)],
    ) -> Option<Self> {
        let owners = super::frame::RecordOwnerSplice::prepare(
            plan, &mut old.view_retention_records, &replacement.view_retention_records,
        )?;
        for (index, (slot, _)) in ancestor_edits.iter().enumerate() {
            if index > 0 && ancestor_edits[index - 1].0 >= *slot {
                return None;
            }
            old.view_retention_records.get(*slot)?.record.as_ref()?;
            plan.retained_range(*slot..slot.checked_add(1)?)?;
        }

        let mut nested = Vec::new();
        let mut lookup_changes = FxHashMap::default();
        // Membership changes affect a key even if its final index does
        // not move. Holes never own a lookup entry.
        for range in plan.edited_ranges(false) {
            for slot in old.view_retention_records.range(range) {
                if slot.record.is_some() {
                    lookup_changes.insert(slot.key, None);
                }
            }
        }
        #[cfg(test)]
        let (mut projected_slots, mut highest_retained_projection) = (0usize, None::<usize>);
        for cut in owners.relocated_ranges(0..old.view_retention_records.len()) {
            for slot in old.view_retention_records.range(cut.clone()) {
                if slot.record.is_some()
                    && old.view_retentions.get(&slot.key).copied() != Some(RecordId::AMBIGUOUS)
                {
                    lookup_changes.entry(slot.key).or_insert(None);
                }
            }
        }
        let mut prepare_slot = |source_slot: usize, position: usize, slot: &ViewRecordSlot,
            slots: &RecordPages<ViewRecordSlot>, retained: bool| -> Option<()> {
            if let Some(record) = &slot.record {
                #[cfg(test)]
                {
                    projected_slots += 1;
                    if retained {
                        highest_retained_projection = Some(highest_retained_projection.map_or(source_slot, |rank| rank.max(source_slot)));
                    }
                }
                let Some(source_nested) = record.nested_span(source_slot) else {
                    return None;
                };
                if !slots.contains_range(&source_nested) {
                    return None;
                }
                let projected = if retained {
                    match ancestor_edits.binary_search_by_key(&source_slot, |(slot, _)| *slot) {
                        Ok(index) => plan.enclosing_edit_span(
                            source_nested.clone(), ancestor_edits[index].1.clone(),
                        ),
                        // Include the owning slot to resolve the zero-length
                        // leaf checkpoint at an adjacent insertion. An
                        // insertion inside a nonempty subtree still
                        // requires the explicit ancestor proof.
                        Err(_) => plan.retained_range(source_slot..source_nested.end)
                            .map(|subtree| subtree.start + 1..subtree.end),
                    }
                } else {
                    // Include the nonempty own slot so a leaf's empty
                    // descendant checkpoint cannot match a second edit.
                    plan.replacement_span(source_slot..source_nested.end)
                        .map(|subtree| subtree.start + 1..subtree.end)
                };
                let Some(projected) = projected else {
                    return None;
                };
                if projected.start != position + 1 || projected.end > plan.len() {
                    return None;
                }
                if projected.len() != record.descendant_count {
                    nested.try_reserve(1).ok()?;
                    nested.push((position, projected.len()));
                }
                if !retained {
                    lookup_changes.entry(slot.key).or_insert(None);
                }
            }

            Some(())
        };
        old.view_retention_records.visit_structure_proven(false,
            |base, slots| StructuralRecordProof::slot_page(old, base, slots),
            |page, left, right, left_len, page_len| StructuralRecordProof::merge(old, page, left, right, left_len, page_len),
            |range, proof| proof.preserves_extent(range.clone(), plan)
                && excludes_structural_ancestors(&range, ancestor_edits)
                && owners.preserves_identities(range),
            |index, slot| {
                if let Some(mapped) = plan.retained_range(index..index + 1) {
                    prepare_slot(index, mapped.start, slot, &old.view_retention_records, true)?;
                }
                Some(())
            },
        )?;
        for range in plan.edited_ranges(true).filter(|range| !range.is_empty()) {
            let target = plan.replacement_span(range.clone())?;
            for (offset, slot) in replacement.view_retention_records.range(range.clone()).enumerate() {
                prepare_slot(range.start + offset, target.start + offset, slot, &replacement.view_retention_records, false)?;
            }
        }

        // Unique old keys need only one indexed lookup. Recompute
        // ambiguous keys from the retained source only when their
        // membership changes; a mere coordinate shift preserves the sentinel.
        let mut ambiguous = false;
        for (key, target) in &mut lookup_changes {
            match old.view_retentions.get(key).copied() {
                Some(RecordId::AMBIGUOUS) => ambiguous = true,
                Some(identity) => {
                    let source = old.view_retention_records.position(identity)?;
                    let end = source.checked_add(1)?;
                    if let Some(mapped) = plan.retained_range(source..end) {
                        *target = Some(owners.destination_identity(&old.view_retention_records, mapped.start)?);
                    }
                }
                None => {}
            }
        }
        let mut position = 0;
        let mut valid = true;
        plan.visit_ranges(|source, range| {
            if !valid { return; }
            let (slots, retained) = match source {
                SpliceSource::Retained => (&old.view_retention_records, true),
                SpliceSource::Replacement => (&replacement.view_retention_records, false),
            };
            if !retained || ambiguous {
                for (offset, slot) in slots.range(range.clone()).enumerate() {
                    if slot.record.is_none()
                        || (retained && old.view_retentions.get(&slot.key).copied() != Some(RecordId::AMBIGUOUS))
                    {
                        continue;
                    }
                    if let Some(target) = lookup_changes.get_mut(&slot.key) {
                        let identity = if target.is_some() {
                            RecordId::AMBIGUOUS
                        } else if let Some(identity) = owners.destination_identity(&old.view_retention_records, position + offset) {
                            identity
                        } else {
                            valid = false;
                            return;
                        };
                        *target = Some(identity);
                    }
                }
            }
            position += range.len();
        });
        if !valid { return None; }
        // Capacity changes are permitted during admission; no logical
        // lookup entries change until the publication lease is consumed.
        let added = lookup_changes.iter().filter(|(key, target)| {
            target.is_some() && !old.view_retentions.contains_key(*key)
        }).count();
        old.view_retentions.try_reserve(added).ok()?;
        Some(Self { owners, nested, lookup_changes,
            #[cfg(test)] projected_slots,
            #[cfg(test)] highest_retained_projection,
        })
    }

    pub(super) fn adopt(self, old: &mut Frame, replacement: &mut Frame) -> RecordPages<ViewRecordSlot> {
        old.view_positions.take();
        let retired = self.owners.adopt(
            &mut old.view_retention_records,
            &mut replacement.view_retention_records,
        );
        for (slot, descendant_count) in self.nested {
            old.view_retention_records[slot].record.as_mut()
                .expect("validated retained view record").descendant_count = descendant_count;
        }
        for (key, target) in self.lookup_changes {
            if let Some(identity) = target {
                old.view_retentions.insert(key, identity);
            } else {
                old.view_retentions.remove(&key);
            }
        }
        replacement.view_retentions.clear();
        retired
    }
}

/// Joint structural ownership of View slots and Scene fragments. Native
/// paint side streams, prepaint, dependency and layout claims remain
/// admission obligations of the caller. Root scene coordinates are part
/// of this candidate. Neither half is adopted during preparation.
#[allow(dead_code)]
pub(super) struct ViewStructureSplice<'a> {
    slots: ViewSlotSplice<'a>,
    fragments: super::frame::SegmentSplice<'a>,
    coordinates: Vec<(usize, Option<Range<usize>>, Option<super::frame::FragmentSceneSpan>)>,
    #[cfg(test)]
    projected_slots: usize,
    #[cfg(test)]
    highest_retained_projection: Option<usize>,
}

#[allow(dead_code)]
impl<'a> ViewStructureSplice<'a> {
    /// Explicit descendant-fragment edit intervals are keyed by old View
    /// slot, while enclosing operation edits are keyed by old fragment.
    /// These are different coordinates and must not be inferred from an
    /// Entity id or a root PaintIndex in a captured scroll source.
    pub(super) fn prepare(
        old: &mut Frame,
        replacement: &Frame,
        slots: &'a RecordSplicePlan,
        fragments: &'a RecordSplicePlan,
        scene: &RecordSplicePlan,
        target: &crate::scene::Scene,
        slot_ancestors: &[(usize, Range<usize>)],
        fragment_ancestors: &[(usize, Range<usize>)],
        enclosing_fragments: &[(usize, Range<usize>, Bounds<ScaledPixels>)],
    ) -> Option<Self> {
        if fragment_ancestors.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return None;
        }
        for (slot, _) in fragment_ancestors {
            old.view_retention_records.get(*slot)?.record.as_ref()?;
            slots.retained_range(*slot..slot.checked_add(1)?)?;
        }
        let slot_candidate = ViewSlotSplice::prepare(old, replacement, slots, slot_ancestors)?;
        let fragment_candidate = super::frame::SegmentSplice::prepare_scoped(
            old, replacement, fragments, scene, target, enclosing_fragments,
        )?;
        let mut coordinates = Vec::new();
        #[cfg(test)]
        let (mut projected_slots, mut highest_retained_projection) = (0usize, None::<usize>);
        let mut prepare_coordinates = |index: usize, position: usize, slot: &ViewRecordSlot,
            frame: &Frame, retained: bool| -> Option<()> {
            if let Some(record) = &slot.record {
                #[cfg(test)]
                {
                    projected_slots += 1;
                    if retained {
                        highest_retained_projection = Some(highest_retained_projection.map_or(index, |rank| rank.max(index)));
                    }
                }
                let Some(descendants) = record.scene_segments.resolve(&frame.retained_scene_segments) else {
                    return None;
                };
                let Some(source_scene) = record.paint_range.scene_range(frame.scene()) else {
                    return None;
                };
                let own = record.own_scene_segment(slot.owner, &frame.retained_scene_segments, frame.scene(), source_scene.clone(), descendants.end);
                let proof = if retained {
                    fragment_ancestors.binary_search_by_key(&index, |(slot, _)| *slot)
                        .ok().map(|i| &fragment_ancestors[i].1)
                } else { None };
                let map = |span: Range<usize>| if retained {
                    fragments.retained_span(span)
                } else {
                    fragments.replacement_span(span)
                };
                // A leaf's empty descendant range belongs immediately
                // before its own fragment, not an adjacent edit's edge.
                let projected = if let Some(edits) = proof {
                    fragments.enclosing_edit_span(descendants.clone(), edits.clone())
                } else if descendants.is_empty() && own.is_some() {
                    map(descendants.end..descendants.end + 1)
                        .map(|own| own.start..own.start)
                } else {
                    map(descendants.clone())
                };
                let Some(projected) = projected else {
                    return None;
                };
                if own.is_some() && !map(descendants.end..descendants.end + 1)
                    .is_some_and(|own| own.start == projected.end)
                {
                    return None;
                }
                if projected.end > fragments.len() {
                    return None;
                }
                // A root View's own fragment is the authoritative
                // operation range proof. Never reinterpret a captured
                // source-local range as a root marker.
                let projected_scene = if retained {
                    if let Some(own) = own {
                        let enclosing = enclosing_fragments
                            .binary_search_by_key(&descendants.end, |(index, _, _)| *index)
                            .ok().map(|i| (&enclosing_fragments[i].1, enclosing_fragments[i].2));
                        super::frame::project_retained_segment(own, frame.scene(), scene, enclosing)
                    } else {
                        scene.retained_span(source_scene.clone())
                    }
                } else {
                    scene.replacement_span(source_scene.clone())
                };
                let Some(projected_scene) = projected_scene else {
                    return None;
                };
                let Some(span) = record.paint_range.project_scene(target, projected_scene, retained) else {
                    return None;
                };
                let fragments = if retained && fragment_candidate.preserves_span(
                    &record.scene_segments, &frame.retained_scene_segments, &projected, fragments,
                ) { None } else { Some(projected) };
                let span = (span != record.paint_range.scene).then_some(span);
                if fragments.is_some() || span.is_some() {
                    coordinates.try_reserve(1).ok()?;
                    coordinates.push((position, fragments, span));
                }
            }

            Some(())
        };
        old.view_retention_records.visit_structure_proven(true,
            |base, slots| StructuralRecordProof::slot_page(old, base, slots),
            |page, left, right, left_len, page_len| StructuralRecordProof::merge(old, page, left, right, left_len, page_len),
            |range, proof| slots.retained_range(range.clone()).is_some()
                && excludes_structural_ancestors(&range, fragment_ancestors)
                && proof.preserves_scene(old, target, scene)
                && proof.preserves_fragment_extent(old, fragments, &fragment_candidate, enclosing_fragments),
            |index, slot| {
                if let Some(mapped) = slots.retained_range(index..index + 1) {
                    prepare_coordinates(index, mapped.start, slot, old, true)?;
                }
                Some(())
            },
        )?;
        for range in slots.edited_ranges(true).filter(|range| !range.is_empty()) {
            let target = slots.replacement_span(range.clone())?;
            for (offset, slot) in replacement.view_retention_records.range(range.clone()).enumerate() {
                prepare_coordinates(range.start + offset, target.start + offset, slot, replacement, false)?;
            }
        }
        Some(Self { slots: slot_candidate, fragments: fragment_candidate, coordinates,
            #[cfg(test)] projected_slots,
            #[cfg(test)] highest_retained_projection,
        })
    }

    /// All row reservation endpoints (including interior membership) must
    /// survive the same native owner transaction. Equal-length replacement
    /// can reuse a physical ID, so membership is checked separately.
    pub(super) fn preserves_row_slots(&self, range: Range<usize>, plan: &RecordSplicePlan) -> bool {
        plan.retained_range(range.clone()).is_some()
            && self.slots.owners.preserves_identities(range)
    }

    /// Call only after all native coordinates and dependency/layout leases
    /// are certified. Keep both retired owner sets until publication.
    pub(super) fn adopt(
        self, old: &mut Frame, replacement: &mut Frame,
    ) -> (RecordPages<ViewRecordSlot>, RecordPages<RetainedSceneSegment>) {
        let retired_slots = self.slots.adopt(old, replacement);
        let retired_fragments = self.fragments.adopt(old, replacement);
        for (slot, fragments, scene) in self.coordinates {
            // Owner adoption has assigned the cut-page identities.
            // Capture only the already-certified destination endpoints.
            let fragments = fragments.map(|range| RecordSpan::capture(&old.retained_scene_segments, range)
                .expect("validated destination fragment span"));
            let record = old.view_retention_records[slot].record.as_mut()
                .expect("validated view fragment coordinates");
            if let Some(fragments) = fragments { record.scene_segments = fragments; }
            if let Some(scene) = scene { record.paint_range.scene = scene; }
        }
        (retired_slots, retired_fragments)
    }
}

/// The initial detached boundary does not admit new/retired View slots.
/// Relocate the existing records and scene-segment coordinates without
/// cloning the entire Frame or reconstructing its entity lookup table.
#[allow(dead_code)]
pub(super) struct BoundaryViewDomain {
    pub(super) owner: EntityId,
    pub(super) edits: super::frame::RowDomainEdits,
    pub(super) retired: Vec<Range<usize>>,
    pub(super) entered: Range<usize>,
    pub(super) damage: Bounds<ScaledPixels>,
}

struct AncestorDomain {
    edits: super::frame::RowDomainEdits,
    retired: Vec<Range<usize>>,
    entered: Vec<Range<usize>>,
    damage: Bounds<ScaledPixels>,
    last: usize,
}

/// Derived coverage stored on the existing native RecordPages owner node.
/// It carries only relative descriptors for migrated streams. The remaining
/// absolute coordinates are explicitly rank-guarded. No owner map or
/// independently ordered directory is constructed.
pub(in crate::window) enum BoundaryRecordProof {
    Empty,
    Uncertified,
    Views(ViewCoverage),
    Fragments(FragmentCoverage),
}

pub(in crate::window) struct ViewCoverage {
    prepaint: RetainedPrepaintRange,
    paint: RetainedPaintRange,
    layout: Option<StateBoundarySpan>,
}

pub(in crate::window) struct FragmentCoverage {
    scene: super::frame::FragmentSceneSpan,
    routes: OccurrenceSpan,
}

#[derive(Clone)]
pub(super) struct ViewEnvelope {
    pub(super) pre: Range<PrepaintStateIndex>,
    pub(super) paint: Range<PaintIndex>,
    pub(super) layout: Option<Range<usize>>,
}

fn cover(a: &mut Range<usize>, b: Range<usize>) {
    a.start = a.start.min(b.start);
    a.end = a.end.max(b.end);
}

fn cover_optional(a: &mut Option<Range<usize>>, b: Option<Range<usize>>) {
    if let Some(b) = b {
        if let Some(a) = a { cover(a, b); } else { *a = Some(b); }
    }
}

fn cover_text(a: &mut Range<LineLayoutIndex>, b: Range<LineLayoutIndex>) -> Option<()> {
    let (g, l, w) = a.start.components();
    let (ge, le, we) = a.end.components();
    let (h, m, n) = b.start.components();
    let (he, me, ne) = b.end.components();
    if g != ge || g != h || g != he { return None; }
    a.start = LineLayoutIndex::from_components(g, l.min(m), w.min(n));
    a.end = LineLayoutIndex::from_components(g, le.max(me), we.max(ne));
    Some(())
}

impl ViewEnvelope {
    fn from_record(old: &Frame, text: TextAccessContext<'_>, slot: &ViewRecordSlot, record: &StoredViewRecord) -> Option<Self> {
        let mut pre = record.prepaint_range.resolve(&old.accessed_element_states, &old.hitboxes, &old.dispatch_tree, text)?;
        let paint = record.paint_range.resolve(old.scene(), &old.accessed_element_states, &old.mouse_listeners, &old.input_handlers, text)?;
        // Validate every source interval before aggregating it. Otherwise
        // min/max could hide a reversed or out-of-bounds individual rank.
        let valid = |start: usize, end: usize, limit: usize| start <= end && end <= limit;
        if !valid(pre.start.hitboxes_index, pre.end.hitboxes_index, old.hitboxes.len())
            || !valid(pre.start.dispatch_tree_index, pre.end.dispatch_tree_index, old.dispatch_tree.len())
            || !valid(paint.start.input_handlers_index, paint.end.input_handlers_index, old.input_handlers.len())
            || !valid(paint.start.scene_index, paint.end.scene_index, old.scene().len())
        { return None; }
        // Include the exact owner route even when a View's phase range
        // does not enclose its registered dispatch node.
        let route = old.dispatch_tree.unique_view_route_position(slot.owner)?;
        pre.start.dispatch_tree_index = pre.start.dispatch_tree_index.min(route);
        pre.end.dispatch_tree_index = pre.end.dispatch_tree_index.max(route.checked_add(1)?);
        let mut layout = None;
        for range in record.layout_state_range.resolve(&old.accessed_element_states)?.iter() {
            cover_optional(&mut layout, Some(range.clone()));
        }
        Some(Self { pre, paint, layout })
    }

    pub(super) fn merge(&mut self, other: Self) -> Option<()> {
        macro_rules! extend {
            ($phase:ident, $field:ident) => {
                self.$phase.start.$field = self.$phase.start.$field.min(other.$phase.start.$field);
                self.$phase.end.$field = self.$phase.end.$field.max(other.$phase.end.$field);
            };
        }
        extend!(pre, hitboxes_index);
        extend!(pre, dispatch_tree_index);
        extend!(pre, accessed_element_states_index);
        extend!(paint, scene_index);
        extend!(paint, mouse_listeners_index);
        extend!(paint, input_handlers_index);
        extend!(paint, accessed_element_states_index);
        cover_optional(&mut self.layout, other.layout);
        let mut pre = self.pre.start.line_layout_index.clone()..self.pre.end.line_layout_index.clone();
        let mut paint = self.paint.start.line_layout_index.clone()..self.paint.end.line_layout_index.clone();
        cover_text(&mut pre, other.pre.start.line_layout_index..other.pre.end.line_layout_index)?;
        cover_text(&mut paint, other.paint.start.line_layout_index..other.paint.end.line_layout_index)?;
        self.pre.start.line_layout_index = pre.start;
        self.pre.end.line_layout_index = pre.end;
        self.paint.start.line_layout_index = paint.start;
        self.paint.end.line_layout_index = paint.end;
        Some(())
    }

    pub(super) fn include(target: &mut Option<Self>, next: Self) -> Option<()> {
        if let Some(target) = target { target.merge(next) } else { *target = Some(next); Some(()) }
    }
}

impl ViewCoverage {
    pub(super) fn scene_range(&self, scene: &crate::scene::Scene) -> Option<Range<usize>> {
        self.paint.scene_range(scene)
    }

    pub(super) fn resolve(&self, old: &Frame, text: TextAccessContext<'_>) -> Option<ViewEnvelope> {
        Some(ViewEnvelope {
            pre: self.prepaint.resolve(&old.accessed_element_states, &old.hitboxes, &old.dispatch_tree, text)?,
            paint: self.paint.resolve(old.scene(), &old.accessed_element_states, &old.mouse_listeners, &old.input_handlers, text)?,
            layout: match self.layout {
                Some(span) => Some(span.resolve(&old.accessed_element_states)?),
                None => None,
            },
        })
    }

    pub(super) fn capture(old: &Frame, text: TextAccessContext<'_>, envelope: ViewEnvelope) -> Option<Self> {
        Some(Self {
            prepaint: RetainedPrepaintRange::capture(&old.accessed_element_states, &old.hitboxes, &old.dispatch_tree, text, envelope.pre)?,
            paint: RetainedPaintRange::capture(old.scene(), &old.accessed_element_states, &old.mouse_listeners, &old.input_handlers, text, envelope.paint)?,
            layout: match envelope.layout {
                Some(range) => Some(StateBoundarySpan::capture(&old.accessed_element_states, range)?),
                None => None,
            },
        })
    }

    pub(super) fn preserved(
        &self, old: &Frame, target: &crate::scene::Scene,
        states: &StateAccessLog, mouse: &MouseListenerStore, ime: &InputHandlerStore<crate::PlatformInputHandler>,
        hitboxes: &HitboxStore, dispatch_tree: &DispatchTree,
        maps: &super::frame::BoundaryIndexSplices<'_>, text: TextAccessContext<'_>, routes: &[usize],
    ) -> Option<()> {
        let envelope = self.resolve(old, text.with_source(TextAccessSource::Committed))?;
        let dispatch = envelope.pre.start.dispatch_tree_index..envelope.pre.end.dispatch_tree_index;
        if routes.iter().any(|route| dispatch.contains(route))
            || !maps.preserves_phase_coverage(&envelope.pre, &envelope.paint)
        { return None; }
        // The candidate must still resolve the same relative identities.
        // The closed coverage guard above separately certifies interior
        // ownership and empty checkpoints of every enclosed record.
        if self.prepaint.resolve(states, hitboxes, dispatch_tree, text)? != maps.retained_prepaint(&envelope.pre)?
            || self.paint.resolve(target, states, mouse, ime, text)? != maps.retained_paint(&envelope.paint)?
        { return None; }
        if let Some(range) = envelope.layout {
            if !maps.states.preserves_closed_coverage(range.clone(), false)
                || self.layout?.resolve(states)? != maps.states.retained_span(range)?
            { return None; }
        }
        Some(())
    }
}

impl BoundaryRecordProof {
    fn views(
        old: &Frame, text: TextAccessContext<'_>, slots: &[ViewRecordSlot],
        left: Option<&Self>, right: Option<&Self>,
    ) -> Self {
        let build = || -> Option<Option<ViewCoverage>> {
            let mut envelope = None;
            for child in [left, right].into_iter().flatten() {
                match child {
                    Self::Empty => {}
                    Self::Views(coverage) => ViewEnvelope::include(&mut envelope, coverage.resolve(old, text)?)?,
                    _ => return None,
                }
            }
            for slot in slots {
                let Some(record) = &slot.record else { continue; };
                ViewEnvelope::include(&mut envelope, ViewEnvelope::from_record(old, text, slot, record)?)?;
            }
            Some(match envelope {
                Some(envelope) => Some(ViewCoverage::capture(old, text, envelope)?),
                None => None,
            })
        };
        match build() {
            Some(Some(coverage)) => Self::Views(coverage),
            Some(None) => Self::Empty,
            None => Self::Uncertified,
        }
    }

    fn fragments(
        old: &Frame, segments: &[RetainedSceneSegment], left: Option<&Self>, right: Option<&Self>,
    ) -> Self {
        let build = || -> Option<Option<FragmentCoverage>> {
            let mut scene = None;
            let mut routes = None;
            for child in [left, right].into_iter().flatten() {
                match child {
                    Self::Empty => {}
                    Self::Fragments(coverage) => {
                        cover_optional(&mut scene, Some(coverage.scene.resolve(old.scene())?));
                        cover_optional(&mut routes, Some(old.dispatch_tree.resolve_span(coverage.routes)?));
                    }
                    _ => return None,
                }
            }
            for segment in segments {
                let route = old.dispatch_tree.unique_view_route_position(segment.entity_id)?;
                let span = segment.scene_range(old.scene())?;
                if span.start > span.end || span.end > old.scene().len() { return None; }
                cover_optional(&mut scene, Some(span));
                cover_optional(&mut routes, Some(route..route.checked_add(1)?));
            }
            Some(match (scene, routes) {
                (Some(scene), Some(routes)) => Some(FragmentCoverage {
                    scene: super::frame::FragmentSceneSpan::capture(old.scene(), scene)?,
                    routes: old.dispatch_tree.capture_span(routes)?,
                }),
                (None, None) => None,
                _ => return None,
            })
        };
        match build() {
            Some(Some(coverage)) => Self::Fragments(coverage),
            Some(None) => Self::Empty,
            None => Self::Uncertified,
        }
    }

    pub(super) fn excludes_scene_marker(&self, scene: &crate::scene::Scene, marker: usize) -> bool {
        match self {
            Self::Empty => true,
            Self::Views(coverage) => coverage.paint.scene_range(scene)
                .is_some_and(|range| !range.contains(&marker)),
            _ => false,
        }
    }

    fn preserves_fragments(
        &self, old: &Frame, target: &crate::scene::Scene,
        target_dispatch: &DispatchTree,
        maps: &super::frame::BoundaryIndexSplices<'_>, routes: &[usize],
    ) -> bool {
        let Self::Fragments(coverage) = self else { return matches!(self, Self::Empty); };
        let Some(scene) = coverage.scene.resolve(old.scene()) else { return false; };
        let Some(route_span) = old.dispatch_tree.resolve_span(coverage.routes) else { return false; };
        !routes.iter().any(|route| route_span.contains(route))
            && maps.dispatch.preserves_closed_coverage(route_span.clone(), false)
            && target_dispatch.resolve_span(coverage.routes) == maps.dispatch.retained_span(route_span)
            && maps.scene.preserves_closed_coverage(scene.clone(), false)
            && coverage.scene.resolve(target) == maps.scene.retained_span(scene)
    }
}

pub(super) struct BoundaryViewRecords {
    records: Vec<BoundaryViewUpdate>,
    segments: Vec<(usize, super::frame::FragmentSceneSpan)>,
}

/// Only native coordinates and enclosing layout claims change on the
/// current boundary path. Keep view identity, rebuild ownership and
/// inherited context in the committed slot, even when its ranges move.
struct BoundaryViewUpdate {
    slot: usize,
    prepaint: Option<RetainedPrepaintRange>,
    paint: Option<RetainedPaintRange>,
    claims: Option<LayoutClaimBlocks>,
}

impl BoundaryViewUpdate {
    fn adopt(&mut self, record: &mut StoredViewRecord) {
        if let Some(prepaint) = &mut self.prepaint { std::mem::swap(&mut record.prepaint_range, prepaint); }
        if let Some(paint) = &mut self.paint { std::mem::swap(&mut record.paint_range, paint); }
        if let Some(claims) = &mut self.claims {
            std::mem::swap(&mut record.layout_claims, claims);
            // Nested dirty-gap splice proofs refer to the old topology.
            record.splice_safe = false;
        }
    }
}

#[allow(dead_code)]
impl BoundaryViewRecords {
    pub(super) fn prepare(
        old: &Frame, replacement: &Frame,
        target: &crate::scene::Scene,
        target_states: &StateAccessLog,
        target_mouse: &MouseListenerStore,
        target_ime: &InputHandlerStore<crate::PlatformInputHandler>,
        target_hitboxes: &HitboxStore,
        target_dispatch: &DispatchTree,
        maps: &super::frame::BoundaryIndexSplices<'_>,
        engine: &crate::layout::TaffyLayoutEngine,
        domains: &[BoundaryViewDomain], structural_leaf: bool, text: TextAccessContext<'_>,
    ) -> Option<Self> {
        if !structural_leaf && (!replacement.view_retention_records.is_empty()
            || !replacement.retained_scene_segments.is_empty())
        {
            return None;
        }
        // Accumulate each actual ancestor's contiguous domain run. A
        // noncontiguous run would enclose an unowned edit; reject it.
        let mut ancestors = collections::FxHashMap::<EntityId, AncestorDomain>::default();
        for (index, domain) in domains.iter().enumerate() {
            let mut path = old.dispatch_tree.view_path(domain.owner);
            if !path.contains(&domain.owner) { path.push(domain.owner); }
            for entity in path {
                if let Some(ancestor) = ancestors.get_mut(&entity) {
                    if ancestor.last.checked_add(1)? != index { return None; }
                    ancestor.edits.append(&domain.edits)?;
                    ancestor.retired.extend(domain.retired.iter().cloned());
                    ancestor.entered.push(domain.entered.clone());
                    ancestor.damage = ancestor.damage.union(&domain.damage);
                    ancestor.last = index;
                } else {
                    ancestors.insert(entity, AncestorDomain {
                        edits: domain.edits.clone(), retired: domain.retired.clone(),
                        entered: vec![domain.entered.clone()], damage: domain.damage, last: index,
                    });
                }
            }
        }
        for ancestor in ancestors.values_mut() {
            ancestor.retired.sort_unstable_by_key(|span| span.start);
        }
        let routes: Option<Vec<_>> = ancestors.keys()
            .map(|&owner| old.dispatch_tree.unique_view_route_position(owner)).collect();
        let committed = text.with_source(TextAccessSource::Committed);
        let mut records = Vec::new();
        let mut prepare_record = |index: usize, slot: &ViewRecordSlot| -> Option<()> {
            let Some(record) = slot.record.as_ref() else { return Some(()); };
            let ancestor = ancestors.get(&slot.owner);
            let source_paint = record.paint_range.resolve(old.scene(), &old.accessed_element_states, &old.mouse_listeners, &old.input_handlers, text.with_source(TextAccessSource::Committed))?;
            let source_prepaint = record.prepaint_range.resolve(&old.accessed_element_states, &old.hitboxes, &old.dispatch_tree, text.with_source(TextAccessSource::Committed))?;
            let (prepaint_range, paint_range) = if let Some(ancestor) = ancestor {
                (
                    maps.scoped_prepaint(&source_prepaint, &ancestor.edits)?,
                    maps.scoped_paint(&source_paint, &ancestor.edits)?,
                )
            } else {
                (
                    maps.retained_prepaint(&source_prepaint)?,
                    maps.retained_paint(&source_paint)?,
                )
            };
            let prepaint_range = RetainedPrepaintRange::capture(target_states, target_hitboxes, target_dispatch, text, prepaint_range)?;
            let paint_range = record.paint_range.project(target, target_states, target_mouse, target_ime, text, paint_range)?;
            // Independent lazy row materialization does not own any
            // enclosing View's request-layout state accesses.
            record.layout_state_range.preserved_by(
                &old.accessed_element_states, target_states, maps.states,
            )?;
            let prepaint = (prepaint_range != record.prepaint_range).then_some(prepaint_range);
            let paint = (paint_range != record.paint_range).then_some(paint_range);
            if ancestor.is_none() && prepaint.is_none() && paint.is_none() {
                return Some(());
            }
            let claims = if let Some(ancestor) = ancestor {
                Some(engine.detached_boundary_ancestor_claims(
                    &record.layout_claims, &ancestor.retired, &ancestor.entered,
                )?)
            } else {
                None
            };
            records.push(BoundaryViewUpdate {
                slot: index,
                prepaint,
                paint,
                claims,
            });
            Some(())
        };
        if let Some(routes) = routes.as_ref() {
            old.view_retention_records.visit_boundary_proven(
                |slots, left, right| BoundaryRecordProof::views(old, committed, slots, left, right),
                |proof| match proof {
                    BoundaryRecordProof::Empty => true,
                    BoundaryRecordProof::Views(coverage) =>
                        coverage.preserved(old, target, target_states, target_mouse, target_ime, target_hitboxes, target_dispatch, maps, text, routes).is_some(),
                    _ => false,
                },
                &mut prepare_record,
            )?;
        } else {
            // Ambiguous or missing routes retain complete phase validation.
            // Structural ownership is certified separately by the slot transaction.
            old.view_retention_records.clear_boundary_proofs();
            for (index, slot) in old.view_retention_records.iter().enumerate() {
                prepare_record(index, slot)?;
            }
        }
        let mut segments = Vec::new();
        let mut prepare_segment = |index: usize, segment: &RetainedSceneSegment| -> Option<()> {
            let enclosing = ancestors.get(&segment.entity_id)
                .map(|ancestor| (&ancestor.edits.scene, ancestor.damage));
            let range = super::frame::project_retained_segment(segment, old.scene(), maps.scene, enclosing)?;
            let span = segment.projected_span(target, range, true)?;
            if span != segment.scene_span {
                segments.try_reserve(1).ok()?;
                segments.push((index, span));
            }
            Some(())
        };
        if structural_leaf {
            // The structural owner splice projects these fragments itself.
            old.retained_scene_segments.clear_boundary_proofs();
        } else if let Some(routes) = routes.as_ref() {
            old.retained_scene_segments.visit_boundary_proven(
                |segments, left, right| BoundaryRecordProof::fragments(old, segments, left, right),
                |proof| proof.preserves_fragments(old, target, target_dispatch, maps, routes),
                &mut prepare_segment,
            )?;
        } else {
            old.retained_scene_segments.clear_boundary_proofs();
            for (index, segment) in old.retained_scene_segments.iter().enumerate() {
                prepare_segment(index, segment)?;
            }
        }
        Some(Self { records, segments })
    }

    /// Swap in the already validated descriptors and retain the old
    /// ownership in this candidate until post-publication retirement.
    pub(super) fn adopt(&mut self, frame: &mut Frame) {
        for update in &mut self.records {
            let record = frame.view_retention_records[update.slot]
                .record
                .as_mut()
                .expect("validated retained view slot");
            update.adopt(record);
        }
        for (index, range) in &mut self.segments {
            std::mem::swap(&mut frame.retained_scene_segments[*index].scene_span, range);
        }
    }
}

#[cfg(test)]
mod boundary_update_tests {
    use super::*;

    fn fixture_dispatch() -> DispatchTree {
        DispatchTree::new(Rc::new(RefCell::new(crate::Keymap::default())), Rc::new(crate::ActionRegistry::default()))
    }

    fn fixture_hitboxes(count: usize) -> HitboxStore {
        let mut hitboxes = HitboxStore::default();
        for index in 0..count {
            let bounds = Bounds::new(point(px(0.), px(index as f32)), size(px(10.), px(1.)));
            hitboxes.push(Hitbox {
                id: crate::window::hitbox::HitboxId(index as u64), bounds,
                content_mask: ContentMask::new(bounds), behavior: crate::HitboxBehavior::Normal,
            });
        }
        hitboxes.freeze();
        hitboxes
    }

    fn record(nested: Range<usize>) -> StoredViewRecord {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.)));
        let mask = ContentMask::new(bounds);
        let context = Rc::new(RetainedPaintContext {
            device_scale_factor: 1.,
            opacity: 1.,
            scale: 1.,
            translation: Point::default(),
            element_offset: Point::default(),
            text_raster_scale: 1.,
            content_mask: mask,
            visual_content_mask: mask,
            text_style: TextStyle::default(),
            rem_size: px(16.),
        });
        RetainedViewRecord {
            layout_root: LayoutId::from(taffy::NodeId::from(1_u64)),
            layout_claims: LayoutClaimBlocks::request(1..3),
            prepaint_range: RetainedPrepaintRange::capture(&StateAccessLog::default(), &HitboxStore::default(), &fixture_dispatch(), TextAccessContext::fixture(), PrepaintStateIndex::default()..PrepaintStateIndex::default()).unwrap(),
            paint_range: RetainedPaintRange::fixture(PaintIndex::default()..PaintIndex::default()),
            bounds,
            layout_geometry: [0.; 4],
            context: context.clone(),
            rebuild: None,
            splice_safe: true,
            descendant_count: nested.len(),
            scene_segments: RecordSpan::Fixture(5..7),
            layout_state_range: StoredStateAccessBlocks::default(),
        }
    }

    #[test]
    fn slot_splice_relocates_nested_ranges_and_retires_lookup_keys() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let slot = |key, nested| ViewRecordSlot {
            key,
            owner: EntityId::from(key),
            record: Some(record(nested)),
        };
        old.view_retention_records = [
            slot(1, 1..4), slot(2, 2..2), slot(3, 3..3),
            slot(4, 4..4), slot(5, 5..5),
        ].into_iter().collect();
        replacement.view_retention_records = [slot(5, 1..2), slot(6, 2..2)].into_iter().collect();
        for (index, slot) in old.view_retention_records.iter().enumerate() {
            register_slot(&mut old.view_retentions, slot.key,
                old.view_retention_records.identity(index).unwrap());
        }
        for (index, slot) in replacement.view_retention_records.iter().enumerate() {
            register_slot(&mut replacement.view_retentions, slot.key,
                replacement.view_retention_records.identity(index).unwrap());
        }
        let context = old.view_retention_records[2].record.as_ref().unwrap().context.clone();
        let plan = RecordSplicePlan::new(5, 2, &[(1..2, 0..2), (3..4, 0..0)]).unwrap();
        assert!(ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[]).is_none());
        let candidate = ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[(0, 0..2)]).unwrap();
        // The ancestor survives, but its physical page is cut by the edit.
        assert_eq!(candidate.lookup_changes[&1], candidate.owners.destination_identity(&old.view_retention_records, 0));
        assert_eq!(candidate.lookup_changes[&3], candidate.owners.destination_identity(&old.view_retention_records, 3));
        assert_eq!(old.view_record_position(2), Some(1));
        let retired = candidate.adopt(&mut old, &mut replacement);
        assert_eq!(retired.iter().map(|slot| slot.key).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(old.view_retention_records.iter().map(|slot| slot.key).collect::<Vec<_>>(),
            vec![1, 5, 6, 3, 5]);
        assert_eq!(old.view_retention_records[0].record.as_ref().unwrap().nested_span(0), Some(1..4));
        assert_eq!(old.view_retention_records[1].record.as_ref().unwrap().nested_span(1), Some(2..3));
        assert_eq!(old.view_retention_records[3].record.as_ref().unwrap().nested_span(3), Some(4..4));
        assert!(Rc::ptr_eq(&context, &old.view_retention_records[3].record.as_ref().unwrap().context));
        assert!(!old.view_retentions.contains_key(&2));
        assert!(!old.view_retentions.contains_key(&4));
        assert_eq!(old.view_record_position(3), Some(3));
        assert_eq!(old.view_retentions[&5], RecordId::AMBIGUOUS);
        assert!(replacement.view_retentions.is_empty());
    }

    #[test]
    fn view_lookup_preserves_whole_page_identity_after_variable_edit() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        for index in 0..128 {
            let key = index as u64 + 1;
            let count = if index == 99 { 2 } else { 0 };
            old.view_retention_records.push(ViewRecordSlot {
                key, owner: EntityId::from(key), record: Some(record(index + 1..index + 1 + count)),
            });
            register_slot(&mut old.view_retentions, key, old.view_retention_records.identity(index).unwrap());
        }
        for index in 0..2 {
            let key = 200 + index as u64;
            replacement.view_retention_records.push(ViewRecordSlot {
                key, owner: EntityId::from(key), record: Some(record(index + 1..index + 1)),
            });
            register_slot(&mut replacement.view_retentions, key, replacement.view_retention_records.identity(index).unwrap());
        }
        let suffix = old.view_retentions[&100];
        let cut = old.view_retentions[&40];
        let plan = RecordSplicePlan::new(128, 2, &[(33..34, 0..2)]).unwrap();
        let candidate = ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[]).unwrap();
        assert!(!candidate.lookup_changes.contains_key(&100));
        assert!(candidate.lookup_changes.contains_key(&40));
        assert!(candidate.nested.is_empty(), "moving leaves does not rewrite descendants");
        let retired = candidate.adopt(&mut old, &mut replacement);
        assert_eq!(retired.len(), 1);
        assert_eq!(old.view_retentions[&100], suffix);
        assert_eq!(old.view_retention_records[100].record.as_ref().unwrap().nested_span(100), Some(101..103));
        assert_eq!(old.view_record_position(100), Some(100));
        assert_ne!(old.view_retentions[&40], cut);
        assert_eq!(old.view_record_position(40), Some(40));
        assert_eq!(old.view_record_position(34), None);
        assert_eq!(old.view_record_position(200), Some(33));
        assert_eq!(old.view_record_position(201), Some(34));
    }

    #[test]
    fn adjacent_leaf_insertion_uses_own_slot_as_relative_checkpoint() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let slot = |key, nested| ViewRecordSlot {
            key, owner: EntityId::from(key), record: Some(record(nested)),
        };
        old.view_retention_records = [slot(1, 1..1), slot(2, 2..2)].into_iter().collect();
        replacement.view_retention_records = [slot(3, 1..1)].into_iter().collect();
        for (index, slot) in old.view_retention_records.iter().enumerate() {
            register_slot(&mut old.view_retentions, slot.key, old.view_retention_records.identity(index).unwrap());
        }
        register_slot(&mut replacement.view_retentions, 3, replacement.view_retention_records.identity(0).unwrap());
        let plan = RecordSplicePlan::new(2, 1, &[(1..1, 0..1)]).unwrap();
        let candidate = ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[]).unwrap();
        assert!(candidate.nested.is_empty());
        let retired = candidate.adopt(&mut old, &mut replacement);
        assert!(retired.is_empty());
        assert_eq!(old.view_record_position(1), Some(0));
        assert_eq!(old.view_record_position(3), Some(1));
        assert_eq!(old.view_record_position(2), Some(2));
        for (index, slot) in old.view_retention_records.iter().enumerate() {
            assert_eq!(slot.record.as_ref().unwrap().nested_span(index), Some(index + 1..index + 1));
        }
    }

    #[test]
    fn joint_structure_splice_rebases_descendant_fragments_and_lookup() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let slot = |key, nested, scene_segments, scene: Range<usize>| {
            let mut record = record(nested);
            record.scene_segments = RecordSpan::Fixture(scene_segments);
            record.paint_range.scene = super::super::frame::FragmentSceneSpan::Fixture(scene);
            ViewRecordSlot { key, owner: EntityId::from(key), record: Some(record) }
        };
        old.view_retention_records = [
            slot(1, 1..2, 0..1, 0..2),
            slot(2, 2..2, 0..0, 0..1),
            slot(9, 3..3, 2..2, 2..3),
        ].into_iter().collect();
        replacement.view_retention_records = [
            slot(3, 1..2, 0..1, 0..2),
            slot(4, 2..2, 0..0, 0..1),
        ].into_iter().collect();
        let bounds = old.view_retention_records[0].record.as_ref().unwrap().bounds.scale(1.);
        for (entity, range) in [(2_u64, 0..1), (1, 0..2), (9, 2..3)] {
            old.push_retained_scene_segment(RetainedSceneSegment::new(EntityId::from(entity), bounds, range));
        }
        for (entity, range) in [(4_u64, 0..1), (3, 0..2)] {
            replacement.push_retained_scene_segment(RetainedSceneSegment::new(EntityId::from(entity), bounds, range));
        }
        for frame in [&mut old, &mut replacement] {
            let fragments = &frame.retained_scene_segments;
            for slot in frame.view_retention_records.iter_mut_unordered() {
                let record = slot.record.as_mut().unwrap();
                let range = record.scene_segments.resolve(fragments).unwrap();
                record.scene_segments = RecordSpan::capture(fragments, range).unwrap();
            }
        }
        for (index, slot) in old.view_retention_records.iter().enumerate() {
            register_slot(&mut old.view_retentions, slot.key,
                old.view_retention_records.identity(index).unwrap());
        }
        for (index, slot) in replacement.view_retention_records.iter().enumerate() {
            register_slot(&mut replacement.view_retentions, slot.key,
                replacement.view_retention_records.identity(index).unwrap());
        }
        let slots = RecordSplicePlan::new(3, 2, &[(1..2, 0..2)]).unwrap();
        let fragments = RecordSplicePlan::new(3, 2, &[(0..1, 0..2)]).unwrap();
        let scene = RecordSplicePlan::new(3, 2, &[(0..1, 0..2)]).unwrap();
        assert!(ViewStructureSplice::prepare(&mut old, &replacement,
            &slots, &fragments, &scene, &crate::scene::Scene::default(), &[(0, 0..1)], &[], &[(1, 0..1, bounds)]).is_none());
        assert_eq!(old.view_retention_records.len(), 3);
        assert_eq!(old.retained_scene_segments.len(), 3);
        let candidate = ViewStructureSplice::prepare(&mut old, &replacement,
            &slots, &fragments, &scene, &crate::scene::Scene::default(), &[(0, 0..1)], &[(0, 0..1)], &[(1, 0..1, bounds)]).unwrap();
        // The outer transaction is responsible for non-scene side streams,
        // layout and dependencies; this test isolates root structure.
        let (retired_slots, retired_fragments) = candidate.adopt(&mut old, &mut replacement);
        assert_eq!(retired_slots.len(), 1);
        assert_eq!(retired_fragments.len(), 1);
        assert_eq!(old.view_retention_records.iter().map(|slot| slot.key).collect::<Vec<_>>(), vec![1, 3, 4, 9]);
        let parent = old.view_retention_records[0].record.as_ref().unwrap();
        assert_eq!(parent.nested_span(0), Some(1..3));
        assert_eq!(parent.scene_segments.resolve(&old.retained_scene_segments), Some(0..2));
        assert_eq!(parent.paint_range.scene_range(old.scene()).unwrap(), 0..3);
        let sibling = old.view_retention_records[3].record.as_ref().unwrap();
        assert_eq!(sibling.scene_segments.resolve(&old.retained_scene_segments), Some(3..3));
        assert_eq!(sibling.paint_range.scene_range(old.scene()).unwrap(), 3..4);
        assert_eq!(old.retained_scene_segments[2].scene_range(old.scene()).unwrap(), 0..3);
        assert_eq!(old.retained_scene_segments[3].scene_range(old.scene()).unwrap(), 3..4);
        assert_eq!(old.view_record_position(9), Some(3));
        assert!(!old.view_retentions.contains_key(&2));
        assert!(replacement.view_retention_records.is_empty());
        assert!(replacement.retained_scene_segments.is_empty());
    }

    // Use actual Scene operation identities and physical native fragment
    // IDs. Fixtures with synthetic absolute ranges deliberately cannot
    // qualify for structural pruning.
    fn structural_leaf_frame(count: usize, first_key: u64) -> Frame {
        let mut frame = Frame::new(fixture_dispatch());
        // Use accepted root draws, not zero-sized default Quads that
        // Painter culls before allocating any operation identity.
        let bounds = crate::bounds(
            crate::point(crate::px(0.), crate::px(0.)),
            crate::size(crate::px(16.), crate::px(16.)),
        ).scale(1.);
        let quad = crate::Quad { bounds, content_mask: crate::ContentMask::new(bounds), ..Default::default() };
        for _ in 0..count { frame.painter.insert_primitive(quad); }
        assert_eq!(frame.scene().paint_operations.len(), count);
        for index in 0..count {
            let key = first_key + index as u64;
            frame.record_retained_scene_segment(EntityId::from(key), Bounds::default(), index..index+1);
        }
        frame.painter.scene.paint_operations.finish();
        for index in 0..count {
            let key = first_key + index as u64;
            let mut stored = record(index+1..index+1);
            stored.paint_range.scene = super::super::frame::FragmentSceneSpan::capture(
                frame.scene(), index..index+1).unwrap();
            stored.scene_segments = RecordSpan::capture(&frame.retained_scene_segments, index..index).unwrap();
            frame.view_retention_records.push(ViewRecordSlot {
                key, owner: EntityId::from(key), record: Some(stored),
            });
            register_slot(&mut frame.view_retentions, key, frame.view_retention_records.identity(index).unwrap());
        }
        frame
    }

    fn warm_structure(frame: &mut Frame) {
        let replacement = structural_leaf_frame(0, 1);
        let plan = RecordSplicePlan::new(frame.view_retention_records.len(), 0, &[]).unwrap();
        let target = crate::scene::Scene::from_operations_fixture(
            frame.scene().paint_operations.with_spliced_ranges(
                &replacement.scene().paint_operations, &[]).unwrap(),
        );
        let candidate = ViewStructureSplice::prepare(frame, &replacement,
            &plan, &plan, &plan, &target, &[], &[], &[]).unwrap();
        assert_eq!(candidate.slots.projected_slots, 0);
        assert_eq!(candidate.projected_slots, 0);
        assert_eq!(candidate.fragments.projected_segments, 0);
    }

    #[test]
    fn sparse_structure_prunes_whole_suffix_pages_after_variable_prefix_edits() {
        const COUNT: usize = 4096;
        let mut old = structural_leaf_frame(COUNT, 1);
        warm_structure(&mut old);
        let stable_key = COUNT as u64;
        let stable_id = old.view_retentions[&stable_key];
        let stable_fragment = old.retained_scene_segments.identity(COUNT-1).unwrap();
        let stable_record = old.view_retention_records[COUNT-1].record.as_ref().unwrap();
        let stable_span = stable_record.scene_segments.clone();
        let stable_scene = stable_record.paint_range.scene.clone();
        for (iteration, (removed, entering)) in [(1usize, 3usize), (3, 0), (0, 2)].into_iter().enumerate() {
            let mut replacement = structural_leaf_frame(entering, 100_000 + iteration as u64 * 16);
            let source_len = old.view_retention_records.len();
            let edits = [(33..33+removed, 0..entering)];
            let plan = RecordSplicePlan::new(source_len, entering, &edits).unwrap();
            let target = crate::scene::Scene::from_operations_fixture(
                old.scene().paint_operations.with_spliced_ranges(
                    &replacement.scene().paint_operations, &edits).unwrap(),
            );
            let candidate = ViewStructureSplice::prepare(&mut old, &replacement,
                &plan, &plan, &plan, &target, &[], &[], &[]).unwrap();
            assert!(candidate.slots.projected_slots <= 64 + entering);
            assert!(candidate.projected_slots <= 96 + entering);
            assert!(candidate.fragments.projected_segments <= 96 + entering);
            assert!(candidate.slots.highest_retained_projection.is_none_or(|rank| rank < 128));
            assert!(candidate.highest_retained_projection.is_none_or(|rank| rank < 128));
            assert!(candidate.fragments.highest_retained_projection.is_none_or(|rank| rank < 128));
            assert!(old.view_retention_records.structural_work().record_visits <= 128);
            assert!(old.retained_scene_segments.structural_work().record_visits <= 128);
            assert!(old.view_retention_records.structural_work().certified_records <= 128);
            assert!(old.retained_scene_segments.structural_work().certified_records <= 128);
            let (retired_slots, retired_fragments) = candidate.adopt(&mut old, &mut replacement);
            assert_eq!(retired_slots.len(), removed);
            assert_eq!(retired_fragments.len(), removed);
            old.painter.scene = target;
            let rank = old.view_retention_records.len() - 1;
            assert_eq!(old.view_retentions[&stable_key], stable_id);
            assert_eq!(old.retained_scene_segments.identity(rank), Some(stable_fragment));
            let record = old.view_retention_records[rank].record.as_ref().unwrap();
            assert!(record.scene_segments == stable_span);
            assert!(record.paint_range.scene == stable_scene);
            assert_eq!(record.scene_segments.resolve(&old.retained_scene_segments), Some(rank..rank));
            assert_eq!(record.paint_range.scene_range(old.scene()), Some(rank..rank+1));
            assert_eq!(old.structural_ancestor_slots(&[EntityId::from(stable_key)]), Some(vec![rank]));
        }
    }

    #[test]
    fn sparse_structure_accepts_captured_holes_without_registering_view_keys() {
        let mut old = structural_leaf_frame(4096, 1);
        let mut replacement = structural_leaf_frame(3, 100_000);
        // Match the captured visual row path: reserved owner slots have
        // no independently replayable View record, but do own fragments.
        for frame in [&mut old, &mut replacement] {
            for slot in frame.view_retention_records.iter_mut_unordered() {
                slot.record = None;
            }
            frame.view_retentions.clear();
        }
        warm_structure(&mut old);
        let stable = old.retained_scene_segments.identity(4095).unwrap();
        let edits = [(33..34, 0..3)];
        let plan = RecordSplicePlan::new(4096, 3, &edits).unwrap();
        let target = crate::scene::Scene::from_operations_fixture(
            old.scene().paint_operations.with_spliced_ranges(
                &replacement.scene().paint_operations, &edits).unwrap(),
        );
        let candidate = ViewStructureSplice::prepare(&mut old, &replacement,
            &plan, &plan, &plan, &target, &[], &[], &[]).unwrap();
        assert_eq!(candidate.slots.projected_slots, 0);
        assert_eq!(candidate.projected_slots, 0);
        assert!(candidate.slots.lookup_changes.is_empty());
        assert!(candidate.fragments.highest_retained_projection.is_none_or(|rank| rank < 128));
        drop(candidate.adopt(&mut old, &mut replacement));
        assert_eq!(old.view_retention_records.len(), 4098);
        assert_eq!(old.retained_scene_segments.identity(4097), Some(stable));
        assert!(old.view_retentions.is_empty());
        assert!(old.view_retention_records[33].record.is_none());
    }

    #[test]
    fn native_descendant_extent_cannot_skip_an_unlisted_enclosing_view() {
        let mut old = structural_leaf_frame(4096, 1);
        let replacement = structural_leaf_frame(2, 100_000);
        // The ancestor's physical page is far from the edit. Its native
        // relative descendant extent, not just its own page range, must
        // cause descent and rejection without the explicit ancestor proof.
        old.view_retention_records[0].record.as_mut().unwrap().descendant_count = 2048;
        let plan = RecordSplicePlan::new(4096, 2, &[(1024..1025, 0..2)]).unwrap();
        assert!(ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[]).is_none());
        let candidate = ViewSlotSplice::prepare(&mut old, &replacement, &plan, &[(0, 0..1)]).unwrap();
        assert_eq!(candidate.nested, vec![(0, 2049)]);
        assert!(candidate.projected_slots < 256);
    }

    /// This isolates native View/fragment structural publication, not the
    /// complete Window Frame or the Scene operation splice itself.
    #[test]
    #[ignore = "manual native structural boundary scaling benchmark"]
    fn sparse_view_structure_scaling() {
        use std::time::Instant;
        for count in [1024usize, 4096, 16384, 65536, 262144] {
            let mut old = structural_leaf_frame(count, 1);
            warm_structure(&mut old);
            let stable_key = count as u64;
            let stable_id = old.view_retentions[&stable_key];
            let mut timings = Vec::with_capacity(64);
            let mut max_slot_projections = 0;
            let mut max_view_projections = 0;
            let mut max_fragment_projections = 0;
            let mut max_fragment_certified_records = 0;
            for iteration in 0..68u64 {
                let (removed, entering) = if iteration % 2 == 0 { (4,5) } else { (5,4) };
                let mut replacement = structural_leaf_frame(entering, 1_000_000 + iteration*8);
                let edits = [(33..33+removed, 0..entering)];
                let plan = RecordSplicePlan::new(old.view_retention_records.len(), entering, &edits).unwrap();
                let target = crate::scene::Scene::from_operations_fixture(
                    old.scene().paint_operations.with_spliced_ranges(
                        &replacement.scene().paint_operations, &edits).unwrap(),
                );
                let started = Instant::now();
                let candidate = ViewStructureSplice::prepare(&mut old, &replacement,
                    &plan, &plan, &plan, &target, &[], &[], &[]).unwrap();
                assert!(candidate.slots.highest_retained_projection.is_none_or(|rank| rank < 128));
                assert!(candidate.highest_retained_projection.is_none_or(|rank| rank < 128));
                assert!(candidate.fragments.highest_retained_projection.is_none_or(|rank| rank < 128));
                if iteration >= 4 {
                    max_slot_projections = max_slot_projections.max(candidate.slots.projected_slots);
                    max_view_projections = max_view_projections.max(candidate.projected_slots);
                    max_fragment_projections = max_fragment_projections.max(candidate.fragments.projected_segments);
                    max_fragment_certified_records = max_fragment_certified_records.max(old.retained_scene_segments.structural_work().certified_records);
                }
                drop(candidate.adopt(&mut old, &mut replacement));
                let elapsed = started.elapsed().as_nanos();
                old.painter.scene = target;
                if iteration >= 4 { timings.push(elapsed); }
                assert_eq!(old.view_retentions[&stable_key], stable_id);
            }
            timings.sort_unstable();
            let percentile = |p: usize| timings[(timings.len()*p).div_ceil(100)-1];
            eprintln!("views={count} max_slot_projections={max_slot_projections} max_view_projections={max_view_projections} max_fragment_projections={max_fragment_projections} max_fragment_certified_records={max_fragment_certified_records} p50_ns={} p95_ns={} p99_ns={}",
                percentile(50), percentile(95), percentile(99));
        }
    }

    #[test]
    fn retained_root_paint_coordinates_follow_identity_without_rewriting_side_streams() {
        let mut mouse = MouseListenerStore::default();
        for _ in 0..8 {
            mouse.push(crate::window::hitbox::MouseListener::new::<crate::MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        use crate::scene::{PaintOperation, Scene};
        use crate::{Primitive, Quad};
        let mut source = Scene::default();
        for _ in 0..8 {
            source.paint_operations.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        }
        let start = PaintIndex { scene_index: 4, mouse_listeners_index: 2, ..Default::default() };
        let end = PaintIndex { scene_index: 7, mouse_listeners_index: 5, ..Default::default() };
        let stored = RetainedPaintRange::capture(&source, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), start.clone()..end.clone()).unwrap();
        let empty = RetainedPaintRange::capture(&source, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), start.clone()..start.clone()).unwrap();
        assert!(stored.resolve(&source, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()) == Some(start.clone()..end.clone()));
        source.paint_operations.finish();
        let target = Scene::from_operations_fixture(
            source.paint_operations.with_spliced_ranges(
                &source.paint_operations, &[(1..1, 0..2)],
            ).unwrap(),
        );
        assert_eq!(stored.scene_range(&target), Some(6..9));
        assert_eq!(empty.scene_range(&target), Some(6..6));
        let projected = stored.resolve(&target, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()).unwrap();
        assert_eq!(projected.start.mouse_listeners_index, 2);
        assert_eq!(projected.end.mouse_listeners_index, 5);
        assert!(stored.project(&target, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), projected).unwrap() == stored);
        let removed = Scene::from_operations_fixture(
            source.paint_operations.with_spliced_ranges(
                &source.paint_operations, &[(4..7, 0..0)],
            ).unwrap(),
        );
        assert!(stored.resolve(&removed, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()).is_none());
    }

    #[test]
    fn single_operation_retained_paint_span_reuses_coordinates_after_prefix_edit() {
        let mut mouse = MouseListenerStore::default();
        for _ in 0..8 {
            mouse.push(crate::window::hitbox::MouseListener::new::<crate::MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        use crate::scene::{PaintOperation, Scene};
        use crate::{Primitive, Quad};
        let mut source = Scene::default();
        for _ in 0..8 {
            source.paint_operations.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        }
        let start = PaintIndex { scene_index: 4, mouse_listeners_index: 2, ..Default::default() };
        let end = PaintIndex { scene_index: 5, mouse_listeners_index: 3, ..Default::default() };
        let stored = RetainedPaintRange::capture(&source, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), start..end).unwrap();
        source.paint_operations.finish();
        let shifted = Scene::from_operations_fixture(
            source.paint_operations.with_spliced_ranges(
                &source.paint_operations, &[(1..1, 0..2)],
            ).unwrap(),
        );
        assert_eq!(stored.scene_range(&shifted), Some(6..7));
        let resolved = stored.resolve(&shifted, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()).unwrap();
        assert_eq!(resolved.start.mouse_listeners_index, 2);
        assert_eq!(resolved.end.mouse_listeners_index, 3);
        assert!(stored.project(&shifted, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), resolved).unwrap() == stored);
        let replaced = Scene::from_operations_fixture(
            source.paint_operations.with_spliced_ranges(
                &source.paint_operations, &[(4..5, 0..1)],
            ).unwrap(),
        );
        assert!(stored.resolve(&replaced, &StateAccessLog::default(), &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()).is_none());
    }

    #[test]
    fn retained_paint_mouse_span_follows_native_callback_prefix_edit() {
        let scene = crate::scene::Scene::default();
        let states = StateAccessLog::default();
        let mut mouse = MouseListenerStore::default();
        for _ in 0..8 {
            mouse.push(crate::window::hitbox::MouseListener::new::<crate::MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        let paint = PaintIndex { mouse_listeners_index: 3, ..Default::default() }
            ..PaintIndex { mouse_listeners_index: 6, ..Default::default() };
        let stored = RetainedPaintRange::capture(&scene, &states, &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), paint).unwrap();
        let mut target = MouseListenerStore::default();
        target.share_boundary_replacement(&mouse, 0..2);
        target.share_boundary(&mouse, 0..8);
        let resolved = stored.resolve(&scene, &states, &target, &InputHandlerStore::default(), TextAccessContext::fixture()).unwrap();
        assert_eq!(resolved.start.mouse_listeners_index..resolved.end.mouse_listeners_index, 5..8);
        assert!(stored.project(&scene, &states, &target, &InputHandlerStore::default(), TextAccessContext::fixture(), resolved).unwrap() == stored);
    }

    #[test]
    fn retained_paint_ime_span_survives_variable_prefix_edits_without_rewriting() {
        let scene = crate::scene::Scene::default();
        let states = StateAccessLog::default();
        let mouse = MouseListenerStore::default();
        let text = TextAccessContext::fixture();
        let mut old = InputHandlerStore::default();
        let mut fresh = InputHandlerStore::default();
        for _ in 0..16 { old.push(None); }
        for _ in 0..5 { fresh.push(None); }
        let start = PaintIndex { input_handlers_index: 9, ..Default::default() };
        let end = PaintIndex { input_handlers_index: 13, ..Default::default() };
        let stored = RetainedPaintRange::capture(&scene, &states, &mouse, &old, text, start.clone()..end).unwrap();
        let empty = RetainedPaintRange::capture(&scene, &states, &mouse, &old, text, start.clone()..start).unwrap();
        for count in [5usize, 0] {
            let plan = RecordSplicePlan::new(16, 5, &[(2..4, 0..count)]).unwrap();
            let target = old.with_spliced_records(&fresh, &plan).unwrap();
            let resolved = stored.resolve(&scene, &states, &mouse, &target, text).unwrap();
            assert_eq!(resolved.start.input_handlers_index..resolved.end.input_handlers_index, 7+count..11+count);
            assert!(stored.project(&scene, &states, &mouse, &target, text, resolved).unwrap() == stored);
            assert_eq!(empty.ime_span(&target), Some(7+count..7+count));
        }
        let plan = RecordSplicePlan::new(16, 5, &[(9..13, 0..4)]).unwrap();
        let target = old.with_spliced_records(&fresh, &plan).unwrap();
        assert!(stored.ime_span(&target).is_none(), "equal length is not owner identity");
    }

    #[test]
    fn retained_phase_ranges_preserve_state_descriptors_on_prefix_edit() {
        let mut mouse = MouseListenerStore::default();
        for _ in 0..8 {
            mouse.push(crate::window::hitbox::MouseListener::new::<crate::MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        let scene = crate::scene::Scene::default();
        let mut old = StateAccessLog::default();
        for _ in 0..32 { old.push(None); }
        let pre = PrepaintStateIndex { accessed_element_states_index: 8, hitboxes_index: 2, ..Default::default() }
            ..PrepaintStateIndex { accessed_element_states_index: 12, hitboxes_index: 4, ..Default::default() };
        let paint = PaintIndex { accessed_element_states_index: 20, mouse_listeners_index: 3, ..Default::default() }
            ..PaintIndex { accessed_element_states_index: 24, mouse_listeners_index: 7, ..Default::default() };
        let hitboxes = fixture_hitboxes(8);
        let dispatch = fixture_dispatch();
        let pre = RetainedPrepaintRange::capture(&old, &hitboxes, &dispatch, TextAccessContext::fixture(), pre).unwrap();
        let paint = RetainedPaintRange::capture(&scene, &old, &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), paint).unwrap();
        old.freeze();
        let mut incoming = StateAccessLog::default();
        for _ in 0..3 { incoming.push(None); }
        incoming.freeze();
        let plan = RecordSplicePlan::new(32, 3, &[(1..2, 0..3)]).unwrap();
        let target = old.with_spliced_records(&incoming, &plan).unwrap();
        let next_pre = pre.resolve(&target, &hitboxes, &dispatch, TextAccessContext::fixture()).unwrap();
        let next_paint = paint.resolve(&scene, &target, &mouse, &InputHandlerStore::default(), TextAccessContext::fixture()).unwrap();
        assert_eq!(next_pre.start.accessed_element_states_index..next_pre.end.accessed_element_states_index, 10..14);
        assert_eq!(next_paint.start.accessed_element_states_index..next_paint.end.accessed_element_states_index, 22..26);
        assert_eq!(next_pre.start.hitboxes_index, 2);
        assert_eq!(next_paint.end.mouse_listeners_index, 7);
        assert!(RetainedPrepaintRange::capture(&target, &hitboxes, &dispatch, TextAccessContext::fixture(), next_pre).unwrap() == pre);
        assert!(paint.project(&scene, &target, &mouse, &InputHandlerStore::default(), TextAccessContext::fixture(), next_paint).unwrap() == paint);
    }

    #[test]
    fn variable_prefix_edits_prune_certified_view_suffix_with_relative_input_spans() {
        use super::super::frame::BoundaryIndexSplices;
        const N: usize = 4096;
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        old.hitboxes = fixture_hitboxes(N);
        let root = old.dispatch_tree.push_node();
        old.dispatch_tree.set_view_id(EntityId::from(1_u64));
        for i in 0..N {
            old.dispatch_tree.push_node();
            old.dispatch_tree.set_view_id(EntityId::from((i + 2) as u64));
            old.dispatch_tree.pop_node();
        }
        old.dispatch_tree.pop_node();
        old.dispatch_tree.freeze();
        let text = TextAccessContext::fixture();
        let paint = RetainedPaintRange::capture(old.scene(), &old.accessed_element_states,
            &old.mouse_listeners, &old.input_handlers, text, PaintIndex::default()..PaintIndex::default()).unwrap();
        for i in 0..N {
            let mut stored = record(i+1..i+1);
            stored.prepaint_range = RetainedPrepaintRange::capture(
                &old.accessed_element_states, &old.hitboxes, &old.dispatch_tree, text,
                PrepaintStateIndex { hitboxes_index: i, dispatch_tree_index: i+1, ..Default::default() }
                ..PrepaintStateIndex { hitboxes_index: i+1, dispatch_tree_index: i+2, ..Default::default() },
            ).unwrap();
            stored.paint_range = paint.clone();
            old.view_retention_records.push(ViewRecordSlot {
                key: (i+2) as u64, owner: EntityId::from((i+2) as u64), record: Some(stored),
            });
        }
        let mut warm_visits = 0;
        old.view_retention_records.visit_boundary_proven(
            |slots, left, right| BoundaryRecordProof::views(&old, text, slots, left, right),
            |proof| matches!(proof, BoundaryRecordProof::Views(_)),
            |_, _| { warm_visits += 1; Some(()) },
        ).unwrap();
        assert_eq!(warm_visits, 0, "complete initial coverage must be certified");
        let saved = old.view_retention_records[N-1].record.as_ref().unwrap().prepaint_range.clone();

        // Both a positive and a negative rank delta must preserve all
        // suffix identities. Only the edit and its native owner paths
        // may require per-record validation.
        for entering in [5usize, 0] {
            let incoming_hitboxes = fixture_hitboxes(entering);
            let mut incoming_dispatch = DispatchTree::new(keymap.clone(), actions.clone());
            for _ in 0..entering {
                incoming_dispatch.push_node();
                incoming_dispatch.pop_node();
            }
            incoming_dispatch.freeze();
            let hitboxes = RecordSplicePlan::new(N, entering, &[(10..12, 0..entering)]).unwrap();
            let dispatch = RecordSplicePlan::new(N+1, entering, &[(11..13, 0..entering)]).unwrap();
            let target_hitboxes = old.hitboxes.with_spliced_records(&incoming_hitboxes, &hitboxes).unwrap();
            let target_dispatch = old.dispatch_tree.with_spliced_records(&incoming_dispatch, &dispatch, root).unwrap();
            let unchanged = RecordSplicePlan::new(0, 0, &[]).unwrap();
            let maps = BoundaryIndexSplices {
                scene: &unchanged, hitboxes: &hitboxes, states: &unchanged, state_prepaint_edits: None,
                dispatch: &dispatch, mouse: &unchanged, ime: &unchanged,
                text: Some((0, &unchanged, &unchanged)), text_prepaint_edits: None,
            };
            let mut visited = 0;
            old.view_retention_records.visit_boundary_proven(
                |slots, left, right| BoundaryRecordProof::views(&old, text, slots, left, right),
                |proof| match proof {
                    BoundaryRecordProof::Empty => true,
                    BoundaryRecordProof::Views(coverage) => coverage.preserved(
                        &old, old.scene(), &old.accessed_element_states, &old.mouse_listeners, &old.input_handlers,
                        &target_hitboxes, &target_dispatch, &maps, text, &[root.0],
                    ).is_some(),
                    _ => false,
                },
                |_, _| { visited += 1; Some(()) },
            ).unwrap();
            assert!(visited < N / 4, "stable suffix must not be enumerated");
            let resolved = saved.resolve(&old.accessed_element_states, &target_hitboxes, &target_dispatch, text).unwrap();
            assert_eq!(resolved.start.hitboxes_index..resolved.end.hitboxes_index, N-3+entering..N-2+entering);
            assert_eq!(resolved.start.dispatch_tree_index..resolved.end.dispatch_tree_index, N-2+entering..N-1+entering);
            assert!(RetainedPrepaintRange::capture(&old.accessed_element_states, &target_hitboxes, &target_dispatch,
                text, resolved).unwrap() == saved);
        }
    }

    #[test]
    fn stored_layout_accesses_follow_structural_edits_without_descriptor_writes() {
        let mut old = StateAccessLog::default();
        for _ in 0..128 { old.push(None); }
        old.freeze();
        let mut replacement = StateAccessLog::default();
        for _ in 0..3 { replacement.push(None); }
        replacement.freeze();
        let mut ranges = StateAccessBlocks::from_range(40..45);
        ranges.push(90..92);
        let stored = StoredStateAccessBlocks::capture(&old, &ranges).unwrap();
        let plan = RecordSplicePlan::new(128, 3, &[(10..11, 0..3)]).unwrap();
        let target = old.with_spliced_records(&replacement, &plan).unwrap();
        assert!(stored.preserved_by(&old, &target, &plan).is_some());
        let mut expected = StateAccessBlocks::from_range(42..47);
        expected.push(92..94);
        assert_eq!(stored.resolve(&target), Some(expected));
        let replace = RecordSplicePlan::new(128, 3, &[(40..43, 0..3)]).unwrap();
        let invalid = old.with_spliced_records(&replacement, &replace).unwrap();
        assert!(stored.preserved_by(&old, &invalid, &replace).is_none());
        assert!(stored.resolve(&invalid).is_none());
    }

    #[test]
    fn coordinate_adoption_keeps_view_identity_and_clean_claims() {
        let mut record = record(2..4);
        let mut log = StateAccessLog::default();
        log.push(None);
        log.push(None);
        record.layout_state_range = StoredStateAccessBlocks::capture(&log, &StateAccessBlocks::from_range(1..2)).unwrap();
        let state_identity = record.layout_state_range.clone();
        let context = record.context.clone();
        let old_claims = record.layout_claims.clone();
        let hitboxes = fixture_hitboxes(3);
        let dispatch = fixture_dispatch();
        let mut update = BoundaryViewUpdate {
            slot: 1,
            prepaint: Some(RetainedPrepaintRange::capture(&log, &hitboxes, &dispatch, TextAccessContext::fixture(), PrepaintStateIndex::default()..PrepaintStateIndex {
                hitboxes_index: 3,
                ..Default::default()
            }).unwrap()),
            paint: Some(RetainedPaintRange::fixture(PaintIndex::default()..PaintIndex {
                scene_index: 4,
                ..Default::default()
            })),
            claims: None,
        };
        update.adopt(&mut record);
        assert!(Rc::ptr_eq(&record.context, &context));
        assert_eq!(Rc::strong_count(&context), 2);
        assert_eq!(record.layout_claims, old_claims);
        assert_eq!(record.descendant_count, 2);
        assert_eq!(record.scene_segments, RecordSpan::Fixture(5..7));
        assert!(record.splice_safe);
        assert_eq!(record.prepaint_range.hitbox_span(&hitboxes), Some(0..3));
        assert_eq!(record.paint_range.scene_range(&crate::scene::Scene::default()).unwrap().end, 4);
        assert_eq!(record.layout_state_range, state_identity);
        assert_eq!(record.layout_state_range.resolve(&log), Some(StateAccessBlocks::from_range(1..2)));

        update.claims = Some(LayoutClaimBlocks::request(6..9));
        update.adopt(&mut record);
        assert_eq!(record.layout_claims, LayoutClaimBlocks::request(6..9));
        assert_eq!(update.claims.as_ref(), Some(&old_claims));
        assert!(!record.splice_safe);
        assert!(Rc::ptr_eq(&record.context, &context));
    }
}

/// Where the view's own record is inserted once it has painted.
pub(crate) struct ViewRetentionSlot(usize);

impl Window {
    pub(crate) fn splice_context_supported(&self) -> bool {
        #[cfg(any(feature = "inspector", debug_assertions))]
        if self.inspector_enabled() {
            return false;
        }
        self.image_cache_stack.is_empty() && self.scene_animation.is_none()
    }

    pub(crate) fn splice_paint_context_matches(&self, context: &RetainedPaintContext) -> bool {
        self.splice_context_supported() && self.retained_paint_context_matches(context)
    }

    /// Keep a weak view handle, so a committed frame does not extend entity lifetimes.
    pub(crate) fn capture_view_rebuild(
        &mut self,
        view: &crate::AnyView,
        application_id: Option<&GlobalElementId>,
    ) -> Option<Rc<ViewRebuild>> {
        Some(Rc::new(ViewRebuild {
            view: view.downgrade(),
            application_id: application_id?.clone(),
            parent_layout_key: crate::fast::layout_key::parent_layout_key(self),
            layout: self.shared_view_context(),
            splice_supported: self.splice_context_supported(),
            passive: None, column: None,
        }))
    }

    /// Whether a view may be drawn again from the committed frame at all.
    ///
    /// The per-view dirty scope already carries every dependency edge: a notified view, a view
    /// that read an entity whose generation moved, and a traversal ancestor on the path to either
    /// are all in it.
    pub(crate) fn view_retention_eligible(&self, view_id: EntityId, cx: &App) -> bool {
        !cfg!(gpui_hot_reload)
            && !self.force_view_cache_refresh
            // Movement repositions the preview, not the underlying application. Drag-over
            // listeners still notify owners on target transitions; model writes remain dirty.
            && self.committed_drag.as_ref().is_none_or(|drag| drag.preview != view_id)
            && !self.is_inspector_picking(cx)
            && self.view_dirty_scope(view_id).is_none()
    }

    /// Walk retained records in prepaint order. Only directly dirty views
    /// become gaps; traversal ancestors remain open around their descendants.
    pub(super) fn splice_subtrees(&self, anchor: &RetainedViewRecord, anchor_index: usize) -> Option<Vec<(usize, Option<ViewDirtyScope>)>> {
        let table = &self.rendered_frame.view_retention_records;
        let anchor_nested = anchor.nested_span(anchor_index)?;
        if !table.contains_range(&anchor_nested) { return None; }
        let entries = table.range(anchor_nested.clone());
        let mut owners = FxHashSet::default();
        let mut ancestors = smallvec::SmallVec::<[usize; 8]>::new();
        let mut result = Vec::new();
        let mut skip_until = anchor_nested.start;
        let mut skipped_clean = false;
        for (offset, entry) in entries.enumerate() {
            let record = entry.record.as_ref()?;
            let rebuild = record.rebuild.as_ref()?;
            let owner = rebuild.view.entity_id();
            let index = anchor_nested.start + offset;
            let nested = record.nested_span(index)?;
            while ancestors.last().is_some_and(|end| *end == index) { ancestors.pop(); }
            if ancestors.last().is_some_and(|end| nested.end > *end)
                || !owners.insert(owner)
                || self.rendered_frame.view_record_position(entry.key) != Some(index)
                || nested.end > anchor_nested.end
            {
                return None;
            }
            if !nested.is_empty() { ancestors.push(nested.end); }

            // Validate every record, but plan only the outermost clean/direct
            // subtrees. Descendants of a clean subtree must also be clean;
            // descendants of a direct gap will be rebuilt with that gap.
            if index < skip_until {
                if skipped_clean && self.view_dirty_scope(owner).is_some() {
                    return None;
                }
                continue;
            }
            let scope = self.view_dirty_scope(owner);
            if scope.is_some() && !rebuild.splice_supported {
                return None;
            }
            result.push((index, scope));
            if scope != Some(ViewDirtyScope::TraversalAncestor) {
                skip_until = nested.end;
                skipped_clean = scope.is_none();
            }
        }
        // A missing dirty descendant is not evidence that the traversal
        // ancestor can be retained. Fall back instead of losing invalidation.
        let mut next_dirty = None;
        for &(index, scope) in result.iter().rev() {
            match scope {
                Some(ViewDirtyScope::Direct) => next_dirty = Some(index),
                Some(ViewDirtyScope::TraversalAncestor) => {
                    let end = table[index].record.as_ref()?.nested_span(index)?.end;
                    if next_dirty.is_none_or(|dirty| dirty >= end) {
                        return None;
                    }
                }
                None => {}
            }
        }
        next_dirty.map(|_| result)
    }

    /// Reserve the entire clean subtree in the candidate table at its new
    /// prepaint position. Its actual records are installed during paint.
    pub(super) fn reserve_spliced_clean(
        &mut self, key: u64, record: &RetainedViewRecord, source_index: usize,
    ) -> (ViewRetentionSlot, Range<usize>) {
        let owner = record.rebuild.as_ref().expect("validated clean subtree").view.entity_id();
        let slot = self.reserve_view_retention(key, owner);
        self.next_frame.view_retention_records.extend(
            self.rendered_frame.view_retention_records.range(record.nested_span(source_index).expect("validated clean subtree")).map(|entry| {
                ViewRecordSlot { key: entry.key, owner: entry.owner, record: None }
            }),
        );
        let nested = self.finish_view_retention_scope(&slot);
        (slot, nested)
    }

    /// Replay an admitted view and carry its authoritative fragment bounds
    /// into the active paint scope. The replay may rebind draw order, but
    /// plain primitives preserve visual geometry as long as none were dropped.
    pub(crate) fn replay_retained_view_paint(
        &mut self,
        owner: EntityId,
        source: &RetainedViewRecord,
    ) {
        let range = source.paint_range.start.scene_index..source.paint_range.end.scene_index;
        let start = self.next_frame.painter.len();
        let bounds = if !self.view_bounds_stack.is_empty()
            && !self.next_frame.painter.is_capturing_blur()
            && self.rendered_frame.scene().can_reuse_range_bounds(range.clone())
        {
            source.own_scene_segment(owner, &self.rendered_frame.retained_scene_segments, self.rendered_frame.scene(), range.clone(), source.scene_segments.end)
                .map(|segment| segment.bounds)
        } else {
            None
        };
        self.replay_validated_paint(source.paint_range.clone());
        let end = self.next_frame.painter.len();
        if let Some(bounds) = bounds
            && end - start == range.len()
        {
            // In test builds compare the carried geometry with the reference
            // scanner; release replay pays no additional primitive traversal.
            #[cfg(test)]
            assert_eq!(self.next_frame.scene().bounds_for_range(start..end), Some(bounds));
            self.fold_view_bounds(start..end, Some(bounds));
        }
    }

    /// A clean subtree's own damage entry is emitted after its descendant
    /// record is committed. Unlike ordinary view replay, no wrapper is painted
    /// here, so the original own entry must also be carried.
    pub(super) fn commit_spliced_clean(
        &mut self, slot: &ViewRetentionSlot, nested: Range<usize>,
        source: &RetainedViewRecord, source_index: usize, claims: LayoutClaimBlocks,
        prepaint: Range<PrepaintStateIndex>, paint: Range<PaintIndex>,
        states: StateAccessBlocks,
    ) {
        let owner = source.rebuild.as_ref().expect("admitted clean subtree").view.entity_id();
        let old_scene = source.paint_range.start.scene_index..source.paint_range.end.scene_index;
        let new_scene = paint.start.scene_index..paint.end.scene_index;
        let own = source.own_scene_segment(owner, &self.rendered_frame.retained_scene_segments, self.rendered_frame.scene(), old_scene.clone(), source.scene_segments.end).cloned();
        let scene_segments_start = self.next_frame.retained_scene_segments.len();
        self.commit_view_retention(slot, RetainedViewRecord {
            layout_root: source.layout_root, layout_claims: claims,
            prepaint_range: prepaint, paint_range: paint, bounds: source.bounds,
            layout_geometry: source.layout_geometry,
            context: source.context.clone(), rebuild: source.rebuild.clone(),
            splice_safe: source.splice_safe, descendant_count: nested.len(),
            scene_segments: scene_segments_start..self.next_frame.retained_scene_segments.len(),
            layout_state_range: states,
        }, Some((source, source_index)));
        if let Some(own) = own {
            if let Some(range) = own.scene_range(self.rendered_frame.scene())
                .and_then(|range| rebase_span(&range, &old_scene, &new_scene))
            {
                self.next_frame.record_retained_scene_segment(own.entity_id, own.bounds, range);
            }
        }
    }

    /// Claims the committed layout of `key` and returns its record, or `None` when the view has to
    /// be built.
    ///
    /// The returned record is the one admitted for this frame. Callers that decide against reuse
    /// later must release it with [`Window::release_retained_view`].
    pub(crate) fn admit_retained_view(
        &mut self,
        key: u64,
        view_id: EntityId,
        application_id: Option<&GlobalElementId>,
        cx: &App,
    ) -> Option<(RetainedViewRecord, LayoutClaimBlocks, usize)> {
        macro_rules! miss {
            ($reason:ident) => {{
                #[cfg(feature = "bench-support")]
                crate::diagnostics::retention_miss::record(crate::diagnostics::retention_miss::Miss::$reason);
                return None;
            }};
        }
        if !self.view_retention_eligible(view_id, cx) { miss!(ViewIneligible); }
        let Some(index) = self.rendered_frame.view_record_position(key) else {
            miss!(ViewMissing);
        };
        let Some(record) = self.rendered_frame.view_retention_records.get(index)
            .and_then(|slot| slot.record.as_ref()) else { miss!(ViewMissing); };
        let Some(rebuild) = record.rebuild.as_ref() else { miss!(ViewNoRebuild); };
        if rebuild.view.entity_id() != view_id
            || crate::fast::layout_key::parent_layout_key(self) != rebuild.parent_layout_key
            || Some(&rebuild.application_id) != application_id
            || rebuild.splice_supported != self.splice_context_supported()
            || !self.retained_paint_context_matches(&rebuild.layout)
        {
            miss!(ViewContext);
        }
        if record.prepaint_range.side.start.deferred_draws_index != record.prepaint_range.side.end.deferred_draws_index
            || record.prepaint_range.side.start.tooltips_index != record.prepaint_range.side.end.tooltips_index
            || !record.nested_span(index).is_some_and(|span| self.rendered_frame.view_retention_records.contains_range(&span))
        {
            miss!(ViewRecords);
        }
        let Some(record) = record.resolved(&self.rendered_frame, self.text_system.text_accesses(TextAccessSource::Committed)) else { miss!(ViewRecords); };
        let Some(claims) = self.layout_engine
            .as_mut()
            .expect("layout engine is installed while a frame is drawn")
            .try_keep_retained(&record.layout_claims, record.layout_root) else {
            miss!(ViewLayoutClaims);
        };
        Some((record, claims, index))
    }

    /// Gives the admitted layout back so the view can be built normally.
    pub(crate) fn release_retained_view(&mut self, claims: &LayoutClaimBlocks) {
        self.layout_engine
            .as_mut()
            .expect("layout engine is installed while a frame is drawn")
            .release_kept(claims);
    }

    /// The admitted record still describes this view's inherited context.
    pub(crate) fn retained_view_context_matches(
        &mut self,
        record: &RetainedViewRecord,
        bounds: Bounds<Pixels>,
    ) -> bool {
        // Layout admission precedes Prepaint. An animation binding change
        // can install a scoped replay barrier after that admission; check
        // it again before replaying the old hitboxes and Paint operations.
        !self.force_view_cache_refresh
            && record.bounds == bounds
            && self.retained_paint_context_matches(&record.context)
            && self.view_layout_geometry(record.layout_root) == Some(record.layout_geometry)
    }

    /// Only a fully passive leaf can move without replaying absolute input or scene coordinates.
    pub(crate) fn movable_view<'a>(
        &self, record: &'a RetainedViewRecord, context: &RetainedPaintContext, cx: &App,
    ) -> Option<&'a crate::PassiveView> {
        let passive = record.rebuild.as_ref()?.passive.as_deref()?;
        let before = &record.prepaint_range;
        if self.force_view_cache_refresh || !record.splice_safe || record.context.as_ref() != context
            || record.descendant_count != 0 || !record.scene_segments.is_empty()
            || before.start.hitboxes_index != before.end.hitboxes_index
            || self.has_scroll_view(crate::fast::layout_key::prepaint_layout_key(self)?)
            || self.debug_visualization(cx).show_layout_bounds || self.debug_visualization(cx).show_element_updates
        {
            return None;
        }
        Some(passive)
    }

    /// Copies the committed prepaint and paint ranges, returning the new prepaint range.
    ///
    /// Both ranges are validated before anything is moved, so a failure leaves the frame as it
    /// was and the caller builds the view normally.
    pub(crate) fn reuse_retained_view_prepaint(
        &mut self,
        record: &RetainedViewRecord,
        source_index: usize,
    ) -> Option<Range<PrepaintStateIndex>> {
        let nested = record.nested_span(source_index)?;
        if !self.rendered_frame.view_retention_records.contains_range(&nested)
            || !self.can_reuse_prepaint(&record.prepaint_range)
            || !self.can_reuse_paint(&record.paint_range)
        {
            return None;
        }
        let start = self.prepaint_index();
        self.replay_validated_prepaint(record.prepaint_range.clone());
        let end = self.prepaint_index();
        if record
            .prepaint_range
            .end
            .rebased_from(&record.prepaint_range.start, &start)
            != Some(end.clone())
        {
            // The copied span changed length, so nested records cannot be rebased onto it. The
            // copy itself is positional and still valid; only deeper future reuse is lost.
            log::debug!("gpui retained view prepaint changed length");
        }
        // Reserve nested view positions during prepaint, not paint. Ancestors
        // finish collecting their descendant order before paint begins.
        self.next_frame.view_retention_records.extend(
            self.rendered_frame.view_retention_records.range(nested).map(|slot| {
                ViewRecordSlot { key: slot.key, owner: slot.owner, record: None }
            }),
        );
        Some(start..end)
    }

    /// Marks where this view's element-state accesses start.
    pub(crate) fn begin_view_element_states(&self) -> usize {
        self.next_frame.accessed_element_states.len()
    }

    /// The element states taken since `start`, in access order.
    pub(crate) fn view_layout_state_range(&self, start: usize) -> StateAccessBlocks {
        StateAccessBlocks::from_range(start..self.next_frame.accessed_element_states.len())
    }

    /// Keep state values in the frame map and replay only ownership references.
    pub(crate) fn replay_view_layout_states(&mut self, source: &StateAccessBlocks) -> StateAccessBlocks {
        let start = self.next_frame.accessed_element_states.len();
        for span in source.iter() {
            self.next_frame.accessed_element_states.share(
                &self.rendered_frame.accessed_element_states, span.clone(),
            );
        }
        self.view_layout_state_range(start)
    }

    /// Cancel speculative ownership without moving other owners' offsets.
    pub(crate) fn cancel_view_layout_states(&mut self, blocks: &StateAccessBlocks) {
        for span in blocks.resolve(&self.prebuilt_state_relocations).iter() {
            self.next_frame.accessed_element_states.cancel(span.clone());
        }
    }

    /// Reserves this frame's record position for a view before its subtree runs.
    ///
    /// Positions are allocated in prepaint order, so everything a view prepaints takes a later
    /// position than the view itself and forms one span.
    pub(crate) fn reserve_view_retention(&mut self, key: u64, owner: EntityId) -> ViewRetentionSlot {
        let index = self.next_frame.view_retention_records.len();
        self.next_frame.view_retention_records.push(ViewRecordSlot { key, owner, record: None });
        ViewRetentionSlot(index)
    }

    /// The contiguous descendants this view prepainted, without copying their keys.
    pub(crate) fn finish_view_retention_scope(
        &self,
        slot: &ViewRetentionSlot,
    ) -> Range<usize> {
        slot.0 + 1..self.next_frame.view_retention_records.len()
    }

    pub(crate) fn claim_log_len(&self) -> usize {
        self.layout_engine
            .as_ref()
            .expect("layout engine is installed while a frame is drawn")
            .claim_log_len()
    }

    /// Stores this view's record once its paint range is known.
    pub(crate) fn commit_view_retention(
        &mut self,
        slot: &ViewRetentionSlot,
        mut record: RetainedViewRecord,
        reused: Option<(&RetainedViewRecord, usize)>,
    ) {
        // Root PaintIndex cannot describe a capture-local operation span.
        // Leave a reservation hole rather than publish a false root replay
        // proof. Structural nested capture adoption remains gated.
        if self.next_frame.painter.scroll_capture_index().is_some() {
            return;
        }
        let Some(retained_paint) = RetainedPaintRange::capture(self.next_frame.scene(), &self.next_frame.accessed_element_states, &self.next_frame.mouse_listeners, &self.next_frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Current), record.paint_range.clone()) else { return; };
        let Some(retained_prepaint) = RetainedPrepaintRange::capture(&self.next_frame.accessed_element_states, &self.next_frame.hitboxes, &self.next_frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Current), record.prepaint_range.clone()) else { return; };
        self.layout_engine.as_ref().expect("layout engine installed")
            .resolve_claim_blocks_in_place(&mut record.layout_claims);
        record.layout_claims.normalize();
        record.layout_state_range.resolve_in_place(&self.prebuilt_state_relocations);
        record.layout_state_range.normalize();
        let index = slot.0;
        if let Some((source, source_index)) = reused {
            let source_nested = source.nested_span(source_index).expect("admitted source span");
            let target_nested = record.nested_span(index).expect("reserved destination span");
            let source_slots = self.rendered_frame.view_retention_records.range(source_nested.clone());
            for entry in std::iter::once(&self.next_frame.view_retention_records[index]).chain(source_slots) {
                self.replayed_view_owners.insert(entry.owner);
                self.next_frame.scroll_views.carry(entry.key, &self.rendered_frame.scroll_views);
            }
            let source_scene = source.paint_range.start.scene_index..source.paint_range.end.scene_index;
            let target_scene = record.paint_range.start.scene_index..record.paint_range.end.scene_index;
            for segment in self.rendered_frame.retained_scene_segments.range(source.scene_segments.clone()) {
                if let Some(scene_range) = segment.scene_range(self.rendered_frame.scene())
                    .and_then(|range| rebase_span(&range, &source_scene, &target_scene))
                {
                    self.next_frame.record_retained_scene_segment(segment.entity_id, segment.bounds, scene_range);
                }
            }
            let scene_segments = record.scene_segments.start..self.next_frame.retained_scene_segments.len();
            // The retained leaf has no nested records to remap. Do not
            // build claim/state projection maps only to iterate an empty span.
            if !source_nested.is_empty() && scene_segments.len() == source.scene_segments.len() {
                self.copy_nested_view_records(source, &source_nested, &target_nested, &record.layout_claims, &record.prepaint_range, &record.paint_range, &record.layout_state_range, &scene_segments);
            }
        }
        record.scene_segments.end = self.next_frame.retained_scene_segments.len();
        let fragments = RecordSpan::capture(&self.next_frame.retained_scene_segments, record.scene_segments.clone())
            .expect("committed descendant fragment span");
        let Some(states) = StoredStateAccessBlocks::capture(&self.next_frame.accessed_element_states, &record.layout_state_range) else { return; };
        let record = record.map_coordinates(retained_prepaint, retained_paint, fragments, states);
        let identity = self.next_frame.view_retention_records.identity(index).expect("reserved view slot");
        let entry = &mut self.next_frame.view_retention_records[index];
        register_slot(&mut self.next_frame.view_retentions, entry.key, identity);
        entry.record = Some(record);
    }

    fn copy_nested_view_records(
        &mut self,
        source: &RetainedViewRecord,
        source_nested: &Range<usize>,
        target_nested: &Range<usize>,
        target_claims: &LayoutClaimBlocks,
        target_prepaint: &Range<PrepaintStateIndex>,
        target_paint: &Range<PaintIndex>,
        target_states: &StateAccessBlocks,
        target_scene_segments: &Range<usize>,
    ) {
        let Some(claim_map) = ClaimBlockMap::between(&source.layout_claims, target_claims) else { return; };
        let Some(state_map) = source.layout_state_range.between(target_states) else { return; };
        let source_prepaint_states = source.prepaint_range.start.accessed_element_states_index
            ..source.prepaint_range.end.accessed_element_states_index;
        let target_prepaint_states = target_prepaint.start.accessed_element_states_index
            ..target_prepaint.end.accessed_element_states_index;
        for (offset, entry) in self.rendered_frame.view_retention_records.range(source_nested.clone()).enumerate() {
            let Some(nested) = entry.record.as_ref() else {
                continue;
            };
            let Some(nested_prepaint) = nested.prepaint_range.resolve(&self.rendered_frame.accessed_element_states, &self.rendered_frame.hitboxes, &self.rendered_frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Committed)) else { continue; };
            let Some(prepaint) = rebase_prepaint_range(
                &nested_prepaint,
                &source.prepaint_range,
                target_prepaint,
            ).and_then(|range| RetainedPrepaintRange::capture(&self.next_frame.accessed_element_states, &self.next_frame.hitboxes, &self.next_frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Current), range)) else {
                continue;
            };
            let Some(nested_paint) = nested.paint_range.resolve(self.rendered_frame.scene(), &self.rendered_frame.accessed_element_states, &self.rendered_frame.mouse_listeners, &self.rendered_frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Committed)) else { continue; };
            let Some(paint) = rebase_paint_range(&nested_paint, &source.paint_range, target_paint)
                .and_then(|paint| RetainedPaintRange::capture(self.next_frame.scene(), &self.next_frame.accessed_element_states, &self.next_frame.mouse_listeners, &self.next_frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Current), paint))
            else {
                continue;
            };
            let mut layout_states = StateAccessBlocks::default();
            let mut valid_states = true;
            let Some(source_states) = nested.layout_state_range.resolve(&self.rendered_frame.accessed_element_states) else { continue; };
            for span in source_states.iter() {
                let mut mapped = StateAccessBlocks::default();
                if state_map.project_range(span, true, |range| mapped.push(range)).is_some() {
                    for range in mapped.iter() { layout_states.push(range.clone()); }
                } else if let Some(range) = rebase_span(span, &source_prepaint_states, &target_prepaint_states) {
                    layout_states.push(range);
                } else {
                    valid_states = false;
                    break;
                }
            }
            if !valid_states { continue; }
            layout_states.normalize();
            let Some(layout_states) = StoredStateAccessBlocks::capture(&self.next_frame.accessed_element_states, &layout_states) else { continue; };
            let Some(source_descendants) = nested.nested_span(source_nested.start + offset) else {
                continue;
            };
            let Some(descendants) = rebase_span(&source_descendants, source_nested, target_nested) else {
                continue;
            };
            let Some(mut layout_claims) = claim_map.project(&nested.layout_claims, true) else {
                continue;
            };
            layout_claims.normalize();
            let Some(scene_segments) = nested.scene_segments.resolve(&self.rendered_frame.retained_scene_segments)
                .and_then(|range| rebase_span(&range, &source.scene_segments, target_scene_segments))
                .and_then(|range| RecordSpan::capture(&self.next_frame.retained_scene_segments, range))
            else { continue; };
            let index = target_nested.start + offset;
            let identity = self.next_frame.view_retention_records.identity(index).expect("reserved nested view slot");
            let entry = &mut self.next_frame.view_retention_records[index];
            register_slot(&mut self.next_frame.view_retentions, entry.key, identity);
            entry.record = Some(RetainedViewRecord {
                    prepaint_range: prepaint,
                    paint_range: paint,
                    layout_state_range: layout_states,
                    descendant_count: descendants.len(),
                    scene_segments,
                    layout_claims,
                    layout_root: nested.layout_root,
                    bounds: nested.bounds,
                    layout_geometry: nested.layout_geometry,
                    context: nested.context.clone(),
                    rebuild: nested.rebuild.clone(),
                    splice_safe: nested.splice_safe,
            });
        }
    }
}

fn rebase_span(range: &Range<usize>, source: &Range<usize>, target: &Range<usize>) -> Option<Range<usize>> {
    if range.start > range.end || range.start < source.start || range.end > source.end {
        return None;
    }
    let start = target.start.checked_add(range.start - source.start)?;
    let end = target.start.checked_add(range.end - source.start)?;
    (end <= target.end).then_some(start..end)
}


