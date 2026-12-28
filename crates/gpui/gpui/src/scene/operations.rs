//! Ordered Paint storage; shared payloads do not retain earlier Scenes.
use super::{DrawOrder, PaintOperation, PaintOperationRef, operation_page::{OperationPage, SparePrimitives}};
use crate::{Bounds, ScaledPixels};
use std::{
    ops::Range,
    sync::{Arc, atomic::{AtomicU64, Ordering}},
};

#[cfg(test)]
mod tests;

// An occurrence owns a logical coordinate space independent of its
// physical OperationPage. Only new occurrences allocate a serial; extending
// a fresh tail needs no atomic operation. Splits preserve relative offsets.
static NEXT_OPERATION_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct OperationIdentity {
    instance: u64,
    offset: usize,
}

impl OperationIdentity {
    fn new() -> Self {
        let instance = NEXT_OPERATION_INSTANCE.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        }).expect("logical operation instance overflow");
        Self { instance, offset: 0 }
    }

    fn advance(self, count: usize) -> Self {
        Self { offset: self.offset.checked_add(count).expect("operation identity offset overflow"), ..self }
    }
}

/// Explicit affinity for a zero-length checkpoint. Stream edges remain
/// edges; an operation anchor follows its retained logical occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SceneBoundaryAffinity {
    // Production checkpoints attach to their predecessor; tests also exercise forward affinity.
    #[cfg(test)]
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SceneBoundaryAnchor {
    Start,
    #[cfg(test)]
    End,
    #[cfg(test)]
    Before(OperationIdentity),
    After(OperationIdentity),
}

/// A coordinate descriptor, not a proof that interior paint is unchanged.
/// Both endpoint identities must still delimit exactly the recorded length.
/// Structural admission must independently certify the interior.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RelativeSceneSpan {
    NonEmpty { first: OperationIdentity, last: OperationIdentity, len: usize },
    Empty(SceneBoundaryAnchor),
}

#[derive(Clone)]
struct Segment {
    owner: Arc<OperationPage>,
    range: Range<usize>,
    identity_start: OperationIdentity,
}
impl Segment {
    fn identity_at(&self, local: usize) -> OperationIdentity {
        debug_assert!(self.range.contains(&local));
        self.identity_start.advance(local - self.range.start)
    }
}

mod directory;
use directory::SegmentTable;

/// The only ordered operation payload, with immutable retained ranges and new append storage.
#[derive(Default)]
pub(crate) struct Operations {
    segments: SegmentTable,
    pending: OperationPage,
    pending_identity: Option<OperationIdentity>,
    len: usize,
    // Only a newly allocated instance may extend its coordinate space.
    // A shared snapshot or retained slice must never extend an old identity.
    fresh_tail: bool,
}

/// A bounded logical view that can cross allocation boundaries.
#[derive(Clone, Copy)]
pub(crate) struct OperationRange<'a> {
    operations: &'a Operations,
    start: usize,
    end: usize,
}

/// A logical range within one immutable owner. No consumer can access the
/// physical index array, or assume a full enum lives at its address.
#[derive(Clone, Copy, Default)]
pub(crate) struct OperationRun<'a> {
    owner: Option<&'a OperationPage>,
    start: usize,
    end: usize,
}

impl<'a> OperationRun<'a> {
    fn new(owner: &'a OperationPage, range: Range<usize>) -> Self {
        Self { owner: Some(owner), start: range.start, end: range.end }
    }

    pub(crate) fn len(self) -> usize { self.end - self.start }

    fn is_empty(self) -> bool { self.start == self.end }

    pub(super) fn is_scroll_only(self) -> bool {
        !self.is_empty() && self.owner.is_some_and(OperationPage::is_scroll_only)
    }

    pub(crate) fn get(self, index: usize) -> Option<PaintOperationRef<'a>> {
        if index >= self.len() { return None; }
        Some(self.owner?.view(self.start + index))
    }

    pub(crate) fn range(self, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= self.len());
        Self { owner: self.owner, start: self.start + range.start, end: self.start + range.end }
    }

    pub(crate) fn iter(self) -> impl DoubleEndedIterator<Item = PaintOperationRef<'a>> + Clone {
        (self.start..self.end).map(move |index| self.owner.expect("nonempty operation run").view(index))
    }

    pub(super) fn share_quad_run(self, stream: &mut super::PrimitiveStream<super::Quad>) -> bool {
        self.owner.is_some_and(|owner| owner.share_quad_run(self.start..self.end, stream))
    }

    pub(super) fn share_mono_run(self, stream: &mut super::PrimitiveStream<super::MonochromeSprite>) -> bool {
        self.owner.is_some_and(|owner| owner.share_mono_run(self.start..self.end, stream))
    }

    pub(super) fn share_poly_run(self, stream: &mut super::PrimitiveStream<super::PolychromeSprite>) -> bool {
        self.owner.is_some_and(|owner| owner.share_poly_run(self.start..self.end, stream))
    }

    fn same_storage(self, other: OperationRun<'_>) -> bool {
        self.len() == other.len() && self.start == other.start
            && self.owner.zip(other.owner).is_some_and(|(a, b)| std::ptr::eq(a, b))
    }
}

/// Physical page scope tags; no logical Scene rank is persisted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum ScopeChange {
    #[default]
    None,
    DeferredScroll,
    StartBlur,
    EndBlur,
    StartLayer,
    EndLayer,
    // A sparse non-scope event. Nested blur content may own animation
    // bindings even when the outer composite has no animation ID.
    AnimatedDraw,
}

impl ScopeChange {
    pub(super) fn of(operation: PaintOperationRef<'_>) -> Self {
        match operation {
            PaintOperationRef::Primitive(primitive) => {
                if primitive.animation_id().is_some() || matches!(primitive, super::PrimitiveRef::Blur(_)) {
                    Self::AnimatedDraw
                } else {
                    Self::None
                }
            }
            PaintOperationRef::DeferredScroll(_) => Self::DeferredScroll,
            PaintOperationRef::StartBlur(_) => Self::StartBlur,
            PaintOperationRef::EndBlur => Self::EndBlur,
            PaintOperationRef::StartLayer(_) => Self::StartLayer,
            PaintOperationRef::EndLayer => Self::EndLayer,
        }
    }

    pub(super) const fn mask(self) -> u8 {
        if matches!(self, Self::None) { 0 } else { 1 << (self as u8 - 1) }
    }
}

pub(super) const ANIMATION_SCOPE_MASK: u8 = ScopeChange::AnimatedDraw.mask() | ScopeChange::StartBlur.mask();

/// Concatenation monoid: depth delta and minimum prefix for each scope
/// kind. Negative prefixes detect unmatched closes even if later opens
/// restore the total depth. Flags compose by OR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ScopeSummary {
    delta: [i64; 2],
    minimum: [i64; 2],
    pub(super) flags: u8,
}

impl ScopeSummary {
    pub(super) fn append(&mut self, change: ScopeChange) {
        self.flags |= change.mask();
        let (axis, delta) = match change {
            ScopeChange::StartBlur => (0, 1),
            ScopeChange::EndBlur => (0, -1),
            ScopeChange::StartLayer => (1, 1),
            ScopeChange::EndLayer => (1, -1),
            _ => return,
        };
        self.delta[axis] += delta;
        self.minimum[axis] = self.minimum[axis].min(self.delta[axis]);
    }

    pub(super) fn then(self, next: Self) -> Self {
        // Draw-only subtrees are the identity element. Avoid signed
        // arithmetic on the common no-scope append and join paths.
        if self.flags == 0 { return next; }
        if next.flags == 0 { return self; }
        Self {
            delta: [self.delta[0] + next.delta[0], self.delta[1] + next.delta[1]],
            minimum: [
                self.minimum[0].min(self.delta[0] + next.minimum[0]),
                self.minimum[1].min(self.delta[1] + next.minimum[1]),
            ],
            flags: self.flags | next.flags,
        }
    }

