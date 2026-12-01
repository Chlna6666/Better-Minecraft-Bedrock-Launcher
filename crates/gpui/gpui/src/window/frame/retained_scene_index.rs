//! Entity lookup into the authoritative frame fragment log.
//! Links live in the fragments, so each owner needs only three integers;
//! replay never copies a per-owner heap allocation.

use super::*;
use crate::window::view_retention::StructuralRecordProof;

pub(in crate::window) struct Entry<I = RecordId> {
    first: I,
    last: I,
    len: usize,
}

struct Segments<'a> {
    fragments: &'a RecordPages<RetainedSceneSegment>,
    next: Option<RecordId>,
    remaining: usize,
}

impl<'a> Iterator for Segments<'a> {
    type Item = &'a RetainedSceneSegment;

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.next?;
        let (_, segment) = self.fragments.resolve(id).expect("live fragment identity");
        self.next = segment.next_for_entity;
        self.remaining -= 1;
        Some(segment)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Segments<'_> {}

impl Entry {
    pub(in crate::window) fn len(&self) -> usize {
        self.len
    }

    pub(in crate::window) fn single_position(&self, fragments: &RecordPages<RetainedSceneSegment>) -> Option<usize> {
        if self.len != 1 { return None; }
        fragments.position(self.first)
    }

    pub(in crate::window) fn segments<'a>(
        &self,
        segments: &'a RecordPages<RetainedSceneSegment>,
    ) -> impl ExactSizeIterator<Item = &'a RetainedSceneSegment> {
        Segments {
            fragments: segments,
            next: Some(self.first),
            remaining: self.len,
        }
    }

    /// Borrow the native linked positions directly. No parallel owner
    /// table is needed for structural publication.
    pub(in crate::window) fn positions<'a>(
        &'a self,
        segments: &'a RecordPages<RetainedSceneSegment>,
    ) -> impl Iterator<Item = usize> + 'a {
        let mut next = Some(self.first);
        (0..self.len).map_while(move |_| {
            let id = next?;
            let (index, segment) = segments.resolve(id).expect("live fragment identity");
            next = segment.next_for_entity;
            Some(index)
        })
    }

    // Only animation invalidation and failed fragment proofs need the union.
    // Do not duplicate it or calculate it on every fragment insertion.
    pub(in crate::window) fn bounds(
        &self,
        segments: &RecordPages<RetainedSceneSegment>,
    ) -> Bounds<ScaledPixels> {
        self.segments(segments)
            .map(|segment| segment.bounds)
            .reduce(|bounds, next| bounds.union(&next))
            .expect("a retained entity has at least one fragment")
    }
}

/// Append a fragment identity (or a transient destination position).
fn append<I: Copy>(
    index: &mut FxHashMap<EntityId, Entry<I>>,
    entity: EntityId,
    position: I,
) -> Option<I> {
    let entry = index.entry(entity).or_insert(Entry {
        first: position,
        last: position,
        len: 0,
    });
    let previous = (entry.len != 0).then_some(entry.last);
    entry.last = position;
    entry.len += 1;
    previous
}

impl Frame {
    pub(in crate::window) fn record_retained_scene_segment(
        &mut self, entity: EntityId, bounds: Bounds<ScaledPixels>, range: Range<usize>,
    ) {
        let segment = RetainedSceneSegment::from_scene(entity, bounds, self.scene(), range)
            .expect("retained fragment belongs to the root paint stream");
        self.push_retained_scene_segment(segment);
    }

    pub(in crate::window) fn push_retained_scene_segment(&mut self, mut segment: RetainedSceneSegment) {
        let index = self.retained_scene_segments.len();
        // A replayed fragment may have an old frame-local link. Only the
        // destination frame is allowed to link it to another fragment.
        segment.next_for_entity = None;
        let entity = segment.entity_id;
        self.retained_scene_segments.push(segment);
        let id = self.retained_scene_segments.identity(index).expect("appended fragment identity");
        if let Some(previous) = append(&mut self.retained_scene_index, entity, id) {
            let previous = self.retained_scene_segments.position(previous).expect("live fragment tail");
            self.retained_scene_segments[previous].next_for_entity = Some(id);
        }
    }
}

