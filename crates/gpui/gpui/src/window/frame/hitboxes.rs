//! UI-owned immutable hitbox pages. A retained scroll range shares the
//! original geometry and publishes only its placement, not a second bitmap
//! of hitbox coordinates. Clips remain in window space.
use crate::{Bounds, Hitbox, HitboxId, Pixels, Point, point, px};
use std::{ops::Range, rc::Rc};
use crate::window::native_occurrences::{OccurrenceDirectory, OccurrenceId, OccurrencePage, OccurrenceSpan, OccurrenceWriter};

const PAGE_LEN: usize = 128;

#[derive(Clone, Copy, Default, PartialEq)]
pub(in crate::window) struct Translation {
    x: f64,
    y: f64,
}

impl Translation {
    fn shifted(self, delta: Point<Pixels>) -> Self {
        Self { x: self.x + f64::from(delta.x.0), y: self.y + f64::from(delta.y.0) }
    }

    #[inline]
    pub(in crate::window) fn bounds(self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        if self == Self::default() { return bounds; }
        Bounds::new(point(
            px((f64::from(bounds.origin.x.0) + self.x) as f32),
            px((f64::from(bounds.origin.y.0) + self.y) as f32),
        ), bounds.size)
    }
}

// One conservative spatial summary per physical page, not per replay span.
struct HitboxPage {
    records: Vec<Hitbox>,
    envelope: Option<PageEnvelope>,
    min_id: u64,
    max_id: u64,
    dense_ids: bool,
}

impl HitboxPage {
    fn new(records: Vec<Hitbox>) -> Self {
        let envelope = PageEnvelope::new(&records);
        let first = records[0].id.0;
        let (mut min_id, mut max_id, mut dense_ids) = (first, first, true);
        for (index, hitbox) in records.iter().enumerate().skip(1) {
            let id = hitbox.id.0;
            min_id = min_id.min(id);
            max_id = max_id.max(id);
            dense_ids &= first.checked_add(index as u64) == Some(id);
        }
        Self { records, envelope, min_id, max_id, dense_ids }
    }

    #[inline]
    fn find(&self, start: usize, len: usize, id: HitboxId) -> Option<&Hitbox> {
        if id.0 < self.min_id || id.0 > self.max_id { return None; }
        if self.dense_ids {
            let index = usize::try_from(id.0.checked_sub(self.min_id)?).ok()?;
            return (start..start + len).contains(&index).then(|| &self.records[index]);
        }
        self.records[start..start + len].iter().find(|hitbox| hitbox.id == id)
    }
}

struct PageEnvelope {
    min: Point<Pixels>,
    max_origin: Point<Pixels>,
    max_size: crate::Size<Pixels>,
}

impl PageEnvelope {
    fn new(records: &[Hitbox]) -> Option<Self> {
        // Tiny pages are cheaper to scan than to index.
        if records.len() < 16 {
            return None;
        }
        let first = records.first()?.bounds;
        let mut result = Self {
            min: first.origin,
            max_origin: first.origin,
            max_size: first.size,
        };
        for hitbox in records {
            let bounds = hitbox.bounds;
            let mask = hitbox.content_mask.bounds;
            if ![
                bounds.origin.x.0, bounds.origin.y.0, bounds.size.width.0, bounds.size.height.0,
                mask.origin.x.0, mask.origin.y.0, mask.size.width.0, mask.size.height.0,
            ].iter().all(|value| value.is_finite())
                || bounds.size.width.0 < 0.0 || bounds.size.height.0 < 0.0
                || mask.size.width.0 < 0.0 || mask.size.height.0 < 0.0
                || !mask.right().0.is_finite() || !mask.bottom().0.is_finite()
            {
                return None;
            }
            result.min.x.0 = result.min.x.0.min(bounds.origin.x.0);
            result.min.y.0 = result.min.y.0.min(bounds.origin.y.0);
            result.max_origin.x.0 = result.max_origin.x.0.max(bounds.origin.x.0);
            result.max_origin.y.0 = result.max_origin.y.0.max(bounds.origin.y.0);
            result.max_size.width.0 = result.max_size.width.0.max(bounds.size.width.0);
            result.max_size.height.0 = result.max_size.height.0.max(bounds.size.height.0);
        }
        Some(result)
    }