    fn independent(self) -> bool {
        self.minimum == [0; 2] && self.delta == [0; 2]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareIdentity {
    // Ordinary replay creates new occurrences, except for a whole-stream
    // snapshot into an empty destination.
    Snapshot,
    // A structural splice keeps identities only for the retained source.
    Retained,
    // Replacement ranges may alias either source or be replayed repeatedly.
    New,
}

impl Operations {
    fn boundary_at(&self, index: usize) -> ScopeSummary {
        let sealed = self.len - self.pending.len();
        self.segments.scope_prefix(index.min(sealed)).then(
            self.pending.scope_summary(0..index.saturating_sub(sealed)),
        )
    }

    fn scope_events(&self, range: Range<usize>, mask: u8) -> impl Iterator<Item = (usize, ScopeChange)> + '_ {
        debug_assert!(range.start <= range.end && range.end <= self.len);
        let sealed = self.len - self.pending.len();
        let pending = range.start.saturating_sub(sealed)..range.end.saturating_sub(sealed);
        self.segments.scope_events(range.start.min(sealed)..range.end.min(sealed), mask)
            .chain(self.pending.scope_events(pending, mask).map(move |(index, change)| (sealed + index, change)))
    }

    /// A fragment is replayable when neither endpoint inherits an external
    /// layer or capture, and no unmatched close has poisoned its prefix.
    pub(crate) fn range_is_replayable(&self, range: Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
            && (range.is_empty()
                || (self.boundary_at(range.start).independent()
                    && self.boundary_at(range.end).independent()))
    }

    pub(crate) fn has_deferred_scroll(&self) -> bool {
        self.boundary_at(self.len).flags & ScopeChange::DeferredScroll.mask() != 0
    }

    pub(crate) fn has_layer_scopes(&self) -> bool {
        self.boundary_at(self.len).flags & ScopeChange::StartLayer.mask() != 0
    }

    /// Walk the existing native sparse directory instead of every static
    /// operation on a presentation-only animation frame. Capture starts
    /// are conservatively admitted; their exact animation ID is checked
    /// by the consumer. Nested blur scenes recurse through their own stream.
    pub(crate) fn animation_operations(
        &self, range: Range<usize>,
    ) -> impl Iterator<Item = (usize, PaintOperationRef<'_>)> + '_ {
        self.scope_events(range, ANIMATION_SCOPE_MASK)
            .map(move |(index, _)| (index, self.view(index).expect("native animation operation")))
    }

    pub(super) fn visit_animation_candidates(&self, mut visit: impl FnMut(PaintOperationRef<'_>)) {
        for (_, page, range) in self.segments.scoped_ranges(0..self.len, ANIMATION_SCOPE_MASK) {
            page.visit_animation_candidates(range, &mut visit);
        }
        self.pending.visit_animation_candidates(0..self.pending.len(), visit);
    }

    pub(crate) fn deferred_scroll_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.scope_events(0..self.len, ScopeChange::DeferredScroll.mask()).map(|(index, _)| index)
    }

    pub(crate) fn deferred_scrolls(&self) -> impl Iterator<Item = &crate::window::scroll_paint::ScrollPlacement> {
        self.deferred_scroll_indices().filter_map(|index| match self.view(index) {
            Some(PaintOperationRef::DeferredScroll(placement)) => Some(placement),
            _ => None,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }
    pub(crate) fn capacity(&self) -> usize {
        self.len - self.pending.len() + self.pending.capacity()
    }

    /// Private backing storage only; immutable shared operation pages
    /// belong to their Arc owners and must not be counted per view.
    pub(crate) fn private_capacity_bytes(&self) -> u64 {
        (self.segments.private_bytes() as u64)
            .saturating_add(self.pending.capacity_bytes() as u64)
    }
    pub(super) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        self.segments.account_storage(accounting);
        self.pending.account_storage(accounting);
    }

    pub(crate) fn shrink_to(&mut self, floor: usize) {
        self.pending.shrink_to(floor);
        self.segments.shrink_to_fit();
    }
    pub(super) fn collect_pending_poly_tiles(&self, ids: &mut collections::FxHashSet<(crate::AtlasTextureId, u32)>) {
        self.pending.collect_pending_poly_tiles(ids);
    }

    pub(crate) fn push(&mut self, operation: PaintOperation) {
        // Seal a marker-only run before the first ordinary append. A long
        // sequence of adjacent scroll rows still uses one marker page.
        if !matches!(&operation, PaintOperation::DeferredScroll(_))
            && !self.pending.is_empty() && self.pending.is_scroll_only()
        {
            self.finish();
        }
        if self.pending.is_empty() {
            self.pending_identity = Some(OperationIdentity::new());
        }
        self.len += 1;
        self.pending.push(operation);
    }

    pub(super) fn replay_layer_draws(&mut self, run: OperationRun<'_>, order: DrawOrder) -> usize {
        if !self.pending.is_empty() && self.pending.is_scroll_only() {
            self.finish();
        }
        let was_empty = self.pending.is_empty();
        let count = self.pending.replay_layer_draws(
            run.owner.expect("nonempty layer replay"),
            run.start..run.end,
            order,
        );
        if was_empty && count != 0 {
            self.pending_identity = Some(OperationIdentity::new());
        }
        // Rebound draws stay within the same layer or blur scope.
        self.len += count;
        count
    }

    /// Caller has published any pending typed draw payloads. Keep mutable
    /// placements separate from immutable ordinary drawing allocations.
    pub(super) fn push_scroll_placement(&mut self, placement: crate::window::scroll_paint::ScrollPlacement) {
        if !self.pending.is_empty() && !self.pending.is_scroll_only() {
            self.finish();
        }
        self.push(PaintOperation::DeferredScroll(placement));
    }
    pub(crate) fn spare_primitives(&self, current: &super::Scene) -> SparePrimitives {
        self.segments.locate(0).2
            .filter(|segment| segment.range.len() == segment.owner.len())
            .map(|segment| segment.owner.spare_primitives(current))
            .unwrap_or_default()
    }

    pub(crate) fn reclaim_primitives(&mut self, spare: SparePrimitives) {
        if self.pending.is_empty() {
            self.pending.reclaim_primitives(spare);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.pending_identity = None;
        let pending = &mut self.pending;
        self.segments.clear_unique(|segment| {
            if let Ok(mut owner) = Arc::try_unwrap(segment.owner)
                && owner.capacity_bytes() > pending.capacity_bytes()
            {
                owner.clear();
                *pending = owner;
            }
        });
        self.len = 0;
        self.fresh_tail = false;
    }
    pub(crate) fn view(&self, index: usize) -> Option<PaintOperationRef<'_>> {
        if index >= self.len { return None; }
        let (_, start, segment) = self.segments.locate(index);
        Some(if let Some(segment) = segment {
            segment.owner.view(segment.range.start + index - start)
        } else {
            self.pending.view(index - (self.len - self.pending.len()))
        })
    }

    /// Pending builders own the same logical occurrence before and after sealing.
    pub(crate) fn logical_identity(&self, index: usize) -> Option<OperationIdentity> {
        if index >= self.len { return None; }
        let pending_start = self.len - self.pending.len();
        if index >= pending_start {
            return Some(self.pending_identity?.advance(index - pending_start));
        }
        let (_, start, segment) = self.segments.locate(index);
        let segment = segment?;
        Some(segment.identity_at(segment.range.start + index - start))
    }

    /// Resolve against this immutable publication, not a physical page.
    /// Identity envelopes prune disjoint subtrees; arbitrary interleaving
    /// can still require multiple branches. No separate rank table exists.
    pub(crate) fn resolve_identity(&self, identity: OperationIdentity) -> Option<usize> {
        if let Some(first) = self.pending_identity
            && first.instance == identity.instance
            && let Some(offset) = identity.offset.checked_sub(first.offset)
            && offset < self.pending.len()
        {
            return Some(self.len - self.pending.len() + offset);
        }
        self.segments.resolve_identity(identity)
    }

    #[allow(dead_code)] // Retained record migration consumes these descriptors next.
    pub(crate) fn relative_span(
        &self, range: Range<usize>, affinity: SceneBoundaryAffinity,
    ) -> Option<RelativeSceneSpan> {
        if range.start > range.end || range.end > self.len {
            return None;
        }
        if !range.is_empty() {
            let first = self.logical_identity(range.start)?;
            let last = if range.len() == 1 { first } else { self.logical_identity(range.end - 1)? };
            return Some(RelativeSceneSpan::NonEmpty { first, last, len: range.len() });
        }
        let anchor = match affinity {
            #[cfg(test)]
            SceneBoundaryAffinity::Before if range.start == self.len => SceneBoundaryAnchor::End,
            #[cfg(test)]
            SceneBoundaryAffinity::Before => SceneBoundaryAnchor::Before(self.logical_identity(range.start)?),
            SceneBoundaryAffinity::After if range.start == 0 => SceneBoundaryAnchor::Start,
            SceneBoundaryAffinity::After => SceneBoundaryAnchor::After(self.logical_identity(range.start - 1)?),
        };
        Some(RelativeSceneSpan::Empty(anchor))
    }

    #[allow(dead_code)]
    pub(crate) fn resolve_span(&self, span: RelativeSceneSpan) -> Option<Range<usize>> {
        match span {
            RelativeSceneSpan::NonEmpty { first, last, len } => {
                if len == 0 { return None; }
                let start = self.resolve_identity(first)?;
                // A DeferredScroll placement normally owns one operation.
                // Validate its endpoint once, not twice.
                let end = if first == last { start } else { self.resolve_identity(last)? }.checked_add(1)?;
                (end.checked_sub(start)? == len).then_some(start..end)
            }
            RelativeSceneSpan::Empty(anchor) => {
                let position = match anchor {
                    SceneBoundaryAnchor::Start => 0,
                    #[cfg(test)]
                    SceneBoundaryAnchor::End => self.len,
                    #[cfg(test)]
                    SceneBoundaryAnchor::Before(id) => self.resolve_identity(id)?,
                    SceneBoundaryAnchor::After(id) => self.resolve_identity(id)?.checked_add(1)?,
                };
                Some(position..position)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn storage_identity(&self, index: usize) -> *const () {
        let (_, start, segment) = self.segments.locate(index);
        if let Some(segment) = segment {
            let local = segment.range.start + index - start;
            segment.owner.range_identity(local..local + 1)
        } else {
            let local = index - (self.len - self.pending.len());
            self.pending.range_identity(local..local + 1)
        }
    }

    pub(crate) fn get_range(&self, range: Range<usize>) -> Option<OperationRange<'_>> {
        (range.start <= range.end && range.end <= self.len).then_some(OperationRange {
            operations: self,
            start: range.start,
            end: range.end,
        })
    }
    pub(crate) fn range(&self, range: Range<usize>) -> OperationRange<'_> {
        self.get_range(range)
            .expect("Paint range must belong to this generation")
    }
    pub(crate) fn all(&self) -> OperationRange<'_> {
        self.range(0..self.len)
    }
    pub(crate) fn views(&self) -> impl DoubleEndedIterator<Item = PaintOperationRef<'_>> + Clone {
        self.all().views()
    }

    pub(crate) fn matches_views(
        &self, other: &Self,
        compare: impl FnMut(PaintOperationRef<'_>, PaintOperationRef<'_>) -> bool,
    ) -> bool {
        self.all().matches_views(other.all(), compare)
    }

    /// Compares Paint values and, after the first visual change, checks whether the remaining
    /// operations still address the same prepared batch ranges.
    ///
    /// Immutable ranges shared by both Scenes prove both comparisons without visiting their
    /// operations. When batch topology is not needed, the comparison stops at the first visual
    /// change instead of adding another full Scene walk.
    pub(crate) fn scene_reuse_matches(
        &self,
        other: &Self,
        compare_batch_topology: bool,
    ) -> (bool, bool) {
        if self.len != other.len {
            return (false, false);
        }

        let mut paint_matches = true;
        let mut batch_topology_matches = true;
        let operations_match = self.matches_views(other, |left, right| {
            if paint_matches && left.same_paint(right) {
                return true;
            }

            paint_matches = false;
            if compare_batch_topology && left.has_same_batch_topology(right) {
                true
            } else {
                batch_topology_matches = false;
                false
            }
        });
        (
            paint_matches && operations_match,
            operations_match
                && (paint_matches || (compare_batch_topology && batch_topology_matches)),
        )
    }

    /// A fresh operation page and its typed draw builders can share their
    /// published allocations. Existing retained pages must never be resorted.
    #[cfg(test)]
    pub(super) fn publish_fresh_draw_payloads(
        &mut self,
        shadows: &mut super::PrimitiveStream<super::Shadow>,
        quads: &mut super::PrimitiveStream<super::Quad>,
        mono: &mut super::PrimitiveStream<super::MonochromeSprite>,
    ) {
        self.publish_draw_payloads(
            shadows, quads, mono, &mut super::PrimitiveStream::default(),
            &mut super::primitive_stream::DrawPermutation::default(), false,
        );
    }

    pub(super) fn publish_draw_payloads(
        &mut self,
        shadows: &mut super::PrimitiveStream<super::Shadow>,
        quads: &mut super::PrimitiveStream<super::Quad>,
        mono: &mut super::PrimitiveStream<super::MonochromeSprite>,
        poly: &mut super::PrimitiveStream<super::PolychromeSprite>,
        scratch: &mut super::primitive_stream::DrawPermutation,
        exclusive: bool,
    ) {
        if exclusive || self.segments.is_empty() {
            self.pending.publish_draw_payloads(shadows, quads, mono, poly, scratch, exclusive);
        }
    }

    /// Freeze newly appended operations without rewriting any existing immutable ranges.
    pub(crate) fn finish(&mut self) {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            let count = pending.len();
            self.len -= count;
            let identity = self.pending_identity.take().expect("live pending occurrence");
            self.append_identified(Arc::new(pending), 0..count, identity);
            self.fresh_tail = true;
        }
    }
    fn append(&mut self, owner: Arc<OperationPage>, range: Range<usize>) {
        debug_assert!(!range.is_empty());
        // Coalesce ordinary replay independently of global instance allocation
        // order. A tail inherited from another stream is not extendable.
        if self.fresh_tail
            && let Some(previous) = self.segments.last()
            && Arc::ptr_eq(&previous.owner, &owner)
            && previous.range.end == range.start
        {
            self.len += range.len();
            self.segments.extend_last(range.end);
            return;
        }
        self.append_identified(owner, range, OperationIdentity::new());
        self.fresh_tail = true;
    }

    fn append_identified(&mut self, owner: Arc<OperationPage>, range: Range<usize>, identity_start: OperationIdentity) {
        debug_assert!(!range.is_empty());
        self.fresh_tail = false;
        self.len += range.len();
        if let Some(previous) = self.segments.last()
            && Arc::ptr_eq(&previous.owner, &owner)
            && previous.range.end == range.start
            && previous.identity_start.advance(previous.range.len()) == identity_start
        {
            self.segments.extend_last(range.end);
            return;
        }
        self.segments.push(Segment { owner, range, identity_start });
    }
    /// Release unrelated old page payload when the combined live views are sparse.
    pub(crate) fn compact(&mut self) {
        self.compact_pages(false);
    }

    pub(super) fn same_physical_ranges(&self, previous: &Self) -> bool {
        self.pending.is_empty() && previous.pending.is_empty()
            && self.len == previous.len
            && (self.segments.shares_storage(&previous.segments)
                || (self.segments.len() == previous.segments.len()
                    && self.segments.iter().zip(previous.segments.iter()).all(|(a, b)| {
                        Arc::ptr_eq(&a.owner, &b.owner) && a.range == b.range
                    })))
    }

    /// A fixed-size replacement keeps the logical occurrence of each slot,
    /// even when its payload moves to a different physical page.
    pub(super) fn replaced(&self, delta: &Self, positions: &[usize]) -> Option<Self> {
        if delta.len != positions.len() || !delta.pending.is_empty() { return None; }
        let mut result = Self::default();
        let mut cursor = 0;
        for (i, &position) in positions.iter().enumerate() {
            if position < cursor || position >= self.len { return None; }
            result.share_impl(self, cursor..position, ShareIdentity::Retained);
            let (_, start, segment) = delta.segments.locate(i);
            let segment = segment?;
            let slot = segment.range.start + i - start;
            result.append_identified(Arc::clone(&segment.owner), slot..slot + 1, self.logical_identity(position)?);
            cursor = position + 1;
        }
        result.share_impl(self, cursor..self.len, ShareIdentity::Retained);
        Some(result)
    }

    /// Replace sorted, distinct scroll markers using sparse tree slices. All changed
    /// markers share one new physical page; untouched ranges keep their
    /// owners and prefix states. Failure never mutates the source.
    pub(super) fn with_scroll_placements(
        &self,
        placements: &[(usize, crate::window::scroll_paint::ScrollPlacement)],
    ) -> Option<Self> {
        if !self.pending.is_empty() || placements.is_empty()
            || placements.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || placements.last()?.0 >= self.len
        {
            return None;
        }
        let mut marker_page = OperationPage::default();
        // Seek each changed marker directly. A distant next marker
        // must not force traversal of an intervening stable subtree.
        for (index, placement) in placements {
            let (_, start, segment) = self.segments.locate(*index);
            let segment = segment?;
            if !segment.owner.is_scroll_only() { return None; }
            let local = segment.range.start + *index - start;
            let PaintOperationRef::DeferredScroll(old) = segment.owner.view(local) else {
                return None;
            };
            if !placement.same_source_placement_domain(old)
                || (!placement.is_row_placement() && placement.visual_bounds() != old.visual_bounds())
                || placement.same_paint(old)
            {
                return None;
            }
            marker_page.push(PaintOperation::DeferredScroll(placement.clone()));
        }
        let marker_page = Arc::new(marker_page);
        let mut result = Self::default();
        let mut cursor = 0;
        for (next, (index, _)) in placements.iter().enumerate() {
            result.segments.append_slice(&self.segments, cursor..*index);
            result.len += *index - cursor;
            let (_, start, segment) = self.segments.locate(*index);
            let segment = segment?;
            let identity = segment.identity_at(segment.range.start + *index - start);
            result.append_identified(Arc::clone(&marker_page), next..next + 1, identity);
            cursor = *index + 1;
        }
        result.segments.append_slice(&self.segments, cursor..self.len);
        result.len += self.len - cursor;
        debug_assert_eq!(result.len, self.len);
        Some(result)
    }

    #[cfg(test)]
    pub(crate) fn same_scope_events(&self, other: &Self) -> bool {
        self.len == other.len && self.scope_events(0..self.len, u8::MAX)
            .eq(other.scope_events(0..other.len, u8::MAX))
    }

    /// A placement-only variant retains exactly the same ordinary storage.
    /// New marker pages must contain only scroll records; otherwise skipping
    /// compaction could pin unrelated primitive payload from an old frame.
    /// Returns whether the actual placements are unchanged as well.
    pub(crate) fn placement_storage_matches(&self, previous: &Self) -> Option<bool> {
        if !self.pending.is_empty() || !previous.pending.is_empty()
            || self.len != previous.len || !self.has_deferred_scroll()
            || !previous.has_deferred_scroll()
        {
            return None;
        }
        let mut same_paint = true;
        let compatible = self.all().visit_unshared_runs(previous.all(), |current, old| {
            if !current.owner.is_some_and(OperationPage::is_scroll_only)
                || !old.owner.is_some_and(OperationPage::is_scroll_only)
            {
                return false;
            }
            for (current, old) in current.iter().zip(old.iter()) {
                let (PaintOperationRef::DeferredScroll(current), PaintOperationRef::DeferredScroll(old)) =
                    (current, old) else { return false; };
                if !current.same_source_placement_domain(old) { return false; }
                same_paint &= current.same_paint(old);
            }
            true
        });
        compatible.then_some(same_paint)
    }

    /// Compact operation indices first, then compact each typed allocation
    /// from the union of operation and draw coverage. The two views receive
    /// the exact same replacement allocation and physical slot mapping.
    pub(super) fn compact_with_draws(
        &mut self,
        shadows: &mut super::PrimitiveStream<super::Shadow>,
        quads: &mut super::PrimitiveStream<super::Quad>,
        mono: &mut super::PrimitiveStream<super::MonochromeSprite>,
        poly: &mut super::PrimitiveStream<super::PolychromeSprite>,
    ) {
        self.compact_pages(true);
        self.compact_draw(shadows);
        self.compact_draw(quads);
        self.compact_draw(mono);
        self.compact_draw(poly);
    }

    fn compact_draw<T: super::primitive_stream::Ordered>(
        &mut self, stream: &mut super::PrimitiveStream<T>,
    )
    where
        OperationPage: super::operation_page::DrawPayload<T>,
    {
        use super::operation_page::DrawPayload;
        use collections::{FxHashMap, FxHashSet};

        // A fresh dense scene has no sparse typed coverage at all.
        // Avoid allocating temporary coverage maps on this hot path.
        if stream.has_full_physical_ranges()
            && self.segments.iter().all(|segment| {
                !<OperationPage as super::operation_page::DrawPayload<T>>::has_sparse_draw_coverage(&segment.owner)
            })
        {
            return;
        }

        // Multiple logical segments may retain the same operation page.
        // Count each physical page once. Fully covered typed payload is
        // represented by a single range rather than walking all operations.
        let compacted = {
            let mut seen = FxHashSet::default();
            let mut coverage = Vec::new();
            for segment in self.segments.iter() {
                if seen.insert(Arc::as_ptr(&segment.owner)) {
                    segment.owner.draw_coverage(&mut coverage);
                }
            }
            super::page_compaction::compact_sparse_pages(
                coverage.iter().map(|(owner, range)| (*owner, range))
                    .chain(stream.physical_ranges()),
            )
        };
        if compacted.is_empty() { return; }
        stream.remap_pages(&compacted);
        let mut replacements = FxHashMap::default();
        self.segments.for_each_matching_mut(|segment| {
            segment.owner.draw_owner().is_some_and(|owner| compacted.contains_key(&Arc::as_ptr(owner)))
        }, |segment| {
            let identity = Arc::as_ptr(&segment.owner);
            if let Some(replacement) = replacements.get(&identity) {
                segment.owner = Arc::clone(replacement);
                return;
            }
            let Some(page) = segment.owner.draw_owner()
                .and_then(|owner| compacted.get(&Arc::as_ptr(owner))) else { return };
            let mut replacement = (*segment.owner).clone();
            replacement.remap_draw(page);
            let replacement = Arc::new(replacement);
            replacements.insert(identity, Arc::clone(&replacement));
            segment.owner = replacement;
        });
    }

    fn compact_pages(&mut self, share_draw_payload: bool) {
        assert!(self.pending.is_empty(), "compact only finalized Paint");
        if self
            .segments
            .iter()
            .all(|segment| segment.range.len() == segment.owner.len())
        {
            return;
        }
        let compacted = super::page_compaction::compact_sparse_pages_with(
            self.segments.iter().map(|segment| (&segment.owner, &segment.range)),
            |target, source, range| {
                if share_draw_payload {
                    target.append_shared_range(source, range);
                } else {
                    target.append_range(source, range);
                }
            },
        );
        if compacted.is_empty() {
            return;
        }
        // Logical offsets and existing descriptor capacity stay intact.
        self.segments.for_each_matching_mut(
            |segment| compacted.contains_key(&Arc::as_ptr(&segment.owner)),
            |segment| {
            if let Some(page) = compacted.get(&Arc::as_ptr(&segment.owner)) {
                segment.range = page.remap(segment.range.clone());
                segment.owner = Arc::clone(&page.owner);
            }
        });
    }
    /// Prepare a variable-length replacement of independent, finalized operation
    /// ranges. All source coordinates refer to this stream before any edit;
    /// replacement coordinates refer to the independent materialization stream.
    ///
    /// Retain immutable payload and scope-summary subtrees, not the old Scene.
    /// This prepares operation storage only: the caller must also prepare the
    /// draw streams, input/dispatch ranges and retained records before publishing.
    #[allow(dead_code)] // Boundary publication must adopt the other Frame records first.
    pub(crate) fn with_spliced_ranges(
        &self,
        replacement: &Self,
        edits: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
        if !self.pending.is_empty() || !replacement.pending.is_empty()
            || !self.boundary_at(self.len).independent()
        {
            return None;
        }

        // Validate the entire batch before sharing any page. In particular,
        // an empty insertion range still needs an independent scope boundary.
        let mut previous_end = 0;
        let mut len = self.len;
        for (old, new) in edits {
            if old.start < previous_end || old.start > old.end || old.end > self.len
                || new.start > new.end || new.end > replacement.len
                || !self.boundary_at(old.start).independent()
                || !self.boundary_at(old.end).independent()
                || !replacement.boundary_at(new.start).independent()
                || !replacement.boundary_at(new.end).independent()
            {
                return None;
            }
            len = len.checked_sub(old.len())?.checked_add(new.len())?;
            previous_end = old.end;
        }

        let mut result = Self::default();
        let mut cursor = 0;
        for (old, new) in edits {
            if old.is_empty() && new.is_empty() {
                continue;
            }
            result.share_impl(self, cursor..old.start, ShareIdentity::Retained);
            result.share_impl(replacement, new.clone(), ShareIdentity::New);
            cursor = old.end;
        }
        result.share_impl(self, cursor..self.len, ShareIdentity::Retained);
        debug_assert_eq!(result.len, len);
        debug_assert!(result.pending.is_empty());
        debug_assert!(result.boundary_at(result.len).independent());
        Some(result)
    }

    /// Share a finished range without copying operations or retaining its source Scene.
    pub(crate) fn share(&mut self, previous: &Self, range: Range<usize>) {
        self.share_impl(previous, range, ShareIdentity::Snapshot);
    }

    fn share_impl(&mut self, previous: &Self, range: Range<usize>, identity: ShareIdentity) {
        assert!(previous.pending.is_empty(), "shared Paint must be finished");
        assert!(range.start <= range.end && range.end <= previous.len);
        if range.is_empty() {
            return;
        }
        self.finish();
        if identity != ShareIdentity::New && self.len == 0 && range.start == 0 && range.end == previous.len {
            self.segments = previous.segments.clone();
            self.len = previous.len;
            self.fresh_tail = false;
            return;
        }
        if identity == ShareIdentity::Retained {
            self.segments.append_slice(&previous.segments, range.clone());
            self.len += range.len();
            self.fresh_tail = false;
            return;
        }
        let (first, _) = previous.segments.seek(range.start);
        for (begin, segment) in previous.segments.positioned(first..previous.segments.len())
            .take_while(|(begin, _)| *begin < range.end)
        {
            let start = range.start.max(begin);
            let end = range.end.min(begin + segment.range.len());
            if start < end {
                let local = segment.range.start + start - begin;
                let range = local..local + end - start;
                self.append(Arc::clone(&segment.owner), range);
            }
        }
    }
    /// Modify scope payloads without rebuilding the ordinary primitive stream.
    /// Shared pages detach only the affected scope record. The sparse index
    /// identifies precisely which operations need modification.
    pub(crate) fn tighten_capture(&mut self, start: usize, end: usize, tight: Bounds<ScaledPixels>) {
        debug_assert!(start < end && end <= self.len);
        let pending_start = self.len - self.pending.len();
        let scopes: smallvec::SmallVec<[(usize, ScopeChange); 8]> = self.scope_events(
            start..end, ScopeChange::StartBlur.mask() | ScopeChange::StartLayer.mask(),
        ).filter(|(index, change)| {
            (*index == start && *change == ScopeChange::StartBlur)
                || (*index > start && *change == ScopeChange::StartLayer)
        }).collect();
        if scopes.is_empty() { return; }
        if start >= pending_start {
            for (index, change) in scopes {
                match change {
                    ScopeChange::StartBlur => self.pending.set_blur_bounds(index - pending_start, tight),
                    ScopeChange::StartLayer => self.pending.clip_layer(index - pending_start, tight),
                    _ => unreachable!(),
                }
            }
            return;
        }
        self.finish();
        for (index, change) in scopes {
            let clip = |owner: &mut OperationPage, local| match change {
                ScopeChange::StartBlur => owner.set_blur_bounds(local, tight),
                ScopeChange::StartLayer => owner.clip_layer(local, tight),
                _ => unreachable!(),
            };
            // Mutate an exclusively owned path and payload without
            // cloning a directory node or an ordinary draw page.
            if self.segments.try_edit_unique(index, &clip) { continue; }
            let (_, begin, segment) = self.segments.locate(index);
            let segment = segment.expect("validated scope");
            let local = segment.range.start + index - begin;
            let identity = segment.identity_at(local);
            let mut page = OperationPage::default();
            page.push(segment.owner.view(local).to_operation());
            clip(&mut page, 0);
            self.segments.replace_one(index, Segment {
                owner: Arc::new(page), range: 0..1, identity_start: identity,
            });
            // A detached tail no longer represents one fresh contiguous
            // physical occurrence that can be extended by ordinary replay.
            if index + 1 == self.len { self.fresh_tail = false; }
        }
    }

    /// Test-only generic editor for arbitrary changes of operation kind.
    #[cfg(test)]
    pub(crate) fn edit(&mut self, range: Range<usize>, mut edit: impl FnMut(&mut PaintOperation)) {
        assert!(range.start <= range.end && range.end <= self.len);
        if range.is_empty() { return; }
        self.finish();
        let segments = self.segments.take();
        self.len = 0;
        for segment in segments {
            let begin = self.len;
            let start = range.start.max(begin);
            let end = range.end.min(begin + segment.range.len());
            if start >= end {
                self.append_identified(segment.owner, segment.range, segment.identity_start);
                continue;
            }
            let local = segment.range.start + start - begin;
            let local_end = local + end - start;
            if segment.range.start < local {
                self.append_identified(Arc::clone(&segment.owner), segment.range.start..local, segment.identity_start);
            }
            let mut changed = OperationPage::default();
            for index in local..local_end {
                let mut operation = segment.owner.view(index).to_operation();
                edit(&mut operation);
                changed.push(operation);
            }
            self.append_identified(Arc::new(changed), 0..end - start, segment.identity_at(local));
            if local_end < segment.range.end {
                let identity = segment.identity_at(local_end);
                self.append_identified(segment.owner, local_end..segment.range.end, identity);
            }
        }
    }
}

impl<'a> OperationRange<'a> {
    pub(crate) fn len(self) -> usize { self.end - self.start }