/// Resolve a retained fragment against an explicit enclosing edit proof.
/// Bounds stay authoritative: a local structural edit cannot expand an
/// enclosing fragment beyond the damage it already covers.
pub(in crate::window) fn project_retained_segment(
    segment: &RetainedSceneSegment,
    source: &Scene,
    scene: &RecordSplicePlan,
    enclosing: Option<(&Range<usize>, Bounds<ScaledPixels>)>,
) -> Option<Range<usize>> {
    match enclosing {
        Some((edits, damage)) => {
            if segment.bounds.intersect(&damage) != damage { return None; }
            scene.enclosing_edit_span(segment.scene_range(source)?, edits.clone())
        }
        None => scene.retained_span(segment.scene_range(source)?),
    }
}

/// A contiguous entity chain is certified by its existing first/last
/// identities and length. Its retained runs need only boundary links
/// and links whose successor's physical page was cut.
fn adopt_contiguous_chain(
    entry: &Entry, old: &RecordPages<RetainedSceneSegment>,
    plan: &RecordSplicePlan, owners: &RecordOwnerSplice<'_, RetainedSceneSegment>,
    entering: &[usize], links: &mut Vec<(usize, Option<usize>)>,
) -> Option<Option<Entry<usize>>> {
    let first = old.position(entry.first)?;
    let end = old.position(entry.last)?.checked_add(1)?;
    if end.checked_sub(first)? != entry.len { return None; }
    // Each item is a destination run and its optional committed start.
    // No per-fragment descriptors are made for stable intervals.
    let mut runs = smallvec::SmallVec::<[(Range<usize>, Option<usize>); 4]>::new();
    let mut cursor = first;
    for edit in &plan.edits {
        if edit.old.end <= first { continue; }
        if edit.old.start >= end { break; }
        let stop = edit.old.start.min(end);
        if cursor < stop {
            runs.push((plan.retained_range(cursor..stop)?, Some(cursor)));
        }
        cursor = cursor.max(edit.old.end.min(end));
    }
    if cursor < end {
        runs.push((plan.retained_range(cursor..end)?, Some(cursor)));
    }
    for &position in entering {
        runs.push((position..position.checked_add(1)?, None));
    }
    runs.sort_unstable_by_key(|(range, _)| range.start);
    if runs.is_empty() { return Some(None); }
    let mut len = 0usize;
    for (i, (target, source)) in runs.iter().enumerate() {
        len = len.checked_add(target.len())?;
        if let Some(source) = *source {
            // A cut changes incoming identities, not the link stored
            // in a relocated record itself. Visit only cut successors.
            let successors = source.checked_add(1)?..source.checked_add(target.len())?;
            for cut in owners.relocated_ranges(successors.clone()) {
                for successor in cut.start.max(successors.start)..cut.end.min(successors.end) {
                    let mapped = target.start + successor - source;
                    links.try_reserve(1).ok()?;
                    links.push((mapped - 1, Some(mapped)));
                }
            }
        }
        let next = runs.get(i + 1);
        if next.is_some_and(|(next, _)| next.start < target.end) { return None; }
        let unchanged = if let Some(source) = *source {
            let last = source + target.len() - 1;
            match next {
                None => old.get(last)?.next_for_entity.is_none(),
                Some((_, Some(successor))) if !owners.relocates_identity(*successor) =>
                    old.get(last)?.next_for_entity == Some(old.identity(*successor)?),
                _ => false,
            }
        } else { false };
        if !unchanged {
            links.try_reserve(1).ok()?;
            links.push((target.end - 1, next.map(|(range, _)| range.start)));
        }
    }
    Some(Some(Entry { first: runs.first()?.0.start, last: runs.last()?.0.end - 1, len }))
}

