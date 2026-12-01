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

// Bounded transaction-local windows per affected owner. Empty ranges
// represent insertion checkpoints; physical cuts and retirements
// contribute their old ranks. No per-fragment reverse index is retained.
const LOCAL_CHAIN_BUDGET: usize = 256;
const LOCAL_WINDOW_LIMIT: usize = 8;

struct FragmentChange {
    windows: smallvec::SmallVec<[Range<usize>; 2]>,
    old_changed: bool,
    overflow: bool,
}

impl FragmentChange {
    fn touch(&mut self, mut old: Range<usize>, old_changed: bool) {
        self.old_changed |= old_changed;
        if self.overflow { return; }
        // Registration can arrive in three different passes (retiring,
        // relocating, entering). Merge only touching windows, not their
        // stable gaps. Keep the usual one/two-window case inline.
        let first = self.windows.partition_point(|window| window.end < old.start);
        let mut end = first;
        while let Some(window) = self.windows.get(end) {
            if window.start > old.end { break; }
            old.start = old.start.min(window.start);
            old.end = old.end.max(window.end);
            end += 1;
        }
        if first == end && self.windows.len() == LOCAL_WINDOW_LIMIT {
            self.overflow = true;
            self.windows = Default::default();
            return;
        }
        if first == end {
            self.windows.insert(first, old);
        } else {
            self.windows[first] = old;
            drop(self.windows.drain(first + 1..end));
        }
    }
}

fn touch_fragment(changes: &mut FxHashMap<EntityId, FragmentChange>,
    entity: EntityId, old: Range<usize>, old_changed: bool,
) {
    changes.entry(entity).or_insert_with(|| FragmentChange {
        windows: Default::default(), old_changed: false, overflow: false,
    }).touch(old, old_changed);
}