    pub(crate) fn range(self, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= self.len());
        Self { operations: self.operations, start: self.start + range.start, end: self.start + range.end }
    }

    pub(crate) fn view(self, index: usize) -> Option<PaintOperationRef<'a>> {
        if index >= self.len() { return None; }
        self.operations.view(self.start + index)
    }

    pub(crate) fn runs(self) -> impl DoubleEndedIterator<Item = OperationRun<'a>> + Clone {
        let segments = &self.operations.segments;
        let (first, _) = segments.seek(self.start);
        let end = if self.start == self.end { first } else {
            let (last, _) = segments.seek(self.end - 1);
            (last + 1).min(segments.len())
        };
        let pending_start = self.operations.len - self.operations.pending.len();
        let pending = if self.end > pending_start && self.start < self.end {
            OperationRun::new(&self.operations.pending,
                self.start.saturating_sub(pending_start)..self.end - pending_start)
        } else {
            OperationRun::default()
        };
        segments.positioned(first..end).map(move |(begin, segment)| {
            let start = segment.range.start + self.start.saturating_sub(begin);
            let end = segment.range.start + self.end.min(begin + segment.range.len()) - begin;
            OperationRun::new(&segment.owner, start..end)
        }).chain(std::iter::once(pending)).filter(|run| !run.is_empty())
    }

    pub(crate) fn views(self) -> impl DoubleEndedIterator<Item = PaintOperationRef<'a>> + Clone {
        self.runs().flat_map(OperationRun::iter)
    }

    /// Visit aligned slices backed by different storage. Callers must separately
    /// account for any dynamic inputs that can change pixels on a shared page.
    pub(crate) fn visit_unshared_runs<'b>(
        self,
        other: OperationRange<'b>,
        mut visit: impl FnMut(OperationRun<'a>, OperationRun<'b>) -> bool,
    ) -> bool {
        if self.len() != other.len() {
            return false;
        }
        let mut left = self.runs();
        let mut right = other.runs();
        let mut a = left.next().unwrap_or_default();
        let mut b = right.next().unwrap_or_default();
        while !a.is_empty() && !b.is_empty() {
            let count = a.len().min(b.len());
            let current = a.range(0..count);
            let previous = b.range(0..count);
            if !current.same_storage(previous) && !visit(current, previous) {
                return false;
            }
            a = if count == a.len() { left.next().unwrap_or_default() } else { a.range(count..a.len()) };
            b = if count == b.len() { right.next().unwrap_or_default() } else { b.range(count..b.len()) };
        }
        a.is_empty() && b.is_empty()
    }

    pub(crate) fn matches_views(
        self, other: OperationRange<'_>,
        compare: impl FnMut(PaintOperationRef<'_>, PaintOperationRef<'_>) -> bool,
    ) -> bool {
        self.len() == other.len() && self.common_prefix_views(other, compare) == self.len()
    }

    pub(crate) fn common_prefix_views(
        self, other: OperationRange<'_>,
        compare: impl FnMut(PaintOperationRef<'_>, PaintOperationRef<'_>) -> bool,
    ) -> usize {
        let limit = self.len().min(other.len());
        let mut shared = 0;
        while shared < limit {
            let count = self.operations.segments.shared_edge(
                self.start + shared, &other.operations.segments, other.start + shared, false,
            ).min(limit - shared);
            if count == 0 { break; }
            shared += count;
        }
        if shared == limit { return shared; }
        shared + common_shared_edge(
            self.range(shared..self.len()).runs(),
            other.range(shared..other.len()).runs(), false, compare,
        )
    }

    pub(crate) fn common_suffix_views(
        self, other: OperationRange<'_>,
        compare: impl FnMut(PaintOperationRef<'_>, PaintOperationRef<'_>) -> bool,
    ) -> usize {
        let limit = self.len().min(other.len());
        let mut shared = 0;
        while shared < limit {
            let count = self.operations.segments.shared_edge(
                self.end - 1 - shared, &other.operations.segments, other.end - 1 - shared, true,
            ).min(limit - shared);
            if count == 0 { break; }
            shared += count;
        }
        if shared == limit { return shared; }
        shared + common_shared_edge(
            self.range(0..self.len() - shared).runs().rev(),
            other.range(0..other.len() - shared).runs().rev(), true, compare,
        )
    }
}