    fn may_hit(&self, position: Point<Pixels>, translation: Translation) -> bool {
        let low = translation.bounds(Bounds::new(self.min, self.max_size)).origin;
        let high = translation.bounds(Bounds::new(self.max_origin, self.max_size)).bottom_right();
        // The exact test intersects rectangles and reconstructs their width.
        // Allow conservative floating-point roundoff at that final edge.
        fn axis(value: f32, low: f32, high: f32) -> bool {
            if !low.is_finite() || !high.is_finite() || !value.is_finite() {
                return true;
            }
            let margin = f64::from(low.abs().max(high.abs()).max(1.0))
                * f64::from(f32::EPSILON) * 8.0;
            f64::from(value) >= f64::from(low) - margin
                && f64::from(value) <= f64::from(high) + margin
        }
        axis(position.x.0, low.x.0, high.x.0)
            && axis(position.y.0, low.y.0, high.y.0)
    }
}

#[derive(Clone)]
struct Span {
    owner: Rc<HitboxPage>,
    start: usize,
    len: usize,
    first: OccurrenceId,
    translation: Translation,
}

impl OccurrencePage for Span {
    fn len(&self) -> usize { self.len }
    fn first(&self) -> OccurrenceId { self.first }
    fn slice(&self, range: Range<usize>) -> Self {
        Self { owner: self.owner.clone(), start: self.start + range.start,
            len: range.len(), first: self.first.advance(range.start), translation: self.translation }
    }
}

impl Span {
    fn records(&self, base: usize, range: Range<usize>) -> &[Hitbox] {
        let start = self.start + range.start.max(base) - base;
        let end = self.start + range.end.min(base + self.len) - base;
        &self.owner.records[start..end]
    }
}

#[derive(Default)]
pub(crate) struct HitboxStore {
    spans: OccurrenceDirectory<Span>,
    pending: Vec<Hitbox>,
    pending_first: Option<OccurrenceId>,
    writer: OccurrenceWriter,
    len: usize,
}