/// Prepared structural fragment adoption. Scene operation coordinates are
/// certified separately from fragment table positions. Enclosing records
/// crossing an edited operation range still need an explicit owner proof.
#[allow(dead_code)]
pub(in crate::window) struct SegmentSplice<'a> {
    owners: RecordOwnerSplice<'a, RetainedSceneSegment>,
    spans: Vec<(usize, FragmentSceneSpan)>,
    links: Vec<(usize, Option<usize>)>,
    affected: FxHashSet<EntityId>,
    index: FxHashMap<EntityId, Entry<usize>>,
    #[cfg(test)]
    retained_chain_visits: usize,
    #[cfg(test)]
    pub(in crate::window) projected_segments: usize,
    #[cfg(test)]
    pub(in crate::window) highest_retained_projection: Option<usize>,
}

#[allow(dead_code)]
impl<'a> SegmentSplice<'a> {
    #[cfg(test)]
    pub(in crate::window) fn prepare(
        old: &mut Frame,
        replacement: &Frame,
        fragments: &'a RecordSplicePlan,
        scene: &RecordSplicePlan,
    ) -> Option<Self> {
        Self::prepare_scoped(old, replacement, fragments, scene, &Scene::default(), &[])
    }

    /// Enclosing proofs are keyed by the exact old fragment position,
    /// not by Entity identity: an Entity may own disjoint fragments.
    /// A proof never grants ownership of a retired fragment.
    pub(in crate::window) fn prepare_scoped(
        old: &mut Frame,
        replacement: &Frame,
        fragments: &'a RecordSplicePlan,
        scene: &RecordSplicePlan,
        target: &Scene,
        enclosing: &[(usize, Range<usize>, Bounds<ScaledPixels>)],
    ) -> Option<Self> {
        if enclosing.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return None;
        }
        for (position, _, _) in enclosing {
            fragments.retained_range(*position..position.checked_add(1)?)?;
        }
        let owners = RecordOwnerSplice::prepare(
            fragments, &mut old.retained_scene_segments, &replacement.retained_scene_segments,
        )?;
        let mut spans = Vec::new();
        let mut affected = FxHashSet::default();
        for range in fragments.edited_ranges(false) {
            affected.extend(old.retained_scene_segments.range(range).map(|segment| segment.entity_id));
        }
        #[cfg(test)]
        let (mut projected_segments, mut highest_retained_projection) = (0usize, None::<usize>);
        let mut prepare_segment = |source_index: usize, position: usize, segment: &RetainedSceneSegment,
            frame: &Frame, retained: bool| -> Option<()> {
            #[cfg(test)]
            {
                projected_segments += 1;
                if retained {
                    highest_retained_projection = Some(highest_retained_projection.map_or(source_index, |rank| rank.max(source_index)));
                }
            }
            let mapped = if retained {
                let proof = enclosing.binary_search_by_key(&source_index, |(position, _, _)| *position)
                    .ok().map(|index| (&enclosing[index].1, enclosing[index].2));
                project_retained_segment(segment, frame.scene(), scene, proof)
            } else {
                segment.scene_range(frame.scene()).and_then(|range| scene.replacement_span(range))
            };
            let Some(mapped) = mapped else {
                return None;
            };
            let Some(span) = segment.projected_span(target, mapped, retained) else {
                return None;
            };
            if span != segment.scene_span {
                spans.try_reserve(1).ok()?;
                spans.push((position, span));
            }
            // A coordinate-only scene change does not affect the
            // fragment table's entity links. Only membership or a
            // physically cut page invalidates identities, not a shift.
            if retained && owners.relocates_identity(source_index) {
                affected.insert(segment.entity_id);
            }

            Some(())
        };
        old.retained_scene_segments.visit_structure_proven(true,
            |base, segments| StructuralRecordProof::fragment_page(old, base, segments),
            |page, left, right, left_len, page_len| StructuralRecordProof::merge(old, page, left, right, left_len, page_len),
            |range, proof| {
                let at = enclosing.partition_point(|(index, _, _)| *index < range.start);
                fragments.retained_range(range.clone()).is_some()
                    && enclosing.get(at).is_none_or(|(index, _, _)| *index >= range.end)
                    && owners.preserves_identities(range)
                    && proof.preserves_scene(old, target, scene)
            },
            |index, segment| {
                if let Some(mapped) = fragments.retained_range(index..index + 1) {
                    prepare_segment(index, mapped.start, segment, old, true)?;
                }
                Some(())
            },
        )?;
        // Capture entering fragments directly from the edited ranges.
        // Do not walk a scratch entity's entire chain to rediscover them.
        let mut entering_positions = FxHashMap::<EntityId, smallvec::SmallVec<[usize; 4]>>::default();
        for range in fragments.edited_ranges(true).filter(|range| !range.is_empty()) {
            let target = fragments.replacement_span(range.clone())?;
            for (offset, segment) in replacement.retained_scene_segments.range(range.clone()).enumerate() {
                let position = target.start + offset;
                prepare_segment(range.start + offset, position, segment, replacement, false)?;
                entering_positions.entry(segment.entity_id).or_default().push(position);
            }
        }