fn common_shared_edge<'a, 'b>(
    mut left_runs: impl Iterator<Item = OperationRun<'a>>,
    mut right_runs: impl Iterator<Item = OperationRun<'b>>,
    reverse: bool,
    mut compare: impl FnMut(PaintOperationRef<'_>, PaintOperationRef<'_>) -> bool,
) -> usize {
    let mut left = left_runs.next().unwrap_or_default();
    let mut right = right_runs.next().unwrap_or_default();
    let mut matched = 0;
    while !left.is_empty() && !right.is_empty() {
        let count = left.len().min(right.len());
        let (a, left_tail) = if reverse {
            (left.range(left.len()-count..left.len()), left.range(0..left.len()-count))
        } else {
            (left.range(0..count), left.range(count..left.len()))
        };
        let (b, right_tail) = if reverse {
            (right.range(right.len()-count..right.len()), right.range(0..right.len()-count))
        } else {
            (right.range(0..count), right.range(count..right.len()))
        };
        if a.same_storage(b) {
            matched += count;
        } else if reverse {
            for (a,b) in a.iter().rev().zip(b.iter().rev()) {
                if !compare(a,b) { return matched; }
                matched += 1;
            }
        } else {
            for (a,b) in a.iter().zip(b.iter()) {
                if !compare(a,b) { return matched; }
                matched += 1;
            }
        }
        left = if left_tail.is_empty() { left_runs.next().unwrap_or_default() } else { left_tail };
        right = if right_tail.is_empty() { right_runs.next().unwrap_or_default() } else { right_tail };
    }
    matched
}