/// Repair separated local edits without walking the stable owner chain
/// between them. Each gap must contain an authenticated surviving owner
/// neighbor. A shared neighbor is allowed: the left window never writes
/// its outgoing link, and the right window owns that link.
/// All windows share one inspection budget and one atomic patch buffer.
fn adopt_local_chain(
    entity: EntityId, entry: &Entry, old: &RecordPages<RetainedSceneSegment>,
    plan: &RecordSplicePlan, owners: &RecordOwnerSplice<'_, RetainedSceneSegment>,
    change: &FragmentChange, entering: &[usize], links: &mut Vec<(usize, Option<usize>)>,
) -> Option<Option<Entry<usize>>> {
    if entry.len <= LOCAL_CHAIN_BUDGET || change.overflow || change.windows.is_empty() {
        return None;
    }
    let windows = &change.windows;
    let mut budget = LOCAL_CHAIN_BUDGET;
    for window in windows {
        if window.end > old.len() { return None; }
        budget = budget.checked_sub(window.len())?;
    }
    let first = old.position(entry.first)?;
    let last = old.position(entry.last)?;
    let end = last.checked_add(1)?;
    let mut entering = entering.iter().copied().peekable();
    let mut retired = 0usize;
    let mut added = 0usize;
    let mut first_target = None;
    let mut last_target = None;
    let mut patches = smallvec::SmallVec::<[(usize, Option<usize>); 8]>::new();
    let mut local = smallvec::SmallVec::<[(usize, Option<usize>); 8]>::new();

    for (i, window) in windows.iter().enumerate() {
        let prior = i.checked_sub(1).map(|index| &windows[index]);
        let next_window = windows.get(i + 1);
        let mut neighbor = |before: bool| -> Option<Option<usize>> {
            let (at, limit) = if before {
                (window.start.min(end), prior.map_or(first, |range| range.end.max(first)))
            } else {
                (window.end.max(first), next_window.map_or(end, |range| range.start.min(end)))
            };
            let available = if before { at.saturating_sub(limit) } else { limit.saturating_sub(at) };
            let count = available.min(budget);
            let found = if before {
                old.range_rev(at - count..at).position(|segment| segment.entity_id == entity)
            } else {
                old.range(at..at + count).position(|segment| segment.entity_id == entity)
            };
            if let Some(offset) = found {
                budget = budget.checked_sub(offset + 1)?;
                let rank = if before { at - offset - 1 } else { at + offset };
                plan.retained_range(rank..rank.checked_add(1)?)?;
                if owners.relocates_identity(rank) { return None; }
                return Some(Some(rank));
            }
            budget = budget.checked_sub(count)?;
            (count == available).then_some(None)
        };
        let previous = neighbor(true)?;
        let following = neighbor(false)?;
        // A gap without a stable owner occurrence cannot separate two
        // independent repairs. Do not guess across another edited window.
        if (prior.is_some() && previous.is_none())
            || (next_window.is_some() && following.is_none())
        { return None; }

        local.clear();
        for rank in previous.into_iter()
            .chain(old.range(window.clone()).enumerate()
                .filter_map(|(offset, segment)| (segment.entity_id == entity).then_some(window.start + offset)))
            .chain(following)
        {
            if let Some(mapped) = plan.retained_range(rank..rank.checked_add(1)?) {
                local.push((mapped.start, Some(rank)));
            } else {
                retired = retired.checked_add(1)?;
            }
        }
        let following_target = if let Some(rank) = following {
            Some(plan.retained_range(rank..rank.checked_add(1)?)?.start)
        } else { None };
        while entering.peek().is_some_and(|&position|
            following_target.is_none_or(|limit| position < limit))
        {
            local.push((entering.next()?, None));
            added = added.checked_add(1)?;
        }
        local.sort_unstable_by_key(|&(position, _)| position);
        if local.windows(2).any(|pair| pair[0].0 == pair[1].0) { return None; }
        if let Some(rank) = previous
            && local.first()?.1 != Some(rank) { return None; }
        if let Some(rank) = following
            && local.last()?.1 != Some(rank) { return None; }

        if i == 0 {
            first_target = Some(if previous.is_some() {
                plan.retained_range(first..first.checked_add(1)?)?.start
            } else { local.first()?.0 });
        }
        if next_window.is_none() {
            last_target = Some(if following.is_some() {
                plan.retained_range(last..last.checked_add(1)?)?.start
            } else { local.last()?.0 });
        }
        for (i, &(position, source)) in local.iter().enumerate() {
            let next = local.get(i + 1);
            if next.is_none() && following.is_some() { break; }
            let unchanged = if let Some(source) = source {
                let existing = old.get(source)?.next_for_entity;
                match next {
                    None => existing.is_none(),
                    Some(&(_, Some(successor))) if !owners.relocates_identity(successor) =>
                        existing == Some(old.identity(successor)?),
                    _ => false,
                }
            } else { false };
            if !unchanged { patches.push((position, next.map(|&(rank, _)| rank))); }
        }
    }
    if entering.next().is_some() { return None; }
    let len = entry.len.checked_sub(retired)?.checked_add(added)?;
    // The bounded windows cannot retire this entire long chain.
    if len == 0 { return None; }
    let entry = Entry { first: first_target?, last: last_target?, len };
    links.try_reserve(patches.len()).ok()?;
    links.extend(patches);
    Some(Some(entry))
}