impl HitboxStore {
    pub(crate) fn len(&self) -> usize { self.len }
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }
    pub(in crate::window) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        use crate::diagnostics::frame_storage::Kind;
        accounting.add(&self.pending, Kind::Hitbox);
        self.spans.account(accounting, Kind::Hitbox, |span, accounting| {
            accounting.add(&span.owner.records, Kind::Hitbox);
        });
    }

    pub(in crate::window) fn capacity(&self) -> usize {
        self.spans.capacity() + self.pending.capacity()
    }
    pub(in crate::window) fn contains(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
    }

    fn identity_at(&self, index: usize) -> Option<OccurrenceId> {
        if index >= self.len { return None; }
        let sealed = self.spans.weight();
        if index >= sealed { return Some(self.pending_first?.advance(index - sealed)); }
        self.spans.identity_at(index)
    }

    pub(in crate::window) fn capture_span(&self, range: Range<usize>) -> Option<OccurrenceSpan> {
        OccurrenceSpan::capture(self.len, range, |index| self.identity_at(index))
    }

    pub(in crate::window) fn resolve_span(&self, span: OccurrenceSpan) -> Option<Range<usize>> {
        span.resolve(|id| {
            if let Some(first) = self.pending_first {
                if let Some(local) = first.local(id, self.pending.len()) {
                    return Some(self.spans.weight() + local);
                }
            }
            self.spans.resolve(id)
        })
    }

    pub(crate) fn push(&mut self, hitbox: Hitbox) {
        self.pack_sparse_tail();
        self.push_pending(hitbox);
    }

    #[inline]
    fn push_pending(&mut self, hitbox: Hitbox) {
        let id = self.writer.reserve(1);
        if self.pending_first.is_some_and(|first| first.advance(self.pending.len()) != id) {
            self.seal_pending();
        }
        if self.pending.is_empty() { self.pending_first = Some(id); }
        self.pending.push(hitbox);
        self.len += 1;
        if self.pending.len() == PAGE_LEN { self.seal_pending(); }
    }

    fn pack_sparse_tail(&mut self) {
        if !self.pending.is_empty() { return; }
        let Some(last) = self.spans.last() else { return; };
        if last.len * 4 >= last.owner.records.len()
            || !self.writer.can_append(last.first.advance(last.len), 1) { return; }
        let span = self.spans.pop_last().unwrap();
        self.pending_first = Some(span.first);
        self.pending.extend(span.owner.records[span.start..span.start + span.len].iter().map(|hitbox| {
            let mut hitbox = hitbox.clone();
            hitbox.bounds = span.translation.bounds(hitbox.bounds);
            hitbox
        }));
        debug_assert!(self.pending.len() < PAGE_LEN);
    }

    pub(in crate::window) fn freeze(&mut self) {
        self.pack_sparse_tail();
        self.seal_pending();
    }

    fn seal_pending(&mut self) {
        if self.pending.is_empty() { return; }
        let records = std::mem::take(&mut self.pending);
        let owner = Rc::new(HitboxPage::new(records));
        self.spans.push(Span {
            start: 0, len: owner.records.len(),
            first: self.pending_first.take().expect("pending hitbox identity"),
            owner, translation: Translation::default(),
        });
    }

    pub(in crate::window) fn slices(&self, range: Range<usize>)
        -> impl DoubleEndedIterator<Item = (&[Hitbox], Translation)>
    {
        assert!(self.contains(&range));
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)
            ..range.end.saturating_sub(pending_start)];
        self.spans.range(range.clone())
            .map(move |(base, span)| (span.records(base, range.clone()), span.translation))
            .chain(std::iter::once((tail, Translation::default())))
            .filter(|(slice, _)| !slice.is_empty())
    }

    /// Filter physical pages before projecting individual rectangles. Sparse
    /// slices use the same page envelope; it can only admit extra candidates.
    pub(in crate::window) fn candidate_slices(
        &self,
        range: Range<usize>,
        position: Point<Pixels>,
        delta: Point<Pixels>,
    ) -> impl DoubleEndedIterator<Item = (&[Hitbox], Translation)> {
        assert!(self.contains(&range));
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)
            ..range.end.saturating_sub(pending_start)];
        self.spans.range(range.clone())
            .filter_map(move |(base, span)| {
                let translation = span.translation.shifted(delta);
                span.owner.envelope.as_ref()
                    .is_none_or(|envelope| envelope.may_hit(position, translation))
                    .then(|| (span.records(base, range.clone()), translation))
            })
            .chain(std::iter::once((tail, Translation::default().shifted(delta))))
            .filter(|(slice, _)| !slice.is_empty())
    }

    // Geometry is materialized only for APIs that return individual hitboxes.
    // Hit testing and admission use borrowed slices directly.
    #[cfg(test)]
    pub(in crate::window) fn range(&self, range: Range<usize>)
        -> impl DoubleEndedIterator<Item = Hitbox> + '_
    {
        self.slices(range).flat_map(|(slice, translation)| {
            slice.iter().map(move |hitbox| {
                let mut hitbox = hitbox.clone();
                hitbox.bounds = translation.bounds(hitbox.bounds);
                hitbox
            })
        })
    }

    #[cfg(test)]
    pub(in crate::window) fn iter(&self) -> impl DoubleEndedIterator<Item = Hitbox> + '_ {
        self.range(0..self.len)
    }

    /// Find the first logical occurrence, as the old flat iterator did.
    /// Only the matching rectangle needs projection, not every preceding
    /// hitbox. Returning a value also ends the frame borrow before paint.
    pub(in crate::window) fn bounds_for_id(&self, id: HitboxId) -> Option<Bounds<Pixels>> {
        self.geometry_for_id(id).map(|(bounds, _)| bounds)
    }

    pub(in crate::window) fn clipped_bounds_for_id(&self, id: HitboxId) -> Option<Bounds<Pixels>> {
        self.geometry_for_id(id).map(|(bounds, clip)| bounds.intersect(&clip))
    }

    fn geometry_for_id(&self, id: HitboxId) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        for (_, span) in self.spans.range(0..self.spans.weight()) {
            if let Some(hitbox) = span.owner.find(span.start, span.len, id) {
                return Some((span.translation.bounds(hitbox.bounds), hitbox.content_mask.bounds));
            }
        }
        self.pending.iter().find(|hitbox| hitbox.id == id)
            .map(|hitbox| (hitbox.bounds, hitbox.content_mask.bounds))
    }

    pub(in crate::window) fn any_at(&self, range: Range<usize>, position: Point<Pixels>, delta: Point<Pixels>) -> bool {
        self.candidate_slices(range, position, delta).any(|(slice, translation)| {
            slice.iter().any(|hitbox| {
                hitbox.content_mask.bounds.contains(&position)
                    && translation.bounds(hitbox.bounds).contains(&position)
            })
        })
    }

    pub(in crate::window) fn share(&mut self, source: &Self, range: Range<usize>, delta: Point<Pixels>) {
        assert!(source.contains(&range));
        if range.is_empty() { return; }
        for (base, span) in source.spans.range(range.clone()) {
            let begin = range.start.max(base);
            let end = range.end.min(base + span.len);
            let start = span.start + begin - base;
            let len = end - begin;
            let translation = span.translation.shifted(delta);
            let adjacent = self.pending.is_empty() && self.spans.last().is_some_and(|last|
                Rc::ptr_eq(&last.owner, &span.owner) && last.start + last.len == start
                    && last.translation == translation && self.writer.can_append(last.first.advance(last.len), len));
            if adjacent {
                self.writer.reserve(len);
                self.len += len;
                self.spans.extend_last(|last| last.len += len);
                continue;
            }

            self.pack_sparse_tail();
            if !self.pending.is_empty() && len * 4 < span.owner.records.len() {
                for hitbox in &span.owner.records[start..start + len] {
                    let mut hitbox = hitbox.clone();
                    hitbox.bounds = translation.bounds(hitbox.bounds);
                    self.push_pending(hitbox);
                }
                continue;
            }
            self.seal_pending();
            self.len += len;
            self.spans.push(Span { owner: span.owner.clone(), start, len,
                first: self.writer.reserve(len), translation });
        }
        let pending_start = source.len - source.pending.len();
        let translation = Translation::default().shifted(delta);
        for hitbox in &source.pending[range.start.saturating_sub(pending_start)
            ..range.end.saturating_sub(pending_start)]
        {
            let mut hitbox = hitbox.clone();
            hitbox.bounds = translation.bounds(hitbox.bounds);
            self.push(hitbox);
        }
    }

    /// Stable ranges adopt the native directory subtree, including logical
    /// occurrence identities. Entering ranges get distinct fresh identities.
    pub(in crate::window) fn with_spliced_records(
        &self, replacement: &Self, plan: &super::RecordSplicePlan,
    ) -> Option<Self> {
        if !self.pending.is_empty() || !replacement.pending.is_empty()
            || !plan.matches_sources(self.len, replacement.len) { return None; }
        let mut result = Self::default();
        plan.visit_ranges(|source, range| {
            let len = range.len();
            match source {
                super::SpliceSource::Retained => result.spans.append_slice(&self.spans, range),
                super::SpliceSource::Replacement => {
                    for (base, span) in replacement.spans.range(range.clone()) {
                        let mut page = span.slice(range.start.max(base)-base..range.end.min(base+span.len)-base);
                        page.first = result.writer.reserve(page.len);
                        result.spans.push(page);
                    }
                }
            }
            result.len += len;
        });
        debug_assert_eq!(result.len, plan.len());
        Some(result)
    }

    pub(in crate::window) fn translate_committed(&mut self, range: Range<usize>, delta: Point<Pixels>) {
        assert!(self.pending.is_empty() && self.contains(&range));
        if range.is_empty() || delta == Point::default() { return; }
        self.spans.map_range(range, |span| span.translation = span.translation.shifted(delta));
    }

    pub(in crate::window) fn truncate(&mut self, len: usize) {
        if len >= self.len { return; }
        let pending_start = self.spans.weight();
        if len >= pending_start {
            self.pending.truncate(len - pending_start);
            if self.pending.is_empty() { self.pending_first = None; }
            else { self.seal_pending(); }
        } else {
            self.pending.clear();
            self.pending_first = None;
            self.spans.truncate(len);
        }
        self.len = len;
    }

    pub(in crate::window) fn clear(&mut self) {
        self.pending.clear();
        let pending = &mut self.pending;
        self.spans.clear(|span| {
            if let Ok(owner) = Rc::try_unwrap(span.owner)
                && owner.records.capacity() > pending.capacity()
            {
                *pending = owner.records;
                pending.clear();
            }
        });
        self.pending_first = None;
        self.writer.clear();
        self.len = 0;
    }

    pub(in crate::window) fn trim_for_reuse(&mut self, _current: &Self) {
        // Immutable directory allocations retire with their last owner.
    }

    pub(in crate::window) fn trim(&mut self, force: bool, floor: usize) {
        if force { self.pending.shrink_to(floor.min(PAGE_LEN)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentMask, HitboxBehavior, size, window::hitbox::HitboxId};

    fn hitbox(index: usize) -> Hitbox {
        let bounds = Bounds::new(point(px(0.), px(index as f32)), size(px(10.), px(1.)));
        Hitbox {
            id: HitboxId(index as u64), bounds,
            content_mask: ContentMask::new(Bounds::new(point(px(0.), px(0.)), size(px(100.), px(1000.)))),
            behavior: HitboxBehavior::Normal,
        }
    }

    #[test]
    fn variable_hitbox_splice_shares_translated_pages_and_fixed_clips() {
        let mut old = HitboxStore::default();
        for i in 0..PAGE_LEN * 2 { old.push(hitbox(i)); }
        old.freeze();
        old.translate_committed(20..150, point(px(2.), px(-5.)));
        let mut replacement = HitboxStore::default();
        for i in 500..504 { replacement.push(hitbox(i)); }
        replacement.freeze();
        replacement.translate_committed(0..4, point(px(1.), px(-10.)));
        let plan = super::super::RecordSplicePlan::new(old.len(), replacement.len(), &[
            (5..5, 0..1), (20..25, 1..4), (130..132, 4..4),
        ]).unwrap();
        let expected = old.range(0..5)
            .chain(replacement.range(0..1))
            .chain(old.range(5..20))
            .chain(replacement.range(1..4))
            .chain(old.range(25..130))
            .chain(old.range(132..old.len()))
            .collect::<Vec<_>>();
        let next = old.with_spliced_records(&replacement, &plan).unwrap();
        assert_eq!(next.len(), expected.len());
        assert!(next.spans.iter().all(|span| old.spans.iter()
            .chain(replacement.spans.iter()).any(|source| Rc::ptr_eq(&span.owner, &source.owner))));
        assert!(next.pending.is_empty());
        old.clear();
        replacement.clear();
        for (actual, expected) in next.iter().zip(expected) {
            assert_eq!(actual.id, expected.id);
            assert_eq!(actual.bounds, expected.bounds);
            assert_eq!(actual.content_mask, expected.content_mask);
        }
        assert!(old.with_spliced_records(&replacement, &plan).is_none());
    }

    #[test]
    fn relative_hitbox_spans_preserve_suffix_occurrences_not_payload_aliases() {
        let mut old = HitboxStore::default();
        for i in 0..PAGE_LEN * 8 { old.push(hitbox(i)); }
        let suffix = old.capture_span(PAGE_LEN*4..PAGE_LEN*4+3).unwrap();
        let retired = old.capture_span(2..4).unwrap();
        old.freeze();
        let mut incoming = HitboxStore::default();
        incoming.share(&old, 2..5, Point::default());
        incoming.freeze();
        let fresh = incoming.capture_span(0..3).unwrap();
        assert_ne!(old.capture_span(2..5), Some(fresh));
        let plan = super::super::RecordSplicePlan::new(old.len(), incoming.len(), &[(2..4, 0..3)]).unwrap();
        let mut next = old.with_spliced_records(&incoming, &plan).unwrap();
        assert_eq!(next.resolve_span(suffix), Some(PAGE_LEN*4+1..PAGE_LEN*4+4));
        assert!(next.resolve_span(retired).is_none());
        assert!(next.resolve_span(fresh).is_none());
        next.translate_committed(PAGE_LEN*4+1..PAGE_LEN*4+4, point(px(1.), px(2.)));
        assert_eq!(next.resolve_span(suffix), Some(PAGE_LEN*4+1..PAGE_LEN*4+4));
        let mut whole = HitboxStore::default();
        whole.spans.append_slice(&old.spans, 0..old.len());
        assert!(whole.spans.shared_root(&old.spans));

        let len = next.len();
        next.push(hitbox(10000));
        let abandoned = next.capture_span(len..len+1).unwrap();
        next.truncate(len);
        next.push(hitbox(10000));
        assert!(next.resolve_span(abandoned).is_none());
    }

    #[test]
    fn candidate_pages_preserve_exact_hits_after_translation_and_splitting() {
        let mut store = HitboxStore::default();
        for index in 0..PAGE_LEN * 4 {
            store.push(hitbox(index));
        }
        store.freeze();
        store.translate_committed(17..PAGE_LEN * 3 + 5, point(px(2.25), px(-19.75)));
        for y in -30..600 {
            let position = point(px(5.), px(y as f32 + 0.25));
            let expected: Vec<_> = store.slices(0..store.len()).flat_map(|(slice, translation)| {
                slice.iter().filter(move |hitbox| {
                    translation.bounds(hitbox.bounds).intersect(&hitbox.content_mask.bounds)
                        .contains(&position)
                }).map(|hitbox| hitbox.id)
            }).collect();
            let actual: Vec<_> = store.candidate_slices(0..store.len(), position, Point::default())
                .flat_map(|(slice, translation)| {
                    slice.iter().filter(move |hitbox| {
                        translation.bounds(hitbox.bounds).intersect(&hitbox.content_mask.bounds)
                            .contains(&position)
                    }).map(|hitbox| hitbox.id)
                }).collect();
            assert_eq!(actual, expected);
        }
        let position = point(px(5.), px(450.));
        let candidates: usize = store.candidate_slices(0..store.len(), position, Point::default())
            .map(|(slice, _)| slice.len()).sum();
        assert!(candidates < PAGE_LEN * 2, "unrelated pages should not be projected");
    }

    #[test]
    fn id_lookup_matches_first_logical_occurrence_across_cuts_and_replays() {
        let mut source = HitboxStore::default();
        for index in 0..PAGE_LEN * 3 { source.push(hitbox(index)); }
        source.freeze();
        let mut target = HitboxStore::default();
        target.share(&source, 20..PAGE_LEN + 5, point(px(3.), px(7.)));
        target.share(&source, 0..PAGE_LEN * 3, Point::default());
        target.freeze();
        target.translate_committed(4..32, point(px(2.), px(-5.)));
        // Mixed ID order and repeated IDs retain first-occurrence semantics.
        for index in (1000..1000 + PAGE_LEN).rev() { target.push(hitbox(index)); }
        target.push(hitbox(4000));
        for index in (0..PAGE_LEN * 3).chain(990..1000 + PAGE_LEN).chain([4000, 9999]) {
            let id = HitboxId(index as u64);
            let expected = target.iter().find(|hitbox| hitbox.id == id).map(|hitbox| hitbox.bounds);
            assert_eq!(target.bounds_for_id(id), expected, "id {index}");
        }
    }

    #[test]
    fn invalid_geometry_disables_page_rejection() {
        let mut records: Vec<_> = (0..PAGE_LEN).map(hitbox).collect();
        records[4].bounds.origin.y = px(f32::NAN);
        assert!(PageEnvelope::new(&records).is_none());
    }

    #[test]
    fn committed_translation_splits_only_descriptors_and_keeps_fixed_clips() {
        let mut store = HitboxStore::default();
        for index in 0..PAGE_LEN * 2 { store.push(hitbox(index)); }
        store.freeze();
        let owners = [store.spans[0].owner.clone(), store.spans[1].owner.clone()];
        let before = store.iter().collect::<Vec<_>>();
        let moved = 17..PAGE_LEN + 11;
        store.translate_committed(moved.clone(), point(px(0.), px(-5.)));
        assert_eq!(store.spans.len(), 4);
        assert_eq!(store.len(), before.len());
        assert!(store.spans.iter().all(|span| owners.iter().any(|owner| Rc::ptr_eq(owner, &span.owner))));
        for (index, actual) in store.iter().enumerate() {
            assert_eq!(actual.id, before[index].id);
            assert_eq!(actual.content_mask, before[index].content_mask);
            assert_eq!(actual.bounds.origin.y, before[index].bounds.origin.y
                + if moved.contains(&index) { px(-5.) } else { px(0.) });
        }
        store.translate_committed(moved, point(px(0.), px(5.)));
        assert_eq!(store.spans.len(), 4, "stable range never fragments further");
        for (actual, before) in store.iter().zip(before) {
            assert_eq!(actual.bounds, before.bounds);
        }
    }

    #[test]
    fn aligned_scroll_placement_reuses_unique_directory_and_detaches_shared_paths() {
        let mut store = HitboxStore::default();
        for index in 0..PAGE_LEN * 40 { store.push(hitbox(index)); }
        store.freeze();
        let range = PAGE_LEN * 8..PAGE_LEN * 20;
        let initial = store.spans.root_address();
        for _ in 0..4 {
            store.translate_committed(range.clone(), point(px(1.), px(-1.)));
            assert_eq!(store.spans.root_address(), initial);
        }
        let id = HitboxId((range.start + 1) as u64);
        let before = store.bounds_for_id(id).unwrap();
        let mut shared = HitboxStore::default();
        shared.spans.append_slice(&store.spans, 0..store.len());
        shared.len = store.len();
        store.translate_committed(range.clone(), point(px(2.), px(-3.)));
        assert_ne!(store.spans.root_address(), initial);
        assert_eq!(shared.bounds_for_id(id), Some(before));
        assert_eq!(store.bounds_for_id(id).unwrap().origin, before.origin + point(px(2.), px(-3.)));
        assert_eq!(store.spans.len(), shared.spans.len());
    }

    #[test]
    fn projected_pages_share_storage_and_keep_fixed_clip() {
        let mut source = HitboxStore::default();
        for index in 0..PAGE_LEN * 2 { source.push(hitbox(index)); }
        source.freeze();
        let mut target = HitboxStore::default();
        target.share(&source, 0..source.len(), point(px(0.), px(-10.)));
        assert!(Rc::ptr_eq(&source.spans[0].owner, &target.spans[0].owner));
        assert!(Rc::ptr_eq(&source.spans[1].owner, &target.spans[1].owner));
        let first = target.iter().next().unwrap();
        assert_eq!(first.bounds.origin.y, px(-10.));
        assert_eq!(target.bounds_for_id(first.id), Some(first.bounds));
        assert_eq!(target.bounds_for_id(HitboxId(u64::MAX)), None);
        assert_eq!(first.content_mask, source.iter().next().unwrap().content_mask);
        assert_eq!(source.iter().next().unwrap().bounds.origin.y, px(0.));
        let mut second = HitboxStore::default();
        second.share(&target, 0..target.len(), point(px(0.), px(12.)));
        assert!(Rc::ptr_eq(&source.spans[0].owner, &second.spans[0].owner));
        assert_eq!(second.iter().next().unwrap().bounds.origin.y, px(2.));
        assert!(second.any_at(0..1, point(px(5.), px(2.5)), Point::default()));
        assert!(!second.any_at(0..1, point(px(5.), px(2.5)), point(px(0.), px(10.))));
        second.truncate(PAGE_LEN + 1);
        source.clear();
        target.clear();
        assert_eq!(second.iter().rev().next().unwrap().bounds.origin.y, px(PAGE_LEN as f32 + 2.));
    }

    #[test]
    fn consecutive_single_row_replays_coalesce_before_materializing() {
        let mut source = HitboxStore::default();
        for index in 0..PAGE_LEN { source.push(hitbox(index)); }
        source.freeze();
        let mut target = HitboxStore::default();
        let delta = point(px(0.), px(5.));
        for index in 0..PAGE_LEN {
            target.share(&source, index..index + 1, delta);
            assert_eq!(target.len(), index + 1);
        }
        target.freeze();
        assert_eq!(target.spans.len(), 1);
        assert!(Rc::ptr_eq(&source.spans[0].owner, &target.spans[0].owner));
        assert_eq!(target.iter().last().unwrap().bounds.origin.y, px(PAGE_LEN as f32 + 4.));
    }

    #[test]
    fn sparse_fragments_pack_without_retaining_unrelated_pages() {
        let mut source = HitboxStore::default();
        for index in 0..PAGE_LEN * 2 { source.push(hitbox(index)); }
        let mut target = HitboxStore::default();
        target.share(&source, 1..2, point(px(0.), px(3.)));
        target.share(&source, PAGE_LEN..PAGE_LEN + 1, Point::default());
        assert_eq!(target.pending.len(), 2);
        assert!(source.spans.iter().all(|span| Rc::strong_count(&span.owner) == 1));
        assert_eq!(target.iter().map(|hitbox| hitbox.bounds.origin.y).collect::<Vec<_>>(),
            vec![px(4.), px(PAGE_LEN as f32)]);
    }
}