impl Extend<PaintOperation> for Operations {
    fn extend<T: IntoIterator<Item = PaintOperation>>(&mut self, operations: T) {
        for operation in operations {
            self.push(operation);
        }
    }
}

#[cfg(test)]
mod boundary_splice_tests {
    use super::*;
    use crate::{Primitive, Quad};

    fn primitives(count: usize) -> Operations {
        let mut stream = Operations::default();
        stream.extend((0..count).map(|_| PaintOperation::Primitive(Primitive::Quad(Quad::default()))));
        stream.finish();
        stream
    }

    #[test]
    fn segment_aggregates_resolve_all_boundaries_and_mixed_iteration() {
        let source = primitives(40);
        let mut scene = Operations::default();
        let mut expected = Vec::new();
        for index in 0..65 {
            let len = index % 7 + 1;
            scene.share(&source, 1..1 + len);
            expected.push(len);
        }
        assert_eq!(scene.segments.len(), expected.len());
        let mut start = 0;
        for (index, len) in expected.iter().copied().enumerate() {
            assert_eq!(scene.segments.prefix(index), start);
            for position in start..start + len {
                assert_eq!(scene.segments.seek(position), (index, start));
                assert_eq!(scene.storage_identity(position), source.storage_identity(1 + position - start));
            }
            start += len;
        }
        assert_eq!(scene.segments.seek(start), (expected.len(), start));
        let mut positions = scene.segments.positioned(2..64);
        assert_eq!(positions.next().unwrap().0, expected[..2].iter().sum::<usize>());
        assert_eq!(positions.next_back().unwrap().0, expected[..63].iter().sum::<usize>());
        assert_eq!(positions.len(), 60);
        drop(positions);
        let before = scene.segments.iter().map(|segment| segment.range.len()).collect::<Vec<_>>();
        scene.compact();
        assert!(before.into_iter().eq(scene.segments.iter().map(|segment| segment.range.len())));
        for checkpoint in 0..=scene.len() {
            assert_eq!(scene.range(checkpoint..checkpoint).runs().count(), 0);
        }
    }