        // Merge only affected owners, but publish links only when their
        // successor identity actually changes. A retained fragment can
        // carry its existing link even if its own physical slot moves.
        let mut index = FxHashMap::default();
        index.try_reserve(affected.len().checked_add(entering_positions.len())?).ok()?;
        let mut links: Vec<(usize, Option<usize>)> = Vec::new();
        #[cfg(test)]
        let mut retained_chain_visits = 0;
        // A pure append to a surviving entity tail does not require any
        // chain traversal. Both old endpoints are native identities.
        for (&entity, positions) in &entering_positions {
            if affected.contains(&entity) { continue; }
            let Some(entry) = old.retained_scene_index.get(&entity) else { continue; };
            let first = old.retained_scene_segments.position(entry.first)?;
            let last = old.retained_scene_segments.position(entry.last)?;
            let first = fragments.retained_range(first..first + 1)?.start;
            let last = fragments.retained_range(last..last + 1)?.start;
            if last >= positions[0] { continue; }
            links.try_reserve(positions.len().checked_add(1)?).ok()?;
            links.push((last, Some(positions[0])));
            for pair in positions.windows(2) { links.push((pair[0], Some(pair[1]))); }
            let end = *positions.last()?;
            links.push((end, None));
            index.insert(entity, Entry {
                first, last: end, len: entry.len.checked_add(positions.len())?,
            });
        }
        affected.extend(entering_positions.keys().copied());
        for &entity in &affected {
            if index.contains_key(&entity) { continue; }
            if let Some(entry) = old.retained_scene_index.get(&entity) {
                let first = old.retained_scene_segments.position(entry.first)?;
                let last = old.retained_scene_segments.position(entry.last)?;
                if last.checked_sub(first)?.checked_add(1)? == entry.len {
                    let entering = entering_positions.remove(&entity).unwrap_or_default();
                    if let Some(entry) = adopt_contiguous_chain(entry, &old.retained_scene_segments,
                        fragments, &owners, &entering, &mut links)?
                    {
                        index.insert(entity, entry);
                    }
                    continue;
                }
            }
            let mut retained = old.retained_scene_index.get(&entity).into_iter()
                .flat_map(|entry| entry.positions(&old.retained_scene_segments))
                .inspect(|_| {
                    #[cfg(test)]
                    { retained_chain_visits += 1; }
                })
                .filter_map(|position| {
                    fragments.retained_range(position..position + 1)
                        .map(|range| (range.start, Some(position)))
                }).peekable();
            let mut entering = entering_positions.remove(&entity).unwrap_or_default().into_iter()
                .map(|position| (position, None)).peekable();
            let mut previous = None::<(usize, Option<usize>)>;
            let mut publish_link = |previous: (usize, Option<usize>),
                next: Option<(usize, Option<usize>)>| -> Option<()> {
                if let Some(source) = previous.1 {
                    let existing = old.retained_scene_segments.get(source)?.next_for_entity;
                    let unchanged = match next {
                        None => existing.is_none(),
                        Some((_, Some(successor))) if !owners.relocates_identity(successor) =>
                            existing == Some(old.retained_scene_segments.identity(successor)?),
                        _ => false,
                    };
                    if unchanged { return Some(()); }
                }
                links.try_reserve(1).ok()?;
                links.push((previous.0, next.map(|(position, _)| position)));
                Some(())
            };
            loop {
                let current = match (retained.peek(), entering.peek()) {
                    (Some(a), Some(b)) if a.0 < b.0 => retained.next()?,
                    (Some(a), Some(b)) if a.0 > b.0 => entering.next()?,
                    (Some(_), Some(_)) => return None,
                    (Some(_), None) => retained.next()?,
                    (None, Some(_)) => entering.next()?,
                    (None, None) => break,
                };
                if let Some(previous) = previous {
                    publish_link(previous, Some(current))?;
                }
                append(&mut index, entity, current.0);
                previous = Some(current);
            }
            if let Some(previous) = previous { publish_link(previous, None)?; }
        }
        let added = index.keys().filter(|entity| !old.retained_scene_index.contains_key(*entity)).count();
        old.retained_scene_index.try_reserve(added).ok()?;
        Some(Self { owners, spans, links, affected, index,
            #[cfg(test)] retained_chain_visits,
            #[cfg(test)] projected_segments,
            #[cfg(test)] highest_retained_projection,
        })
    }

    pub(in crate::window) fn preserves_coverage(&self, range: Range<usize>, plan: &RecordSplicePlan) -> bool {
        plan.preserves_closed_coverage(range.clone(), false)
            && self.owners.preserves_identities(range.start.saturating_sub(1)..range.end)
    }

    pub(in crate::window) fn preserves_span(&self, span: &RecordSpan, records: &RecordPages<RetainedSceneSegment>, target: &Range<usize>, plan: &RecordSplicePlan) -> bool {
        span.survives(records, target, plan, &self.owners)
    }

    /// Publish records and destination links together. Retired fragments
    /// are returned to the outer transaction instead of dropped here.
    pub(in crate::window) fn adopt(self, old: &mut Frame, replacement: &mut Frame) -> RecordPages<RetainedSceneSegment> {
        let retired = self.owners.adopt(
            &mut old.retained_scene_segments,
            &mut replacement.retained_scene_segments,
        );
        for (position, span) in self.spans {
            old.retained_scene_segments[position].scene_span = span;
        }
        for (position, next) in self.links {
            let next = next.map(|position| old.retained_scene_segments.identity(position)
                .expect("validated destination fragment"));
            old.retained_scene_segments[position].next_for_entity = next;
        }
        for entity in self.affected {
            if !self.index.contains_key(&entity) {
                old.retained_scene_index.remove(&entity);
            }
        }
        for (entity, entry) in self.index {
            let first = old.retained_scene_segments.identity(entry.first)
                .expect("validated first fragment");
            let last = old.retained_scene_segments.identity(entry.last)
                .expect("validated last fragment");
            // Preserve an existing index entry when only interior
            // membership changed or its logical rank shifted.
            if let Some(current) = old.retained_scene_index.get_mut(&entity) {
                if current.first != first { current.first = first; }
                if current.last != last { current.last = last; }
                if current.len != entry.len { current.len = entry.len; }
            } else {
                old.retained_scene_index.insert(entity, Entry { first, last, len: entry.len });
            }
        }
        replacement.retained_scene_index.clear();
        retired
    }
}

#[cfg(test)]
mod tests;