/// Prepared structural fragment adoption. Scene operation coordinates are
/// certified separately from fragment table positions. Enclosing records
/// crossing an edited operation range still need an explicit owner proof.
#[allow(dead_code)]
pub(in crate::window) struct SegmentSplice<'a> {
    owners: RecordOwnerSplice<'a, RetainedSceneSegment>,
    spans: Vec<(usize, FragmentSceneSpan)>,
    links: Vec<(RecordId, Option<RecordId>)>,
    #[cfg(test)]
    link_ranks: Vec<(usize, Option<usize>)>,
    affected: FxHashSet<EntityId>,
    index: FxHashMap<EntityId, Entry>,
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
        let mut changes = FxHashMap::default();
        for range in fragments.edited_ranges(false) {
            // Register the physical edit interval, not one window for
            // each interleaved retired occurrence.
            for segment in old.retained_scene_segments.range(range.clone()) {
                touch_fragment(&mut changes, segment.entity_id, range.clone(), true);
            }
        }
        #[cfg(test)]
        let (mut projected_segments, mut highest_retained_projection) = (0usize, None::<usize>);
        // The native owner transaction already exposes the exact
        // retained cuts. Discover route repair separately from geometry.
        for cut in owners.relocated_ranges(0..old.retained_scene_segments.len()) {
            for segment in old.retained_scene_segments.range(cut.clone()) {
                touch_fragment(&mut changes, segment.entity_id, cut.clone(), true);
            }
        }
        let mut prepare_segment = |source_index: usize, position: usize, segment: &RetainedSceneSegment,
            frame: &Frame, retained: bool, entering_edit: Option<&Range<usize>>| -> Option<()> {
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
            if let Some(edit) = entering_edit {
                touch_fragment(&mut changes, segment.entity_id, edit.clone(), false);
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
                    prepare_segment(index, mapped.start, segment, old, true, None)?;
                }
                Some(())
            },
        )?;
        // Capture entering fragments directly from the edited ranges.
        // Do not walk a scratch entity's entire chain to rediscover them.
        let mut entering_positions = FxHashMap::<EntityId, smallvec::SmallVec<[usize; 4]>>::default();
        for edit in &fragments.edits {
            let range = &edit.replacement;
            if range.is_empty() { continue; }
            let target = fragments.replacement_span(range.clone())?;
            for (offset, segment) in replacement.retained_scene_segments.range(range.clone()).enumerate() {
                let position = target.start + offset;
                prepare_segment(range.start + offset, position, segment, replacement, false, Some(&edit.old))?;
                entering_positions.entry(segment.entity_id).or_default().push(position);
            }
        }

        // Merge only affected owners, but publish links only when their
        // successor identity actually changes. A retained fragment can
        // carry its existing link even if its own physical slot moves.
        let mut index = FxHashMap::default();
        index.try_reserve(changes.len()).ok()?;
        let mut links: Vec<(usize, Option<usize>)> = Vec::new();
        #[cfg(test)]
        let mut retained_chain_visits = 0;
        // A pure append to a surviving entity tail does not require any
        // chain traversal. Both old endpoints are native identities.
        for (&entity, positions) in &entering_positions {
            if changes.get(&entity).is_some_and(|change| change.old_changed) { continue; }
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
        for (&entity, change) in &changes {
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
                if let Some(adopted) = adopt_local_chain(entity, entry, &old.retained_scene_segments,
                    fragments, &owners, change,
                    entering_positions.get(&entity).map_or(&[], |positions| positions.as_slice()),
                    &mut links)
                {
                    if let Some(entry) = adopted { index.insert(entity, entry); }
                    entering_positions.remove(&entity);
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
        // Resolve the actual native identities before consuming the
        // publication lease. No committed directory is modified here.
        #[cfg(test)]
        let link_ranks = links.clone();
        let mut native_links = Vec::new();
        native_links.try_reserve_exact(links.len()).ok()?;
        for (position, next) in links {
            let id = owners.destination_identity(&old.retained_scene_segments, position)?;
            let next = match next {
                Some(position) => Some(owners.destination_identity(&old.retained_scene_segments, position)?),
                None => None,
            };
            native_links.push((id, next));
        }
        let mut native_index = FxHashMap::default();
        native_index.try_reserve(index.len()).ok()?;
        for (entity, entry) in index {
            let first = owners.destination_identity(&old.retained_scene_segments, entry.first)?;
            let last = owners.destination_identity(&old.retained_scene_segments, entry.last)?;
            native_index.insert(entity, Entry { first, last, len: entry.len });
        }
        let affected = changes.into_keys().collect();
        Some(Self { owners, spans, links: native_links, affected, index: native_index,
            #[cfg(test)] link_ranks,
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
        for (identity, next) in self.links {
            old.retained_scene_segments.get_mut_by_identity(identity)
                .expect("prepared destination fragment").next_for_entity = next;
        }
        for entity in self.affected {
            if !self.index.contains_key(&entity) {
                old.retained_scene_index.remove(&entity);
            }
        }
        for (entity, entry) in self.index {
            let first = entry.first;
            let last = entry.last;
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