    #[test]
    fn variable_splice_adopts_stable_directory_subtrees() {
        let source = primitives(8);
        let mut old = Operations::default();
        for _ in 0..1024 { old.share(&source, 1..5); }
        let inserted = primitives(7);
        let next = old.with_spliced_ranges(&inserted, &[(5..6, 0..3), (3000..3002, 3..7)]).unwrap();
        assert!(next.segments.shared_nodes(&old.segments) >= 32);
        assert_eq!(next.len(), old.len() + 4);
        assert_eq!(next.logical_identity(1002), old.logical_identity(1000));
        assert_eq!(next.logical_identity(4004), old.logical_identity(4000));
        old.segments.validate();
        next.segments.validate();
        let snapshot = old.with_spliced_ranges(&inserted, &[]).unwrap();
        assert!(snapshot.segments.shares_storage(&old.segments));
        let mut changed = next;
        changed.edit(100..101, |_| {});
        changed.segments.validate();
        assert_eq!(snapshot.logical_identity(1000), old.logical_identity(1000));
    }

    #[test]
    fn variable_splice_preserves_physical_pages_and_relocates_suffix() {
        let mut old = primitives(10);
        let mut inserted = primitives(5);
        let next = old.with_spliced_ranges(&inserted, &[
            (0..0, 0..1), (2..5, 1..3), (7..9, 3..3), (10..10, 3..5),
        ]).unwrap();
        let expected = [
            inserted.storage_identity(0),
            old.storage_identity(0), old.storage_identity(1),
            inserted.storage_identity(1), inserted.storage_identity(2),
            old.storage_identity(5), old.storage_identity(6), old.storage_identity(9),
            inserted.storage_identity(3), inserted.storage_identity(4),
        ];
        assert_eq!(next.len(), expected.len());
        old.clear();
        inserted.clear();
        for (index, identity) in expected.into_iter().enumerate() {
            assert_eq!(next.storage_identity(index), identity);
        }
    }

    #[test]
    fn selective_remapping_keeps_untouched_directory_nodes_shared() {
        let source = primitives(8);
        let mut old = Operations::default();
        for _ in 0..1024 { old.share(&source, 1..5); }
        let mut next = old.segments.clone();
        next.for_each_matching_mut(|_| false, |_| panic!("no remap"));
        assert!(next.shares_storage(&old.segments));
        let target = old.logical_identity(200).unwrap();
        let replacement = primitives(4);
        let owner = replacement.segments.last().unwrap().owner.clone();
        next.for_each_matching_mut(|item| item.identity_start == target, |item| {
            item.owner = owner.clone();
            item.range = 0..4;
        });
        assert!(!next.shares_storage(&old.segments));
        assert!(next.shared_nodes(&old.segments) >= 32);
        assert_eq!(next.resolve_identity(target), Some(200));
        assert_eq!(next.locate(200).2.unwrap().owner.len(), 4);
        assert_eq!(old.segments.locate(200).2.unwrap().owner.len(), 8);
        next.validate();
    }

    #[test]
    fn shared_directory_edges_skip_shifted_subtrees_and_preserve_range_limits() {
        let source = primitives(10);
        let mut old = Operations::default();
        for _ in 0..512 { old.share(&source, 1..7); }
        let next = old.with_spliced_ranges(&source, &[(0..0, 0..3)]).unwrap();
        let shifted = next.range(3..next.len());
        let all = old.all();
        assert_eq!(all.common_prefix_views(shifted, |_, _| panic!("shared paint")), old.len());
        assert_eq!(all.common_suffix_views(shifted, |_, _| panic!("shared paint")), old.len());
        assert_eq!(all.range(4..20).common_prefix_views(shifted.range(4..9), |_, _| panic!("shared paint")), 5);
        assert_eq!(all.range(5..20).common_suffix_views(shifted.range(15..20), |_, _| panic!("shared paint")), 5);
        let mut snapshot = Operations::default();
        snapshot.share(&old, 0..old.len());
        assert_eq!(old.segments.shared_edge(3, &snapshot.segments, 3, false), old.len() - 3);
        assert_eq!(old.segments.shared_edge(3, &snapshot.segments, 3, true), 4);
        assert_eq!(old.segments.shared_edge(3, &snapshot.segments, 4, false), 0);
        // Pending operations are not in the immutable tree. Keep the
        // existing operation comparison for the unsealed suffix.
        snapshot.push(PaintOperation::EndLayer);
        assert_eq!(old.all().common_prefix_views(snapshot.all(), |_, _| panic!("shared paint")), old.len());
    }

    #[test]
    fn relative_spans_follow_retained_occurrences_and_explicit_empty_affinity() {
        use SceneBoundaryAffinity::{After, Before};
        let old = primitives(12);
        let span = old.relative_span(4..8, Before).unwrap();
        let left = old.relative_span(4..4, After).unwrap();
        let right = old.relative_span(4..4, Before).unwrap();
        let start = old.relative_span(0..0, After).unwrap();
        let end = old.relative_span(12..12, Before).unwrap();
        let next = old.with_spliced_ranges(&old, &[(4..4, 0..3)]).unwrap();
        assert_eq!(next.resolve_span(span), Some(7..11));
        assert_eq!(next.resolve_span(left), Some(4..4));
        assert_eq!(next.resolve_span(right), Some(7..7));
        assert_eq!(next.resolve_span(start), Some(0..0));
        assert_eq!(next.resolve_span(end), Some(15..15));
        let inside = old.with_spliced_ranges(&old, &[(6..6, 0..1)]).unwrap();
        assert_eq!(inside.resolve_span(span), None);
        let deleted = old.with_spliced_ranges(&old, &[(4..8, 0..0)]).unwrap();
        assert_eq!(deleted.resolve_span(span), None);
        assert_eq!(deleted.resolve_span(right), None);
        assert_eq!(deleted.resolve_span(left), Some(4..4));
        let empty = Operations::default();
        let begin = empty.relative_span(0..0, After).unwrap();
        let finish = empty.relative_span(0..0, Before).unwrap();
        let inserted = empty.with_spliced_ranges(&old, &[(0..0, 0..2)]).unwrap();
        assert_eq!(inserted.resolve_span(begin), Some(0..0));
        assert_eq!(inserted.resolve_span(finish), Some(2..2));
        let mut pending = Operations::default();
        pending.push(PaintOperation::EndLayer);
        let id = pending.logical_identity(0).unwrap();
        let span = pending.relative_span(0..1, Before).unwrap();
        assert_eq!(pending.resolve_span(span), Some(0..1));
        pending.finish();
        assert_eq!(pending.logical_identity(0), Some(id));
        assert_eq!(pending.resolve_span(span), Some(0..1));
        pending.clear();
        pending.push(PaintOperation::EndLayer);
        assert_ne!(pending.logical_identity(0), Some(id));
        assert_eq!(pending.resolve_identity(id), None);
    }

    #[test]
    fn pending_identity_survives_finish_and_growth_without_reusing_retired_ids() {
        use SceneBoundaryAffinity::{After, Before};
        let mut stream = primitives(3);
        stream.push(PaintOperation::StartLayer(Bounds::default()));
        let first = stream.logical_identity(3).unwrap();
        let anchor = stream.relative_span(4..4, After).unwrap();
        stream.push(PaintOperation::EndLayer);
        let span = stream.relative_span(2..5, Before).unwrap();
        assert_eq!(stream.logical_identity(4), Some(first.advance(1)));
        assert_eq!(stream.resolve_span(anchor), Some(4..4));
        stream.finish();
        assert_eq!(stream.resolve_span(span), Some(2..5));
        assert_eq!(stream.resolve_identity(first), Some(3));
        stream.clear();
        stream.push(PaintOperation::StartLayer(Bounds::default()));
        assert_eq!(stream.resolve_identity(first), None);
    }

    #[test]
    fn identity_resolution_prunes_native_subtrees_and_rejects_retired_coordinates() {
        let source = primitives(10);
        let mut old = Operations::default();
        for _ in 0..128 { old.share(&source, 1..7); }
        let old_ids: Vec<_> = (0..old.len()).map(|i| old.logical_identity(i).unwrap()).collect();
        let mut next = old.with_spliced_ranges(&old, &[(3..8, 30..34), (257..257, 30..34), (600..610, 0..0)]).unwrap();
        for i in 0..next.len() {
            let id = next.logical_identity(i).unwrap();
            assert_eq!(next.resolve_identity(id), Some(i));
        }
        for i in (3..8).chain(600..610) {
            assert_eq!(next.resolve_identity(old_ids[i]), None);
        }
        for (i, id) in old_ids.iter().copied().enumerate() {
            assert_eq!(old.resolve_identity(id), Some(i));
        }
        next.compact();
        next.segments.validate();
        for i in 0..next.len() {
            assert_eq!(next.resolve_identity(next.logical_identity(i).unwrap()), Some(i));
        }
    }

    #[test]
    fn logical_occurrences_survive_splits_and_distinguish_aliased_replacements() {
        let old = primitives(8);
        let mut next = old.with_spliced_ranges(&old, &[
            (1..1, 4..6), (3..5, 4..6),
        ]).unwrap();
        let retained = [(0, 0), (1, 3), (2, 4), (5, 7), (6, 8), (7, 9)];
        for (source, destination) in retained {
            assert_eq!(old.logical_identity(source), next.logical_identity(destination));
        }
        assert_eq!(next.storage_identity(1), next.storage_identity(5));
        assert_ne!(next.logical_identity(1), next.logical_identity(5));
        assert_ne!(next.logical_identity(1), old.logical_identity(4));
        let ids: Vec<_> = (0..next.len()).map(|index| next.logical_identity(index).unwrap()).collect();
        let unique: std::collections::HashSet<_> = ids.iter().copied().collect();
        assert_eq!(unique.len(), next.len());
        next.compact();
        assert!(ids.into_iter().eq((0..next.len()).map(|index| next.logical_identity(index).unwrap())));
        let removed = next.with_spliced_ranges(&old, &[(1..3, 0..0)]).unwrap();
        assert_eq!(removed.logical_identity(1), old.logical_identity(1));
        let replaced = old.with_spliced_ranges(&old, &[(0..8, 0..8)]).unwrap();
        assert_eq!(replaced.storage_identity(0), old.storage_identity(0));
        assert_ne!(replaced.logical_identity(0), old.logical_identity(0));
    }

    #[test]
    fn fresh_replay_coalesces_independently_of_other_instance_allocations() {
        let source = primitives(8);
        let mut replay = Operations::default();
        replay.share(&source, 0..1);
        let first = replay.logical_identity(0).unwrap();
        for index in 1..8 {
            let other = primitives(1);
            replay.share(&source, index..index + 1);
            assert_eq!(replay.logical_identity(index), Some(first.advance(index)));
            assert_ne!(replay.logical_identity(index), other.logical_identity(0));
        }
        assert_eq!(replay.segments.len(), 1);

        // An inherited tail must not extend into an already existing logical
        // instance, even when its physical page is the same.
        let prefix = source.with_spliced_ranges(&source, &[(4..8, 0..0)]).unwrap();
        let mut snapshot = Operations::default();
        snapshot.share(&prefix, 0..4);
        snapshot.share(&source, 4..8);
        assert_eq!(snapshot.logical_identity(3), source.logical_identity(3));
        assert_ne!(snapshot.logical_identity(4), source.logical_identity(4));
    }

    #[test]
    fn animation_operations_follow_shared_and_spliced_native_pages() {
        let mut unit = primitives(3);
        unit.push(PaintOperation::Primitive(Primitive::Quad(Quad {
            animation_id: Some(crate::SceneAnimationId(7)),
            ..Quad::default()
        })));
        unit.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        unit.finish();
        let mut old = Operations::default();
        for _ in 0..128 { old.share(&unit, 0..5); }
        old.finish();
        let next = old.with_spliced_ranges(&unit, &[(0..2, 0..1), (30..35, 0..5)]).unwrap();
        next.segments.validate();
        for range in [0..next.len(), 2..19, 100..250, next.len() - 4..next.len()] {
            let expected: Vec<_> = next.range(range.clone()).views().enumerate()
                .filter_map(|(offset, op)| match op {
                    PaintOperationRef::Primitive(primitive) if primitive.animation_id().is_some() => Some(range.start + offset),
                    _ => None,
                }).collect();
            let actual: Vec<_> = next.animation_operations(range).map(|(index, _)| index).collect();
            assert_eq!(actual, expected);
        }
        assert_eq!(old.animation_operations(0..old.len()).count(), 128);
        assert!(unit.range_is_replayable(0..unit.len()));
    }

    #[test]
    fn scope_splice_shares_balanced_directory_subtrees() {
        let mut unit = primitives(1);
        unit.push(PaintOperation::StartLayer(Bounds::default()));
        unit.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        unit.push(PaintOperation::EndLayer);
        unit.finish();
        let mut old = Operations::default();
        for _ in 0..512 { old.share(&unit, 0..4); }
        let next = old.with_spliced_ranges(&unit, &[(4..8, 0..1), (1000..1000, 0..4)]).unwrap();
        assert!(next.segments.shared_nodes(&old.segments) >= 16);
        next.segments.validate();
        let expected: Vec<_> = next.views().enumerate()
            .filter_map(|(index, operation)| {
                let change = ScopeChange::of(operation);
                (change != ScopeChange::None).then_some((index, change))
            }).collect();
        assert_eq!(next.scope_events(0..next.len(), u8::MAX).collect::<Vec<_>>(), expected);
        assert!(next.boundary_at(next.len()).independent());
        for (index, change) in expected {
            assert_eq!(next.boundary_at(index + 1).independent(), change == ScopeChange::EndLayer);
        }
        assert_eq!(old.scope_events(0..old.len(), u8::MAX).count(), 1024);
    }

    #[test]
    fn variable_splice_rebases_sparse_scope_boundaries() {
        let mut old = primitives(1);
        old.push(PaintOperation::StartLayer(Bounds::default()));
        old.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        old.push(PaintOperation::EndLayer);
        old.push(PaintOperation::StartLayer(Bounds::default()));
        old.push(PaintOperation::EndLayer);
        old.finish();

        let inserted = primitives(2);
        let next = old.with_spliced_ranges(&inserted, &[(1..4, 0..2)]).unwrap();
        assert_eq!(next.len(), 5);
        assert_eq!(next.storage_identity(3), old.storage_identity(4));
        assert_eq!(next.storage_identity(4), old.storage_identity(5));
        assert_eq!(next.scope_events(0..next.len(), u8::MAX).collect::<Vec<_>>(),
            vec![(3, ScopeChange::StartLayer), (4, ScopeChange::EndLayer)]);
        assert!(!next.boundary_at(4).independent());
        assert!(next.range_is_replayable(3..5));
        assert!(old.with_spliced_ranges(&inserted, &[(2..2, 0..1)]).is_none());
        assert!(old.with_spliced_ranges(&inserted, &[(1..2, 0..0)]).is_none());
        assert!(inserted.with_spliced_ranges(&old, &[(0..0, 2..2)]).is_none());
    }

    #[test]
    fn variable_splice_rejects_invalid_batch_without_source_mutation() {
        let old = primitives(8);
        let replacement = primitives(3);
        let identity = old.storage_identity(4);
        for edits in [
            vec![(1..4, 0..1), (3..5, 1..2)],
            vec![(4..5, 0..1), (1..2, 1..2)],
            vec![(0..9, 0..1)],
            vec![(0..1, 0..4)],
            vec![(3..2, 0..1)],
            vec![(0..1, 2..1)],
        ] {
            assert!(old.with_spliced_ranges(&replacement, &edits).is_none());
            assert_eq!(old.len(), 8);
            assert_eq!(old.storage_identity(4), identity);
        }
        let mut pending = Operations::default();
        pending.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        assert!(old.with_spliced_ranges(&pending, &[(0..1, 0..1)]).is_none());
        assert!(pending.with_spliced_ranges(&replacement, &[]).is_none());
        let unchanged = old.with_spliced_ranges(&replacement, &[]).unwrap();
        assert!(unchanged.same_physical_ranges(&old));
        let deleted = old.with_spliced_ranges(&replacement, &[(0..8, 0..0)]).unwrap();
        assert_eq!(deleted.len(), 0);
    }

    #[test]
    fn variable_splice_matches_exhaustive_two_edit_reference() {
        let old = primitives(6);
        let replacement = primitives(3);
        for a in 0..=6 {
            for b in a..=6 {
                for c in b..=6 {
                    for d in c..=6 {
                        for first in 0..=3 {
                            for second in 0..=3 {
                                let next = old.with_spliced_ranges(&replacement, &[
                                    (a..b, 0..first), (c..d, 0..second),
                                ]).unwrap();
                                let expected = (0..a).map(|i| old.storage_identity(i))
                                    .chain((0..first).map(|i| replacement.storage_identity(i)))
                                    .chain((b..c).map(|i| old.storage_identity(i)))
                                    .chain((0..second).map(|i| replacement.storage_identity(i)))
                                    .chain((d..6).map(|i| old.storage_identity(i)));
                                assert!(expected.eq((0..next.len()).map(|i| next.storage_identity(i))));
                                let retained = (0..a).chain(b..c).chain(d..6);
                                let retained_destinations = (0..a)
                                    .chain(a + first..a + first + c - b)
                                    .chain(a + first + c - b + second..next.len());
                                for (source, destination) in retained.zip(retained_destinations) {
                                    assert_eq!(old.logical_identity(source), next.logical_identity(destination));
                                }
                                let unique: std::collections::HashSet<_> = (0..next.len())
                                    .map(|index| next.logical_identity(index).unwrap()).collect();
                                assert_eq!(unique.len(), next.len());
                            }
                        }
                    }
                }
            }
        }
    }
}
