//! ScrollPage-style views keep their layout and an overscanned paint source.
//! Adapted from GPUI Fast's scroll-layer paint/reuse phases.

use super::{
    PrepaintStateIndex, RetainedPaintContext, RetainedViewRecord,
    scroll_paint::{ScrollPaint, ScrollPaintTarget},
};
use crate::{
    AnyElement, App, Bounds, ContentMask, EntityId, Pixels, Point, StateRead, StateReadStatus,
    Task, Window,
};
use collections::{FxHashMap, FxHashSet};
use std::{ops::Range, rc::{Rc, Weak}, sync::Arc, time::{Duration, Instant}};
use super::scroll_dependencies::{MountedScrollBinding, MountedScrollSource, ScrollOffset};
use super::view_retention::{RetainedPaintRange, RetainedPrepaintRange};
use crate::{TextAccessContext, TextAccessSource};
use crate::diagnostics::scroll_placement::{self, Outcome};

const SCROLL_HOVER_DELAY: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct ScrollHover {
    deadline: Option<Instant>,
    timer: Option<Task<()>>,
    pub(super) painting: bool,
    pub(super) row_owners: FxHashSet<EntityId>,
}

#[derive(Default)]
pub(super) struct ScrollViews {
    viewport: Option<ScrollViewport>,
    views: FxHashMap<u64, ScrollView>,
    // Set by capture, carry and placement. Replacing a capture can leave this
    // conservatively set until the frame is cleared.
    may_have_stale_input: bool,
}

impl ScrollViews {
    fn placement_views<'a>(
        &'a self, exact: bool, sources: impl Iterator<Item = &'a MountedScrollSource> + 'a,
    ) -> impl Iterator<Item = (u64, &'a ScrollView)> + 'a {
        (!exact).then_some(&self.views).into_iter()
            .flat_map(|views| views.iter().map(|(&key, view)| (key, view)))
            .chain(sources.filter_map(move |source| {
                if !exact { return None; }
                let MountedScrollBinding::View(key) = source.binding()? else { return None; };
                Some((key, self.views.get(&key)?))
            }))
    }

    pub(super) fn collect_atlas_tile_ids_into(&self, live: &mut FxHashSet<(crate::AtlasTextureId, u32)>) {
        for view in self.views.values() {
            view.source.collect_atlas_tile_ids_into(live);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.views.is_empty() && self.viewport.is_none()
    }

    /// Only independently mapped captures with validated samples can survive a row boundary.
    /// The original native ranges must map as retained ranges, never as
    /// enclosing edits; a nested or overlapping capture is not independent.
    pub(super) fn prepare_boundary(
        &self,
        frame: &super::Frame,
        maps: &super::frame::BoundaryIndexSplices<'_>,
        moves: &[BoundaryScrollMove],
        candidate: &super::frame::BoundaryRecordCandidate<'_>,
        text: TextAccessContext<'_>,
    ) -> Option<Vec<(u64, RetainedPrepaintRange, RetainedPaintRange)>> {
        if self.viewport.is_some() || !self.boundary_samples_unchanged(moves) {
            return None;
        }
        let mut updates = Vec::new();
        for (&key, view) in &self.views {
            let (prepaint, paint) = if let Some(records) = &view.content {
                (records.prepaint.resolve(&frame.accessed_element_states, &frame.hitboxes, &frame.dispatch_tree, text.with_source(TextAccessSource::Committed))?, records.paint.resolve(frame.scene(), &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, text.with_source(TextAccessSource::Committed))?)
            } else {
                let slot = frame.view_record_position(key)?;
                let entry = frame.view_retention_records.get(slot)?;
                if entry.key != key || entry.owner != view.owner { return None; }
                let record = entry.record.as_ref()?;
                (record.prepaint_range.resolve(&frame.accessed_element_states, &frame.hitboxes, &frame.dispatch_tree, text.with_source(TextAccessSource::Committed))?, record.paint_range.resolve(frame.scene(), &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, text.with_source(TextAccessSource::Committed))?)
            };
            let next_prepaint = maps.retained_prepaint(&prepaint)?;
            let next_paint = maps.retained_paint(&paint)?;
            if let Some(records) = &view.content {
                let prepaint = RetainedPrepaintRange::capture(candidate.state_access(frame), &candidate.hitboxes, candidate.dispatch.tree(), text, next_prepaint)?;
                let paint = records.paint.project(&candidate.paint.scene, candidate.state_access(frame),
                    candidate.mouse_listeners(frame), candidate.input_handlers(frame), text, next_paint)?;
                if prepaint != records.prepaint || paint != records.paint {
                    updates.push((key, prepaint, paint));
                }
            }
        }
        Some(updates)
    }

    pub(super) fn adopt_boundary(
        &mut self,
        updates: Vec<(u64, RetainedPrepaintRange, RetainedPaintRange)>,
    ) {
        for (key, prepaint, paint) in updates {
            let records = self.views.get_mut(&key).and_then(|view| view.content.as_mut())
                .expect("validated independent scroll capture");
            if records.prepaint != prepaint { records.prepaint = prepaint; }
            if records.paint != paint { records.paint = paint; }
        }
    }

    pub(super) fn boundary_samples_unchanged(&self, moves: &[BoundaryScrollMove]) -> bool {
        self.views.iter().all(|(&key, view)| {
            let sample_valid = match moves.iter().find(|movement| movement.member.key == key) {
                Some(movement) => movement.sample_read.status() == StateReadStatus::Unchanged
                    && *movement.member.offset.borrow() == movement.member.sampled
                    && view.binding.direct.as_ref().and_then(|direct| direct.range.as_ref())
                        .is_none_or(|range| range.geometry.status() == StateReadStatus::Unchanged),
                None => view.binding.sample_still_current(),
            };
            sample_valid && view.reads.iter().all(|read| read.status() == StateReadStatus::Unchanged)
        })
    }

    pub(super) fn clear(&mut self) {
        self.viewport = None;
        self.views.clear();
        self.may_have_stale_input = false;
    }

    pub(super) fn carry(&mut self, key: u64, previous: &Self) {
        if let Some(source) = previous.views.get(&key) {
            // Direct content ranges belong to a particular Frame. A
            // whole-view replay does not re-establish those ranges or
            // direct scroller ownership. Do not carry stale identities.
            if source.content.is_some() { return; }
            let carried = self.views.entry(key).or_insert_with(|| {
                let mut source = source.clone();
                // Whole-view replay has not re-established sole-child
                // ownership under the current scroller.
                source.binding.direct = None;
                source
            });
            self.may_have_stale_input |= carried.stale_input;
        }
    }
}

/// A viewport is not a scroll source identity. Two overlapping or
/// replacement scrollers can have exactly the same clip and position.
#[derive(Clone)]
pub(crate) struct ScrollBinding {
    offset: Weak<ScrollOffset>,
    source_read: StateRead,
    sampled: Point<Pixels>,
    direct: Option<DirectScroll>,
}

#[derive(Clone)]
struct DirectScroll {
    owner: EntityId,
    child: EntityId,
    range: Option<TrackedScrollRange>,
}

/// The exact bounds version sampled after the scroller clamps its offset.
#[derive(Clone)]
pub(crate) struct TrackedScrollRange {
    min_y: Pixels,
    geometry: StateRead,
}

impl TrackedScrollRange {
    pub(crate) fn new(min_y: Pixels, version: &crate::StateVersion) -> Self {
        Self { min_y, geometry: StateRead::new(version) }
    }
}

impl ScrollBinding {
    fn new(offset: Weak<ScrollOffset>, sampled: Point<Pixels>) -> Option<Self> {
        let current = offset.upgrade()?;
        if *current.borrow() != sampled
            || !sampled.x.0.is_finite() || !sampled.y.0.is_finite()
        {
            return None;
        }
        Some(Self { offset, source_read: StateRead::new(&current.version), sampled, direct: None })
    }

    fn same_source(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.offset, &other.offset)
    }

    fn delta_from(&self, previous: &Self) -> Option<Point<Pixels>> {
        self.same_source(previous).then_some(self.sampled - previous.sampled)
    }

    fn sample_still_current(&self) -> bool {
        self.offset.upgrade().is_some_and(|offset| *offset.borrow() == self.sampled)
    }
}

struct ScrollViewport {
    clip: ContentMask<Pixels>,
    binding: ScrollBinding,
}

pub(crate) struct ScrollViewCapture {
    key: u64,
    revision: u64,
    viewport: ContentMask<Pixels>,
    binding: ScrollBinding,
    reads: Rc<[StateRead]>,
}

#[derive(Clone)]
struct ScrollView {
    capture_revision: u64,
    owner: EntityId,
    viewport: ContentMask<Pixels>,
    binding: ScrollBinding,
    source: Arc<ScrollPaint>,
    reads: Rc<[StateRead]>,
    stale_input: bool,
    content: Option<ScrollContentRecords>,
}

#[derive(Clone)]
struct ScrollContentRecords {
    prepaint: RetainedPrepaintRange,
    paint: RetainedPaintRange,
}

pub(crate) struct ScrollContentCapture {
    key: u64,
    viewport: ContentMask<Pixels>,
    binding: ScrollBinding,
    prepaint: Range<PrepaintStateIndex>,
    read_start: usize,
    clip_epoch: u64,
}

fn hitboxes(range: &Range<PrepaintStateIndex>) -> Range<usize> {
    range.start.hitboxes_index..range.end.hitboxes_index
}

// An owned candidate contains only the changed position, immutable Paint
// and identifiers into the same UI-owned frame. Preparing it never consumes
// invalidations or edits committed records.
struct PlacementMember {
    marker: usize,
    placement: super::scroll_paint::ScrollPlacement,
    key: u64,
    slot: Option<usize>,
    mounted_source: usize,
    offset: Rc<ScrollOffset>,
    sampled: Point<Pixels>,
    delta: Point<Pixels>,
    hitboxes: Range<usize>,
    damage: Bounds<crate::ScaledPixels>,
    stale_input: bool,
}

/// A direct native content capture can share the row boundary lease
/// without changing View slot membership or constructing a second Frame.
pub(super) struct BoundaryScrollMove {
    member: PlacementMember,
    pub(super) owner: EntityId,
    sample_read: StateRead,
}

impl BoundaryScrollMove {
    pub(super) fn mounted_source(&self) -> usize { self.member.mounted_source }

    pub(super) fn scene_span(&self) -> Range<usize> { self.member.marker..self.member.marker + 1 }

    pub(super) fn damage(&self) -> Bounds<crate::ScaledPixels> { self.member.damage }

    pub(super) fn disjoint_from(
        &self, scene: &Range<usize>, input: &Range<usize>, damage: Bounds<crate::ScaledPixels>,
    ) -> bool {
        !scene.contains(&self.member.marker)
            && (input.is_empty() || self.member.hitboxes.is_empty()
                || input.end <= self.member.hitboxes.start || self.member.hitboxes.end <= input.start)
            && self.damage().intersect(&damage).is_empty()
    }

    pub(super) fn prepare_records(
        &self, old: &super::Frame, candidate: &mut super::frame::BoundaryRecordCandidate<'_>,
        maps: &super::frame::BoundaryIndexSplices<'_>,
    ) -> Option<(usize, super::scroll_paint::ScrollPlacement)> {
        let member = &self.member;
        let marker = maps.scene.retained_range(member.marker..member.marker.checked_add(1)?)?.start;
        let input = maps.hitboxes.retained_span(member.hitboxes.clone())?;
        candidate.callbacks.acknowledge_mounted_source(old, member.mounted_source, self.owner, &member.offset.version)?;
        if !input.is_empty() {
            candidate.hitboxes.translate_committed(input, member.delta);
        }
        Some((marker, member.placement.clone()))
    }

    pub(super) fn adopt(&self, frame: &mut super::Frame) {
        let marker = frame.scroll_views.views[&self.member.key].content.as_ref()
            .expect("direct content capture").paint.scene_range(frame.scene())
            .expect("validated adopted direct content span").start;
        self.member.adopt_scroll_input(&mut frame.scroll_views);
        // As in ordinary placement, an enclosing View's old position
        // proof may not be used to splice its moved native content.
        frame.invalidate_view_splice_for_marker(marker);
    }
}

impl PlacementMember {
    fn adopt_scroll_input(&self, scroll_views: &mut ScrollViews) {
        let view = scroll_views
            .views
            .get_mut(&self.key)
            .expect("validated scroll view");
        view.binding.sampled = self.sampled;
        view.binding.source_read = StateRead::new(&self.offset.version);
        view.stale_input = self.stale_input;
        scroll_views.may_have_stale_input |= self.stale_input;
    }
}

struct PlacementTransaction {
    epoch: super::lifecycle::PlacementEpoch,
    owners: smallvec::SmallVec<[EntityId; 4]>,
    source_revision: u64,
    members: smallvec::SmallVec<[PlacementMember; 1]>,
    rows: smallvec::SmallVec<[super::scroll_rows::RowPlacementCandidate; 1]>,
    input_moves: smallvec::SmallVec<[(Range<usize>, Point<Pixels>); 4]>,
    paint: Arc<super::Paint>,
}

/// All touched logical ranges, including still-hidden row markers, must
/// remain disjoint. Empty input spans do not own any records.
fn disjoint_placement_ranges(ranges: &mut [Range<usize>]) -> bool {
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    let mut end = 0;
    for range in ranges {
        if std::ops::Range::is_empty(&range) { continue; }
        if range.start < end { return false; }
        end = range.end;
    }
    true
}

/// Every candidate is admitted against the changed mounted-source list.
/// Check both cardinality and exact identity: a skipped invalid sample or
/// a duplicate binding must not consume a different source's epoch.
pub(super) fn complete_placement_sources(
    sources: &mut [usize],
    changed: &[(usize, &super::scroll_dependencies::MountedScrollSource)],
) -> bool {
    sources.sort_unstable();
    sources.len() == changed.len()
        && !sources.windows(2).any(|pair| pair[0] == pair[1])
        && changed.iter().all(|(index, _)| sources.binary_search(index).is_ok())
}

fn normalize_input_moves(moves: &mut smallvec::SmallVec<[(Range<usize>, Point<Pixels>); 4]>) -> bool {
    moves.retain(|(range, _)| !std::ops::Range::is_empty(range));
    moves.sort_unstable_by_key(|(range, _)| range.start);
    let mut written = 0;
    for read in 0..moves.len() {
        let (range, delta) = moves[read].clone();
        if written != 0 {
            let (previous, previous_delta) = &mut moves[written - 1];
            if range.start < previous.end { return false; }
            if range.start == previous.end && delta == *previous_delta {
                previous.end = range.end;
                continue;
            }
        }
        moves[written] = (range, delta);
        written += 1;
    }
    moves.truncate(written);
    true
}

impl Window {
    /// Direct commit for independent native vertical scrollers with one
    /// complete retained child each, or a stable measured row set.
    /// Nested captures, external effects and partial captures are rejected.
    fn prepare_scroll_placement(&self, cx: &App) -> Result<PlacementTransaction, Outcome> {
        let (epoch, owners) = self.invalidator.pending_placement().ok_or(Outcome::Invalidation)?;
        // Scheduling an ordinary wheel frame sets refreshing. Its pending
        // placement epoch, rather than the scheduling flag, proves the work.
        if !self.has_completed_rendered_frame || self.force_full_redraw.get()
            || self.force_view_cache_refresh || self.recovering_degraded_draw
            || self.rendered_frame.window_active != self.active.get()
            || self.rendered_frame.focus != self.focus
        {
            return Err(Outcome::FrameState);
        }
        if self.live_resize_active || self.viewport_epoch != self.committed_epoch
            || self.scale_factor != self.committed_scale_factor
        {
            return Err(Outcome::Viewport);
        }
        if !self.dirty_views.is_empty() || !self.direct_dirty_views.is_empty() {
            return Err(Outcome::DirtyViews);
        }
        if self.prompt.is_some() || self.tooltip_bounds.is_some() || self.passive_tooltip.is_some()
            || !self.rendered_frame.deferred_draws.is_empty()
            || self.rendered_frame.tooltip_requests.iter().any(Option::is_some)
            || cx.has_active_drag()
        {
            return Err(Outcome::InteractiveOverlay);
        }
        if !self.animation_dirty_region.is_empty() || self.scene_animation_needs_commit.get() {
            return Err(Outcome::Animation);
        }
        if self.is_inspector_picking(cx) {
            return Err(Outcome::Debug);
        }
        if !self.platform_window.supports_deferred_scroll() {
            return Err(Outcome::UnsupportedBackend);
        }
        #[cfg(any(feature = "inspector", debug_assertions))]
        if self.inspector.is_some() { return Err(Outcome::Debug); }
        #[cfg(debug_assertions)]
        if cx.has_global::<crate::DebugBelow>() { return Err(Outcome::Debug); }
        let debug = self.debug_visualization(cx);
        if debug.show_layout_bounds || debug.show_element_updates
            || debug.frame_time_overlay != super::DebugFrameOverlayMode::Hidden
        {
            return Err(Outcome::Debug);
        }

        let frame = &self.rendered_frame;
        let old_paint = frame.published_paint_ref().ok_or(Outcome::MissingPaint)?;
        let mut members = smallvec::SmallVec::<[PlacementMember; 1]>::new();
        let changed = self.changed_mounted_scroll_sources();
        if changed.len() < owners.len() {
            return Err(Outcome::MountedSources);
        }
        let mut rows = smallvec::SmallVec::<[super::scroll_rows::RowPlacementCandidate; 1]>::new();
        let mut spans = smallvec::SmallVec::<[Range<usize>; 4]>::new();
        let mut input_moves = smallvec::SmallVec::<[(Range<usize>, Point<Pixels>); 4]>::new();
        let mut damage = smallvec::SmallVec::<[Bounds<crate::ScaledPixels>; 4]>::new();
        let mut sources = smallvec::SmallVec::<[usize; 4]>::new();

        for (index, &owner) in owners.iter().enumerate() {
            // Ancestor/descendant scrollers can share coordinate frames,
            // even with currently disjoint visible damage. Keep them on
            // the ordinary traversal path until nested placement is proven.
            if owners[..index].iter().any(|&previous| {
                frame.dispatch_tree.view_path_reversed(owner).any(|id| id == previous)
                    || frame.dispatch_tree.view_path_reversed(previous).any(|id| id == owner)
            }) {
                return Err(Outcome::NestedRetention);
            }
            let first = rows.len();
            match self.prepare_placement_member(cx, epoch, owner, old_paint, &changed) {
                Ok(member) => {
                    spans.push(member.marker..member.marker + 1);
                    input_moves.push((member.hitboxes.clone(), member.delta));
                    damage.push(member.damage);
                    sources.push(member.mounted_source);
                    if member.slot.is_some() && members.iter().any(|old| old.slot == member.slot) {
                        return Err(Outcome::MultipleCaptures);
                    }
                    members.push(member);
                    // The ordinary single-source owner path is unchanged.
                    // A second mounted source can be a row domain owned by
                    // this same view, not a second notification owner.
                    if changed.len() > owners.len()
                        && changed.iter().filter(|(_, source)| source.owner() == owner).take(2).count() == 2
                        && super::scroll_rows::experimental_row_boundary_enabled()
                    {
                        self.prepare_row_placements(cx, epoch, owner, &changed, old_paint, &mut rows)?;
                    }
                }
                Err(Outcome::MissingCapture) => {
                    self.prepare_row_placements(cx, epoch, owner, &changed, old_paint, &mut rows)?;
                }
                Err(outcome) => return Err(outcome),
            }
            for row in &rows[first..] {
                spans.push(row.scene_span.clone());
                input_moves.extend(row.input_moves.iter().cloned());
                damage.push(row.damage);
                sources.push(row.mounted_source);
            }
        }
        // Every pending source is consumed once; no partial publication
        // can acknowledge another owner's scroll or move its input twice.
        if !complete_placement_sources(&mut sources, &changed)
            || !disjoint_placement_ranges(&mut spans)
            || !normalize_input_moves(&mut input_moves)
            || damage.iter().enumerate().any(|(index, current)| {
                damage[..index].iter().any(|old| !old.intersect(current).is_empty())
            })
        {
            return Err(Outcome::MultipleCaptures);
        }
        members.sort_unstable_by_key(|member| member.marker);
        // Preserve the one-list fast path's existing allocation. Mixed
        // transactions gather one sorted replacement stream, not one Paint
        // publication per owner.
        let paint = if members.is_empty() && rows.len() == 1 {
            old_paint.with_scroll_placements(&rows[0].placements,
                self.platform_window.background_appearance() == crate::WindowBackgroundAppearance::Opaque)
        } else {
            let mut placements = smallvec::SmallVec::<[_; 4]>::new();
            placements.extend(members.iter().map(|member| (member.marker, member.placement.clone())));
            for row in &mut rows {
                placements.extend(row.placements.drain(..));
            }
            placements.sort_unstable_by_key(|(marker, _)| *marker);
            old_paint.with_scroll_placements(&placements,
                self.platform_window.background_appearance() == crate::WindowBackgroundAppearance::Opaque)
        }.ok_or(Outcome::ScenePublication)?;
        Ok(PlacementTransaction {
            epoch, owners, source_revision: old_paint.scene.revision, members, rows, input_moves, paint,
        })
    }

    /// Direct content captures can share a notification owner with a
    /// structural row domain, but must have distinct mounted sources and
    /// disjoint native ranges. View-slot moves still require traversal.
    pub(super) fn prepare_boundary_scroll_moves(
        &self, cx: &App, epoch: super::lifecycle::PlacementEpoch, owners: &[EntityId],
    ) -> Option<smallvec::SmallVec<[BoundaryScrollMove; 1]>> {
        let frame = &self.rendered_frame;
        let paint = frame.published_paint_ref()?;
        let changed = self.changed_mounted_scroll_sources();
        let mut moves = smallvec::SmallVec::<[BoundaryScrollMove; 1]>::new();
        for (index, &owner) in owners.iter().enumerate() {
            if owners[..index].iter().any(|&other| {
                frame.dispatch_tree.view_path_reversed(owner).any(|id| id == other)
                    || frame.dispatch_tree.view_path_reversed(other).any(|id| id == owner)
            }) { return None; }
            match self.prepare_placement_member(cx, epoch, owner, paint, &changed) {
                Ok(member) => {
                    if member.slot.is_some() || moves.iter().any(|previous| {
                        previous.mounted_source() == member.mounted_source
                            || !previous.disjoint_from(&(member.marker..member.marker + 1),
                                &member.hitboxes, member.damage)
                    }) { return None; }
                    let sample_read = StateRead::new(&member.offset.version);
                    moves.push(BoundaryScrollMove { member, owner, sample_read });
                }
                Err(Outcome::MissingCapture) => {}
                Err(_) => return None,
            }
        }
        frame.scroll_views.boundary_samples_unchanged(&moves).then_some(moves)
    }

    fn prepare_placement_member(
        &self,
        cx: &App,
        epoch: super::lifecycle::PlacementEpoch,
        scroll_owner: EntityId,
        old_paint: &super::Paint,
        changed: &[(usize, &super::scroll_dependencies::MountedScrollSource)],
    ) -> Result<PlacementMember, Outcome> {
        let frame = &self.rendered_frame;
        let exact = self.mounted_scroll_routing.borrow().exact_bindings();
        let sources = changed.iter().filter(|(_, source)| source.owner() == scroll_owner)
            .map(|&(_, source)| source);
        let mut moved = frame.scroll_views.placement_views(exact, sources).filter_map(|(key, view)| {
            let direct = view.binding.direct.as_ref()?;
            if direct.owner != scroll_owner || direct.child != view.owner {
                return None;
            }
            let offset = view.binding.offset.upgrade()?;
            let sampled = *offset.borrow();
            (sampled != view.binding.sampled).then_some((key, view, direct, offset, sampled))
        });
        let (key, view, direct, offset, sampled) = moved.next().ok_or(Outcome::MissingCapture)?;
        if moved.next().is_some() {
            return Err(Outcome::MultipleCaptures);
        }
        if view.capture_revision != epoch.content
            || view.reads.iter().any(|read| read.status() != StateReadStatus::Unchanged)
        {
            return Err(Outcome::CaptureDependencies);
        }
        // Every changed source must be matched exactly once by a member.
        // Geometry changes, dead sources and ambiguous ownership revoke proof.
        let mut matching = changed.iter().filter(|(_, source)| {
            source.changed_for(scroll_owner, &offset.version)
        });
        let (mounted_source, _) = matching.next().copied().ok_or(Outcome::MountedSources)?;
        if matching.next().is_some() {
            return Err(Outcome::MountedSources);
        }
        let delta = sampled - view.binding.sampled;
        if delta.x != Pixels::ZERO || delta.y == Pixels::ZERO
            || !sampled.y.0.is_finite() || !delta.y.0.is_finite() || sampled.y > Pixels::ZERO
            || direct.range.as_ref().is_some_and(|range| {
                range.geometry.status() != StateReadStatus::Unchanged
                    || !range.min_y.0.is_finite()
                    || sampled.y < range.min_y
            })
        {
            return Err(Outcome::OffsetRange);
        }

        let (slot, origin, pre, paint) = if let Some(records) = &view.content {
            (None, view.binding.sampled, records.prepaint.resolve(&frame.accessed_element_states, &frame.hitboxes, &frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Committed)).ok_or(Outcome::RetentionRecord)?, records.paint.resolve(frame.scene(), &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Committed)).ok_or(Outcome::RetentionRecord)?)
        } else {
            let slot = frame.view_record_position(key).ok_or(Outcome::RetentionRecord)?;
            let entry = frame.view_retention_records.get(slot).ok_or(Outcome::RetentionRecord)?;
            if entry.key != key || entry.owner != view.owner { return Err(Outcome::RetentionRecord); }
            let record = entry.record.as_ref().ok_or(Outcome::RetentionRecord)?;
            if record.descendant_count != 0 || !record.scene_segments.resolve(&frame.retained_scene_segments)
                .is_some_and(|span| span.is_empty()) {
                return Err(Outcome::NestedRetention);
            }
            if record.context.visual_content_mask != view.viewport {
                return Err(Outcome::InputRecords);
            }
            (Some(slot), record.context.element_offset, record.prepaint_range.resolve(&frame.accessed_element_states, &frame.hitboxes, &frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Committed)).ok_or(Outcome::RetentionRecord)?, record.paint_range.resolve(frame.scene(), &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Committed)).ok_or(Outcome::RetentionRecord)?)
        };
        let input = hitboxes(&pre);
        if !frame.hitboxes.contains(&input)
            || pre.start.tooltips_index != pre.end.tooltips_index
            || pre.start.deferred_draws_index != pre.end.deferred_draws_index
            || paint.start.input_handlers_index != paint.end.input_handlers_index
            || paint.start.window_control_hitboxes_index != paint.end.window_control_hitboxes_index
            || paint.start.tab_handle_index != paint.end.tab_handle_index
            || paint.start.cursor_styles_index != paint.end.cursor_styles_index
        {
            return Err(Outcome::InputRecords);
        }
        #[cfg(any(test, feature = "test-support"))]
        if paint.start.debug_bounds_index != paint.end.debug_bounds_index { return Err(Outcome::InputRecords); }
        let listeners = paint.start.mouse_listeners_index != paint.end.mouse_listeners_index;
        let hover_held = self.scroll_hover.deadline
            .is_some_and(|end| cx.background_executor().now() < end);
        if !hover_held && (listeners || view.stale_input
            || self.hits_scroll_row(&frame.hitboxes, input.clone(), Point::default())
            || self.hits_scroll_row(&frame.hitboxes, input.clone(), delta))
        {
            return Err(Outcome::Hover);
        }
        let marker = paint.start.scene_index;
        if paint.end.scene_index != marker + 1 { return Err(Outcome::Marker); }
        let crate::scene::PaintOperationRef::DeferredScroll(old) =
            old_paint.scene.paint_operations.view(marker).ok_or(Outcome::Marker)? else { return Err(Outcome::Marker); };
        let scale = self.scale_factor();
        let old_delta = view.source.translation(origin, scale).ok_or(Outcome::PreviousTranslation)?;
        let old_expected = view.source.placement(view.viewport, scale, old_delta).ok_or(Outcome::PreviousPlacement)?;
        if !old.same_paint(&old_expected) { return Err(Outcome::PreviousMarker); }
        let physical = view.source.translation(origin + delta, scale).ok_or(Outcome::FractionalTranslation)?;
        let placement = view.source.placement(view.viewport, scale, physical).ok_or_else(|| {
            if !view.source.covers(view.viewport.bounds.scale(scale), physical) {
                Outcome::Coverage
            } else {
                Outcome::PlacementGeometry
            }
        })?;
        let damage = placement.visual_bounds();
        // The View and enclosing damage records keep the same fixed
        // viewport. No stale damage bounds may survive the transaction.
        if let Some(slot) = slot {
            let record = frame.view_retention_records[slot].record.as_ref().expect("validated view");
            let descendants = record.scene_segments.resolve(&frame.retained_scene_segments).ok_or(Outcome::Damage)?;
            let segment = frame.retained_scene_segments.get(descendants.end).ok_or(Outcome::Damage)?;
            if segment.entity_id != view.owner || segment.scene_range(frame.scene()) != Some(marker..marker + 1)
                || segment.bounds != damage
            {
                return Err(Outcome::Damage);
            }
        } else if frame.retained_scene_segments.iter().any(|segment| {
            segment.scene_range(frame.scene()).is_none_or(|range| range.contains(&marker) && segment.bounds.intersect(&damage) != damage)
        }) {
            return Err(Outcome::Damage);
        }
        Ok(PlacementMember {
            marker, placement, key, slot,
            mounted_source, offset, sampled, delta, hitboxes: input,
            damage,
            stale_input: view.stale_input || listeners || (hover_held && !hitboxes(&pre).is_empty()),
        })
    }

    /// Commit before begin_draw_cycle. All rejection paths are side-effect
    /// free with respect to the frame and leave the dirty request available
    /// for normal rendering. No app callbacks execute between the final
    /// generation check and committing the CPU records + immutable Paint.
    pub(super) fn try_commit_scroll_placement(&mut self, cx: &mut App) -> bool {
        if self.invalidator.pending_placement().is_none() { return false; }
        // Also covers synchronous Window::draw callers outside platform RAF.
        self.invalidate_scroll_reads();
        let started = Instant::now();
        let transaction = match self.prepare_scroll_placement(cx) {
            Ok(transaction) => transaction,
            Err(outcome) => {
                // Keep the unvalidated detached materialization path
                // opt-in until native cross-platform regressions pass.
                // The fixed-membership fast path above stays unchanged.
                if matches!(outcome, Outcome::MissingCapture)
                    && super::scroll_rows::experimental_row_boundary_enabled()
                    && self.try_commit_uniform_boundary(cx, started)
                {
                    return true;
                }
                scroll_placement::record(outcome);
                log::trace!(target: "gpui::diagnostics", "gpui placement rejected: {outcome:?}");
                return false;
            }
        };
        if self.rendered_frame.scene().revision != transaction.source_revision
            || transaction.members.iter().any(|member| *member.offset.borrow() != member.sampled)
            || transaction.rows.iter().any(|list| list.sample_read.status() != crate::StateReadStatus::Unchanged)
            || !self.invalidator.commit_placement(transaction.epoch, &transaction.owners)
        {
            scroll_placement::record(Outcome::CommitRace);
            return false;
        }
        let frame = &mut self.rendered_frame;
        for member in &transaction.members {
            if let Some(slot) = member.slot {
                let record = frame.view_retention_records[slot].record.as_mut()
                    .expect("validated retained view");
                record.bounds.origin += member.delta;
                Rc::make_mut(&mut record.context).element_offset += member.delta;
                record.splice_safe = false;
            } else {
                frame.invalidate_view_splice_for_marker(member.marker);
            }
            member.adopt_scroll_input(&mut frame.scroll_views);
            frame.mounted_scroll_sources[member.mounted_source].acknowledge(&member.offset.version);
        }
        let mut stale_rows = false;
        let mut row_damage = smallvec::SmallVec::<[Bounds<crate::ScaledPixels>; 1]>::new();
        for list in transaction.rows {
            row_damage.push(list.damage);
            if list.stale_input {
                stale_rows = true;
                self.scroll_hover.row_owners.insert(list.owner);
            }
            list.commit(frame);
        }
        frame.commit_scroll_placements(Arc::clone(&transaction.paint), &transaction.input_moves);
        let stale_input = stale_rows || transaction.members.iter().any(|member| member.stale_input);
        self.finish_scroll_placement_publication(
            transaction.paint,
            transaction.members.iter().map(|member| member.damage).chain(row_damage),
            stale_input, started, cx,
        );
        true
    }

    /// Identical presentation lifecycle for fixed and variable native
    /// placement transactions. All CPU records must already be adopted.
    pub(super) fn finish_scroll_placement_publication(
        &mut self, paint: Arc<super::Paint>,
        damage: impl IntoIterator<Item = Bounds<crate::ScaledPixels>>,
        stale_input: bool, started: Instant, cx: &mut App,
    ) {
        self.mouse_hit_test = self.pointer_hit_test(&self.rendered_frame, self.mouse_position);
        if let Some(started_at) = self.invalidator.take_dirty_to_present_start() {
            self.active_dirty_to_present_started_at = Some(
                self.active_dirty_to_present_started_at.map_or(started_at, |active| active.min(started_at)));
        }
        if !self.needs_present.get() {
            self.render_dirty_region = super::DirtyRegion::empty();
        }
        for bounds in damage {
            self.render_dirty_region.push(bounds);
        }
        let viewport = Bounds::new(Point::default(), self.viewport_size).scale(self.scale_factor);
        self.render_dirty_region.coalesce_if_large(viewport, super::DIRTY_REGION_FULL_REDRAW_RATIO);
        self.render_present_mode = if self.render_dirty_region.is_full() {
            super::PartialPresentMode::FullRedraw
        } else { super::PartialPresentMode::Partial };
        self.render_trim_policy = super::RetainedResourceTrimPolicy::None;
        self.idle_render_frames = 0;
        self.backdrop_blur_damage = Default::default();
        self.presentation_state.publish_pending(paint, Vec::new());
        self.needs_present.set(true);
        self.refreshing = false;
        self.dirty_frame_scheduled = false;
        self.draw_was_degraded = false;
        self.frame_can_degrade = false;
        self.draw_deadline = None;
        self.checked_scroll_generation = Some(crate::state_generation());
        self.mounted_scroll_routing.get_mut().acknowledge_all();
        self.last_generation_stats = super::state::FrameGenerationStats::default();
        self.last_generation_stats.scene = self.rendered_frame.scene().frame_metrics();
        self.last_generation_stats.frame_retained_capacity = self.rendered_frame.retained_capacity();
        self.last_generation_stats.scene_finish_elapsed = started.elapsed();
        self.last_generation_stats.finalize_elapsed = started.elapsed();
        super::record_dirty_region_metrics(self.render_dirty_region.rect_count(), self.render_dirty_region.area() as usize);
        super::record_scene_frame_metrics(self.last_generation_stats.scene);
        super::record_frame_retained_capacity(self.last_generation_stats.frame_retained_capacity);
        self.reset_cursor_style(cx);
        if stale_input {
            self.schedule_scroll_hover_restore(cx);
        }
        scroll_placement::record(Outcome::Committed);
        log::trace!(target: "gpui::diagnostics", "gpui placement-only frame committed without root traversal");
    }

    pub(crate) fn with_scroll_viewport<R>(
        &mut self,
        scroll_source: Option<Weak<ScrollOffset>>,
        offset: Point<Pixels>,
        direct_child: Option<(EntityId, Option<TrackedScrollRange>)>,
        prepaint: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let Some(scroll_source) = scroll_source.filter(|_| self.scroll_row_replay_is_enabled()) else {
            return prepaint(self);
        };
        let viewport = self.visual_content_mask();
        let previous = self.next_frame.scroll_views.viewport.take();
        if previous.is_none()
            && self.visual_scale() == 1.
            && self.element_visual_transform.translation == Point::default()
            && self.content_mask() == viewport
            && !viewport.bounds.is_empty()
            && offset.x == Pixels::ZERO
            && let Some(mut binding) = ScrollBinding::new(scroll_source, offset)
        {
            let owner = self.current_view();
            binding.direct = direct_child.filter(|(child, _)| *child != owner)
                .map(|(child, range)| DirectScroll { owner, child, range });
            self.next_frame.scroll_views.viewport = Some(ScrollViewport { clip: viewport, binding });
        }
        let result = prepaint(self);
        self.next_frame.scroll_views.viewport = previous;
        result
    }

    fn scroll_viewport(&self, cx: &App) -> Option<&ScrollViewport> {
        if !self.scroll_row_replay_is_enabled()
            || !self.invalidator.scroll_content_revision().1
            || self.force_view_cache_refresh
            || cx.has_active_drag()
            || self.is_inspector_picking(cx)
        {
            return None;
        }
        #[cfg(any(feature = "inspector", debug_assertions))]
        if self.inspector.is_some() {
            return None;
        }
        #[cfg(debug_assertions)]
        if cx.has_global::<crate::DebugBelow>() {
            return None;
        }
        let debug = self.debug_visualization(cx);
        if debug.show_layout_bounds || debug.show_element_updates {
            return None;
        }
        self.next_frame
            .scroll_views
            .viewport.as_ref()
            .filter(|scope| scope.clip == self.visual_content_mask())
    }

    /// The request-layout proof still holds for a view whose only inherited
    /// change is its placement in the scrolling content.
    pub(crate) fn scroll_view_translation(
        &self,
        previous: &RetainedViewRecord,
        current: &RetainedPaintContext,
        bounds: Bounds<Pixels>,
        cx: &App,
    ) -> Option<Point<Pixels>> {
        let viewport = self.scroll_viewport(cx)?.clip;
        let offset = current.element_offset - previous.context.element_offset;
        if offset.x != Pixels::ZERO
            || bounds.size != previous.bounds.size
            || bounds.origin != previous.bounds.origin + offset
            || viewport != previous.context.visual_content_mask
        {
            return None;
        }
        let mut translated = (*previous.context).clone();
        translated.element_offset = current.element_offset;
        (translated == *current).then_some(offset)
    }

    pub(crate) fn prepaint_scrolled_view(
        &mut self,
        key: u64,
        owner: EntityId,
        previous: &RetainedViewRecord,
        current: &RetainedPaintContext,
        bounds: Bounds<Pixels>,
        cx: &App,
    ) -> Option<(Range<PrepaintStateIndex>, ScrollBinding)> {
        let delta = self.scroll_view_translation(previous, current, bounds, cx)?;
        let binding = &self.scroll_viewport(cx)?.binding;
        let viewport = current.visual_content_mask;
        let source = self.rendered_frame.scroll_views.views.get(&key)?;
        // Reject a new scroll handle or movement not explained by the
        // exact committed offset. Parent placement is not a scroll delta.
        if binding.delta_from(&source.binding) != Some(delta) {
            return None;
        }
        let scale = self.scale_factor();
        let physical = source.source.translation(current.element_offset, scale)?;
        if source.owner != owner
            || source.viewport != viewport
            || source.capture_revision != self.invalidator.scroll_content_revision().0
            || source
                .reads
                .iter()
                .any(|read| read.status() != StateReadStatus::Unchanged)
            || !source.source.covers(viewport.scale(scale).bounds, physical)
            || previous.descendant_count != 0
            || !self.can_reuse_prepaint(&previous.prepaint_range)
            || !self.can_reuse_paint(&previous.paint_range)
        {
            return None;
        }
        let moved_hitboxes = hitboxes(&previous.prepaint_range);
        if !self.scroll_hover_is_held(cx)
            && self.hits_scroll_row(&self.rendered_frame.hitboxes, moved_hitboxes.clone(), delta)
        {
            return None;
        }
        let mut binding = binding.clone();
        binding.direct = binding.direct.filter(|direct| direct.child == owner);
        let start = self.prepaint_index();
        if !moved_hitboxes.is_empty() {
            self.next_frame.input_clip_epoch = self.next_frame.input_clip_epoch.wrapping_add(1);
            self.next_frame.hitboxes.share(&self.rendered_frame.hitboxes, moved_hitboxes, delta);
        }
        let parent = self.next_frame.dispatch_tree.active_node_id();
        self.replay_prepaint_records(previous.prepaint_range.clone(), |_| parent);
        Some((start..self.prepaint_index(), binding))
    }

    pub(crate) fn plan_scroll_view_capture(
        &self,
        key: Option<u64>,
        element: &mut AnyElement,
        prepaint: &Range<PrepaintStateIndex>,
        bounds: Bounds<Pixels>,
        read_start: usize,
        cx: &App,
    ) -> Option<Box<ScrollViewCapture>> {
        let scope = self.scroll_viewport(cx)?;
        let viewport = scope.clip;
        // A small view within a long page leaves useful retention to the
        // enclosing view that covers the scrolling viewport.
        if bounds.size.height < viewport.bounds.size.height
            || !bounds.intersects(&viewport.bounds)
            || !self.can_capture_scroll_view_input(prepaint, viewport)
            || !element.can_capture_scrolling_view()
        {
            return None;
        }
        let mut binding = scope.binding.clone();
        binding.direct = binding.direct.filter(|direct| direct.child == self.current_view());
        Some(Box::new(ScrollViewCapture {
            key: key?,
            revision: self.invalidator.scroll_content_revision().0,
            viewport,
            binding,
            reads: cx.entities.state_reads_since(read_start),
        }))
    }

    fn can_capture_scroll_view_input(
        &self,
        prepaint: &Range<PrepaintStateIndex>,
        viewport: ContentMask<Pixels>,
    ) -> bool {
        let input = hitboxes(prepaint);
        prepaint.start.deferred_draws_index == prepaint.end.deferred_draws_index
            && prepaint.start.tooltips_index == prepaint.end.tooltips_index
            && self.next_frame.hitboxes.slices(input).all(|(slice, _)|
                slice.iter().all(|hitbox| hitbox.content_mask == viewport))
    }

    pub(crate) fn begin_scroll_content(
        &self,
        range: TrackedScrollRange,
        cx: &App,
    ) -> Option<ScrollContentCapture> {
        let scope = self.scroll_viewport(cx)?;
        let mut binding = scope.binding.clone();
        if binding.direct.is_some()
            || scope.clip.corner_radii != Default::default()
            || !self.platform_window.supports_deferred_scroll()
            || !self.scroll_hover_is_held(cx)
        {
            return None;
        }
        let owner = self.current_view();
        binding.direct = Some(DirectScroll { owner, child: owner, range: Some(range) });
        let prepaint = self.prepaint_index();
        Some(ScrollContentCapture {
            key: crate::fast::layout_key::prepaint_layout_key(self)?,
            viewport: scope.clip,
            binding,
            prepaint: prepaint.clone()..prepaint,
            read_start: cx.entities.state_read_index(),
            clip_epoch: self.next_frame.input_clip_epoch,
        })
    }

    pub(crate) fn finish_scroll_content_prepaint(
        &self, mut capture: ScrollContentCapture,
    ) -> Option<ScrollContentCapture> {
        capture.prepaint.end = self.prepaint_index();
        (self.next_frame.input_clip_epoch == capture.clip_epoch
            && self.can_capture_scroll_view_input(&capture.prepaint, capture.viewport))
            .then_some(capture)
    }

    /// Claim native mounted ownership at the actual capture insertion.
    /// Whole-view carry has no direct ownership and does not use this.
    fn remember_scroll_view(&mut self, key: u64, view: ScrollView) {
        let overwritten = self.next_frame.scroll_views.views.get(&key).is_some_and(|previous|
            previous.binding.direct.as_ref().is_some_and(|direct| direct.child == previous.owner));
        if let Some(direct) = view.binding.direct.as_ref().filter(|direct| direct.child == view.owner) {
            self.claim_mounted_scroll(direct.owner, Some(&view.binding.source_read),
                MountedScrollBinding::View(key), overwritten);
        } else if overwritten {
            self.next_frame.mounted_scroll_registration.invalidate();
        }
        self.next_frame.scroll_views.may_have_stale_input |= view.stale_input;
        self.next_frame.scroll_views.views.insert(key, view);
    }

    pub(crate) fn paint_scroll_content(
        &mut self,
        capture: ScrollContentCapture,
        cx: &mut App,
        paint: impl FnOnce(&mut Self, &mut App),
    ) {
        if self.visual_content_mask() != capture.viewport
            || !capture.binding.sample_still_current()
            || self.scene_animation.is_some()
            || self.next_frame.painter.is_capturing_blur()
        {
            return paint(self, cx);
        }
        let owner = self.current_view();
        let prepaint = capture.prepaint;
        let start = self.paint_index();
        let suppress_hover = !hitboxes(&prepaint).is_empty();
        let previous = self.rendered_frame.scroll_views.views.get(&capture.key)
            .filter(|view| view.content.is_some() && view.binding.same_source(&capture.binding))
            .map(|view| Arc::clone(&view.source));
        let source = self.capture_scroll_paint(
            capture.binding.sampled, suppress_hover, previous.as_deref(),
            ScrollPaintTarget::DirectView, None, cx, paint,
        );
        if suppress_hover {
            self.schedule_scroll_hover_restore(cx);
        }
        let paint = start..self.paint_index();
        if paint.end.scene_index != paint.start.scene_index + 1 {
            if suppress_hover {
                self.scroll_hover.row_owners.insert(owner);
            }
            return;
        }
        // The outer capture may itself be nested; never publish its local
        // operation coordinate as a root retained range.
        if self.next_frame.painter.scroll_capture_index().is_some() { return; }
        let Some(prepaint) = RetainedPrepaintRange::capture(&self.next_frame.accessed_element_states, &self.next_frame.hitboxes, &self.next_frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Current), prepaint) else { return; };
        let Some(paint) = RetainedPaintRange::capture(self.next_frame.scene(),
            &self.next_frame.accessed_element_states, &self.next_frame.mouse_listeners, &self.next_frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Current), paint) else { return; };
        self.remember_scroll_view(capture.key, ScrollView {
            capture_revision: self.invalidator.scroll_content_revision().0,
            owner,
            viewport: capture.viewport,
            binding: capture.binding,
            source,
            reads: cx.entities.state_reads_since(capture.read_start),
            stale_input: suppress_hover,
            content: Some(ScrollContentRecords { prepaint, paint }),
        });
    }

    pub(crate) fn paint_scroll_view(
        &mut self,
        capture: ScrollViewCapture,
        owner: EntityId,
        element: &mut AnyElement,
        prepaint: &Range<PrepaintStateIndex>,
        context: &RetainedPaintContext,
        cx: &mut App,
    ) {
        let input = hitboxes(prepaint);
        let suppress_hover = !input.is_empty() && self.scroll_hover_is_held(cx);
        if self.visual_content_mask() != capture.viewport
            || !capture.binding.sample_still_current()
            || self.scene_animation.is_some()
            || self.next_frame.painter.is_capturing_blur()
            || (!suppress_hover && self.hits_scroll_row(&self.next_frame.hitboxes, input, Point::default()))
        {
            element.paint(self, cx);
            return;
        }
        let read_start = cx.entities.state_read_index();
        let previous_source = self.rendered_frame.scroll_views.views.get(&capture.key)
            .filter(|previous| previous.owner == owner && previous.viewport == capture.viewport
                && previous.binding.same_source(&capture.binding))
            .map(|previous| Arc::clone(&previous.source));
        let target = if capture.binding.direct.is_some() {
            ScrollPaintTarget::DirectView
        } else {
            ScrollPaintTarget::View
        };
        let source = self.capture_scroll_paint(context.element_offset, suppress_hover,
            previous_source.as_deref(), target, None, cx, |window, cx| element.paint(window, cx));
        if suppress_hover {
            self.schedule_scroll_hover_restore(cx);
        }
        let paint_reads = cx.entities.state_reads_since(read_start);
        let reads = if paint_reads.is_empty() {
            capture.reads
        } else {
            capture
                .reads
                .iter()
                .chain(paint_reads.iter())
                .cloned()
                .collect()
        };
        self.remember_scroll_view(
            capture.key,
            ScrollView {
                capture_revision: capture.revision,
                owner,
                viewport: capture.viewport,
                binding: capture.binding,
                source,
                reads,
                stale_input: suppress_hover,
                content: None,
            },
        );
    }

    pub(crate) fn paint_scrolled_view(
        &mut self,
        key: u64,
        binding: ScrollBinding,
        previous: &RetainedViewRecord,
        context: &RetainedPaintContext,
        cx: &App,
    ) {
        let mut source = self.rendered_frame.scroll_views.views[&key].clone();
        // Use the placement proven in Prepaint, not a fresh read after
        // application callbacks may have mutated the scroll handle.
        source.binding = binding;
        let scale = self.scale_factor();
        let delta = source
            .source
            .translation(context.element_offset, scale)
            .expect("prepaint proved integral scroll");
        let unchanged = previous.context.element_offset == context.element_offset;
        let old_range = previous.paint_range.start.scene_index..previous.paint_range.end.scene_index;
        let was_deferred = old_range.len() == 1 && matches!(
            self.rendered_frame.scene().paint_operations.view(old_range.start),
            Some(crate::scene::PaintOperationRef::DeferredScroll(_))
        );
        let viewport = source.viewport.scale(scale);
        let target = if source.binding.direct.is_some() {
            ScrollPaintTarget::DirectView
        } else {
            ScrollPaintTarget::View
        };
        // Only Nova consumes logical roots. An independently ordered
        // frozen source can be emitted without projecting any primitives.
        let deferred = (!unchanged || was_deferred)
            && self.platform_window.supports_deferred_scroll()
            && self.scene_animation.is_none()
            && target.placement(&source.source, source.viewport, scale, delta)
                .is_some_and(|placement| self.next_frame.painter.push_scroll_placement_against(
                    self.rendered_frame.scene(), old_range.clone(), placement,
                ));
        if !deferred {
            if unchanged && !was_deferred {
                self.replay_validated_scene(old_range);
            } else {
                source.source.replay(&mut self.next_frame.painter, viewport, delta);
            }
        }
        self.replay_validated_paint_records(&previous.paint_range);
        if !hitboxes(&previous.prepaint_range).is_empty() && self.scroll_hover_is_held(cx) {
            source.stale_input = true;
            self.schedule_scroll_hover_restore(cx);
        }
        source.stale_input |= delta != Point::default()
            && previous.paint_range.start.mouse_listeners_index
                != previous.paint_range.end.mouse_listeners_index;
        self.remember_scroll_view(key, source);
    }

    /// Mouse closures may compare against the original prepaint bounds.
    /// Restore those callbacks before dispatching positional input. Native
    /// wheels remain on the enclosing scroller and use translated hitboxes.
    pub(super) fn refresh_scrolled_view_input(&mut self, cx: &mut App) {
        self.scroll_hover.deadline = None;
        self.scroll_hover.timer.take();
        if self.invalidate_scrolled_view_input() {
            self.draw(cx).clear();
        }
    }

    pub(super) fn note_scroll_wheel_for_hover(&mut self, cx: &App) {
        self.scroll_hover.deadline = Some(cx.background_executor().now() + SCROLL_HOVER_DELAY);
    }

    pub(super) fn scroll_view_hover_suppressed(&self) -> bool {
        self.scroll_hover.painting
    }

    pub(super) fn scroll_hover_deadline_active(&self, cx: &App) -> bool {
        self.scroll_hover.deadline.is_some_and(|end| cx.background_executor().now() < end)
    }

    pub(super) fn can_defer_scroll_hover_restore(&self, cx: &App) -> bool {
        // As in GPUI Fast's hover freeze, redundant moves at the wheel position
        // need not unfreeze hover. Pending timed recovery still owns the repaint.
        self.scroll_hover.timer.is_some() && self.scroll_hover_deadline_active(cx)
    }

    pub(super) fn scroll_hover_is_held(&self, cx: &App) -> bool {
        self.invalidator.scroll_content_revision().1 && self.scroll_hover_deadline_active(cx)
    }

    fn invalidate_scrolled_view_input(&mut self) -> bool {
        let scroll_views = &self.rendered_frame.scroll_views;
        let row_owners = self.scroll_hover.row_owners.drain();
        self.invalidator.invalidate_dependent_views(
            scroll_views
                .may_have_stale_input
                .then(|| scroll_views.views.values())
                .into_iter()
                .flatten()
                .filter(|view| view.stale_input)
                .map(|view| view.owner)
                .chain(row_owners),
        )
    }

    pub(super) fn schedule_scroll_hover_restore(&mut self, cx: &App) {
        if self.scroll_hover.timer.is_some() || self.scroll_hover.deadline.is_none() {
            return;
        }
        // One timer per window. Later wheel events extend its deadline without
        // allocating another task. Only committed captured views need repaint.
        self.scroll_hover.timer = Some(self.spawn(cx, async |cx| {
            let mut delay = SCROLL_HOVER_DELAY;
            loop {
                cx.background_executor.timer(delay).await;
                let Ok(Some(remaining)) = cx.update(|window, cx| {
                    let deadline = window.scroll_hover.deadline?;
                    if let Some(remaining) = deadline.checked_duration_since(cx.background_executor().now())
                        && !remaining.is_zero()
                    {
                        return Some(remaining);
                    }
                    window.scroll_hover.deadline = None;
                    window.scroll_hover.timer.take();
                    if window.invalidate_scrolled_view_input() {
                        window.schedule_dirty_frame();
                    }
                    None
                }) else {
                    break;
                };
                delay = remaining;
            }
        }));
    }
}


#[cfg(test)]
mod binding_tests {
    use super::*;
    use crate::{point, px};

    #[gpui::test]
    fn native_div_scroll_restores_click_after_placement(cx: &mut crate::TestAppContext) {
        use crate::{
            Context, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, Modifiers,
            MouseMoveEvent, ParentElement, PlatformInput, Render, ScrollDelta, ScrollHandle,
            ScrollWheelEvent, StatefulInteractiveElement, Styled, div,
        };
        use std::cell::Cell;

        struct Sidebar {
            builds: Rc<Cell<usize>>,
            selected: Rc<Cell<Option<usize>>>,
            scroll: ScrollHandle,
        }
        impl Render for Sidebar {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                div().id("ordinary-scroll").w(px(160.)).h(px(80.)).overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children((0..20).map(|row| {
                        let selected = self.selected.clone();
                        div().id(row).h(px(20.)).flex_shrink_0().bg(crate::blue())
                            .hover(|style| style.bg(crate::green()))
                            .on_click(move |_, _, _| selected.set(Some(row)))
                    }))
            }
        }
        let builds = Rc::new(Cell::new(0));
        let selected = Rc::new(Cell::new(None));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Sidebar { builds: builds.clone(), selected: selected.clone(), scroll: ScrollHandle::new() }
        });
        let pointer = point(px(10.), px(5.));
        let wheel = || PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: pointer,
            delta: ScrollDelta::Pixels(point(px(0.), px(-20.))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let before = builds.get();
            window.dispatch_event(wheel(), app);
            match window.prepare_scroll_placement(app) {
                Ok(candidate) => assert!(candidate.members[0].slot.is_none()),
                Err(outcome) => panic!("ordinary Div placement rejected: {outcome:?}"),
            }
            window.draw(app).clear();
            assert_eq!(builds.get(), before);

            let input_is_stale = |window: &Window| {
                window
                    .rendered_frame
                    .scroll_views
                    .views
                    .values()
                    .any(|view| view.stale_input)
            };
            assert!(input_is_stale(window));
            assert!(!window.rendered_frame.has_continuous_mouse_move_listener);
            let paint = window.rendered_frame.published_paint();
            for input in [
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pointer,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("a").unwrap(),
                    is_held: false,
                }),
                PlatformInput::TextPreedit("拼".into()),
                PlatformInput::TextInput("拼".into()),
            ] {
                window.dispatch_event(input, app);
                assert!(Arc::ptr_eq(&paint, &window.rendered_frame.published_paint()));
                assert!(input_is_stale(window));
            }
        });
        cx.simulate_click(pointer, Modifiers::default());
        assert_eq!(selected.get(), Some(2));
    }

    #[gpui::test]
    fn logical_placement_skips_root_when_shadow_requires_owner_replay(cx: &mut crate::TestAppContext) {
        use crate::{AppContext as _, Context, Entity, InteractiveElement, IntoElement,
            ParentElement, PlatformInput, Render, ScrollDelta, ScrollHandle, ScrollWheelEvent,
            StatefulInteractiveElement, Styled, div, point, px};
        use std::cell::Cell;

        struct Page;
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().relative().w(px(200.)).h(px(512.)).flex_shrink_0().child(
                    div().absolute().left(px(20.)).top(px(128.)).size(px(32.)).bg(crate::red()).shadow_sm()
                )
            }
        }
        struct Scroller {
            child: Entity<Page>,
            builds: Rc<Cell<usize>>,
            scroll: ScrollHandle,
        }
        impl Render for Scroller {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                div().id("direct-scroller").w(px(200.)).h(px(128.)).overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().w_full().pt(px(12.)).child(self.child.clone()))
            }
        }
        let builds = Rc::new(Cell::new(0));
        let scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view(|window, cx| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Scroller { child: cx.new(|_| Page), builds: builds.clone(), scroll: scroll.clone() }
        });
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(30.), px(71.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(-32.), app);
            window.draw(app).clear();
            assert!(window.rendered_frame.scene().paint_operations.has_deferred_scroll());
            assert!(window.test_present().is_accepted());
            let before = builds.get();
            let old = window.rendered_frame.published_paint();
            assert!(old.layers.frames.is_empty(), "blurred shadow needs owner replay");
            window.dispatch_event(wheel(-32.), app);
            assert!(window.refreshing, "the native wheel scheduled a frame");
            assert!(window.prepare_scroll_placement(app).is_ok(), "complete source must admit placement");
            window.draw(app).clear();
            let new = window.rendered_frame.published_paint();
            assert_eq!(builds.get(), before, "root Render must not execute");
            assert_eq!(window.last_generation_stats.prepaint_elapsed, Duration::ZERO);
            assert_eq!(window.last_generation_stats.paint_elapsed, Duration::ZERO);
            assert_ne!(old.scene.revision, new.scene.revision);
            assert!(!window.invalidator.is_dirty());
            assert!(!window.refreshing);
            assert_eq!(old.scene.len(), new.scene.len());
            assert!(new.layers.frames.is_empty());
            let old_raster = old.owner_fallback().unwrap().unwrap();
            let new_raster = new.owner_fallback().unwrap().unwrap();
            assert!(!old_raster.scene.shadows.is_empty());
            assert_eq!(old_raster.scene.shadows.len(), new_raster.scene.shadows.len());
            for (old, new) in old_raster.scene.shadows.iter().zip(new_raster.scene.shadows.iter()) {
                assert_eq!(
                    new.bounds.origin.y - old.bounds.origin.y,
                    px(-32.).scale(window.scale_factor()),
                );
            }
            let before = builds.get();
            assert!(window.test_present().is_accepted());
            window.dispatch_event(wheel(-250.), app);
            assert!(matches!(
                window.prepare_scroll_placement(app),
                Err(Outcome::Coverage)
            ), "coverage miss must be classified before falling back");
            window.draw(app).clear();
            assert!(builds.get() > before);

            // A scroll request which must run during prepaint revokes the
            // prior position proof even if the same wheel listener moves.
            window.dispatch_event(wheel(20.), app);
            window.draw(app).clear();
            scroll.scroll_to_top_of_item(0);
            window.dispatch_event(wheel(12.), app);
            assert!(window.prepare_scroll_placement(app).is_err());
            window.draw(app).clear();
            assert_eq!(scroll.offset().y, Pixels::ZERO);
        });
    }

    #[gpui::test]
    fn stable_uniform_rows_publish_placement_without_root_or_row_build(cx: &mut crate::TestAppContext) {
        use crate::{Context, IntoElement, Render, Styled, UniformListScrollHandle, uniform_list_each,
            PlatformInput, ScrollDelta, ScrollWheelEvent, div};
        use std::cell::Cell;
        struct Rows {
            root_builds: Rc<Cell<usize>>,
            row_builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.root_builds.set(self.root_builds.get() + 1);
                let builds = self.row_builds.clone();
                uniform_list_each("placement-rows", 100, move |row, _, _| {
                    builds.set(builds.get() + 1);
                    div().w_full().h(px(24.)).bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                })
                .with_item_height(px(24.))
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.))
            }
        }
        let root_builds = Rc::new(Cell::new(0));
        let row_builds = Rc::new(Cell::new(0));
        let scroll = UniformListScrollHandle::new();
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { root_builds: root_builds.clone(), row_builds: row_builds.clone(), scroll: scroll.clone() }
        });
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(8.), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(-1.), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let before = (root_builds.get(), row_builds.get());
            let old = window.rendered_frame.published_paint();
            window.dispatch_event(wheel(-1.), app);
            let candidate = window.prepare_scroll_placement(app).expect("same visible row set");
            assert!(candidate.rows.len() == 1);
            window.draw(app).clear();
            assert_eq!((root_builds.get(), row_builds.get()), before);
            let moved = window.rendered_frame.published_paint();
            assert_ne!(moved.scene.revision, old.scene.revision);
            assert_eq!(window.last_generation_stats.prepaint_elapsed, Duration::ZERO);
            assert_eq!(window.last_generation_stats.paint_elapsed, Duration::ZERO);
            assert!(window.test_present().is_accepted());
            // Cross a row boundary. The normal retained row path must
            // materialize the entering row instead of moving stale members.
            window.dispatch_event(wheel(-24.), app);
            assert!(window.prepare_scroll_placement(app).is_err());
            window.draw(app).clear();
            assert!(row_builds.get() > before.1);
        });
    }

    #[gpui::test]
    fn versioned_uniform_placement_checks_buffered_row_revisions(cx: &mut crate::TestAppContext) {
        use crate::{
            Context, IntoElement, PlatformInput, Render, ScrollDelta, ScrollWheelEvent, Styled,
            UniformListScrollHandle, div, uniform_list_each,
        };
        use std::cell::Cell;

        struct Rows {
            revision: Rc<Cell<u64>>,
            builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let revision = self.revision.clone();
                let builds = self.builds.clone();
                uniform_list_each("versioned-rows", 100, move |_, _, _| {
                    builds.set(builds.get() + 1);
                    div().h(px(24.)).w_full().bg(crate::blue())
                })
                .with_item_height(px(24.))
                .with_row_revision(move |row| if row == 2 { revision.get() } else { 0 })
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.))
            }
        }
        let revision = Rc::new(Cell::new(0));
        let builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows {
                revision: revision.clone(),
                builds: builds.clone(),
                scroll: UniformListScrollHandle::new(),
            }
        });
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(8.), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(-1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 1);
            let before = builds.get();
            window.dispatch_event(wheel(-24.), app);
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!(builds.get(), before);
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 1);
            assert!(window.rendered_frame.scroll_rows.uniform_boundary_runs().is_none());
            assert!(window.test_present().is_accepted());

            revision.set(1);
            window.dispatch_event(wheel(-1.), app);
            assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::CaptureDependencies)));
            window.draw(app).clear();
            assert!(builds.get() > before);
        });
    }

    #[gpui::test]
    fn independent_fixed_uniform_boundary_builds_only_entering_rows(cx: &mut crate::TestAppContext) {
        assert_independent_uniform_boundary(cx, false, false, false);
    }

    #[gpui::test]
    fn independent_uniform_text_boundary_preserves_shared_text_accesses(cx: &mut crate::TestAppContext) {
        assert_independent_uniform_boundary(cx, true, false, false);
    }

    #[gpui::test]
    fn independent_uniform_mouse_boundary_restores_positional_callbacks(cx: &mut crate::TestAppContext) {
        assert_independent_uniform_boundary(cx, false, true, false);
    }

    #[gpui::test]
    fn independent_measured_uniform_boundary_builds_only_entering_rows(cx: &mut crate::TestAppContext) {
        assert_independent_uniform_boundary(cx, false, false, true);
    }

    fn assert_independent_uniform_boundary(
        cx: &mut crate::TestAppContext, with_text: bool, with_mouse: bool, measured: bool,
    ) {
        use crate::{
            Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, PlatformInput, Render, ScrollDelta, ScrollWheelEvent, Styled,
            UniformListScrollHandle, div, uniform_list_each,
        };
        use std::cell::Cell;

        struct Rows {
            roots: Rc<Cell<usize>>,
            builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
            with_text: bool,
            with_mouse: bool,
            measured: bool,
            clicked: Rc<Cell<Option<usize>>>,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.roots.set(self.roots.get() + 1);
                let builds = self.builds.clone();
                let with_text = self.with_text;
                let with_mouse = self.with_mouse;
                let clicked = self.clicked.clone();
                let list = uniform_list_each("detached-static-rows", 100, move |row, _, _| {
                    builds.set(builds.get() + 1);
                    let element = div().h(px(24.)).w_full()
                        .bg(if row % 2 == 0 { crate::blue() } else { crate::red() });
                    let element = if with_mouse {
                        let clicked = clicked.clone();
                        element.on_mouse_down(MouseButton::Left, move |_, _, _| clicked.set(Some(row)))
                    } else { element };
                    if with_text { element.child("shared text layout") } else { element }
                })
                .with_row_revision(|_| 0)
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.));
                if self.measured { list } else { list.with_item_height(px(24.)) }
            }
        }
        let roots = Rc::new(Cell::new(0));
        let builds = Rc::new(Cell::new(0));
        let clicked = Rc::new(Cell::new(None));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { roots: roots.clone(), builds: builds.clone(), scroll: UniformListScrollHandle::new(), with_text, with_mouse, measured, clicked: clicked.clone() }
        });
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(8.), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(-1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 1);
            let root_builds = roots.get();
            let row_builds = builds.get();
            window.dispatch_event(wheel(-120.), app);
            assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::MissingCapture)));
            let (_, _, entered, retired) = window.rendered_frame.scroll_rows.uniform_boundary_runs()
                .expect("outside the committed overscan");
            assert!(!entered.is_empty() && !retired.is_empty());
            window.draw(app).clear();
            assert_eq!(roots.get(), root_builds, "boundary must skip Root Render");
            assert_eq!(builds.get(), row_builds + entered.len(), "only entering rows may build");
            assert!(window.rendered_frame.scroll_rows.uniform_boundary_runs().is_none());
            assert!(window.test_present().is_accepted());

            let row_builds = builds.get();
            window.dispatch_event(wheel(-1.), app);
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!(roots.get(), root_builds);
            assert_eq!(builds.get(), row_builds);
            assert!(window.test_present().is_accepted());
            if with_mouse {
                // Offset is now 123 px; y=48 is inside logical row 7.
                // Non-wheel dispatch must restore its captured geometry.
                window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left, position: point(px(8.), px(48.)),
                    modifiers: crate::Modifiers::default(), click_count: 1, first_mouse: false,
                }), app);
                assert_eq!(clicked.get(), Some(7));
            }
        });
    }

    #[gpui::test]
    fn independent_boundary_preserves_stable_div_scroll_capture(cx: &mut crate::TestAppContext) {
        assert_same_owner_div_boundary(cx, false);
    }

    #[gpui::test]
    fn same_owner_boundary_and_div_move_share_placement_epoch(cx: &mut crate::TestAppContext) {
        assert_same_owner_div_boundary(cx, true);
    }

    fn assert_same_owner_div_boundary(cx: &mut crate::TestAppContext, moving: bool) {
        use crate::{
            Context, InteractiveElement, IntoElement, ParentElement, PlatformInput, Render,
            ScrollDelta, ScrollHandle, ScrollWheelEvent, StatefulInteractiveElement, Styled,
            UniformListScrollHandle, div, uniform_list_each,
        };
        use std::cell::Cell;

        struct Pair {
            roots: Rc<Cell<usize>>,
            builds: Rc<Cell<usize>>,
            list: UniformListScrollHandle,
            page: ScrollHandle,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.roots.set(self.roots.get() + 1);
                let builds = self.builds.clone();
                div().flex().flex_row()
                    .child(uniform_list_each("boundary-list", 100, move |row, _, _| {
                        builds.set(builds.get() + 1);
                        div().h(px(24.)).w_full()
                            .bg(if row % 2 == 0 { crate::blue() } else { crate::red() })
                    })
                    .with_item_height(px(24.))
                    .with_row_revision(|_| 0)
                    .track_scroll(self.list.clone())
                    .w(px(200.)).h(px(120.)).flex_shrink_0())
                    .child(div().id("stable-page").w(px(160.)).h(px(120.)).flex_shrink_0()
                        .overflow_y_scroll().track_scroll(&self.page)
                        .children((0..20).map(|row| {
                            div().id(row).h(px(20.)).w_full().flex_shrink_0().bg(crate::green())
                        })))
            }
        }
        let roots = Rc::new(Cell::new(0));
        let builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Pair {
                roots: roots.clone(), builds: builds.clone(),
                list: UniformListScrollHandle::new(), page: ScrollHandle::new(),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(8., -1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let views = &window.rendered_frame.scroll_views.views;
            let (&key, page) = views.iter().find(|(_, view)| view.content.is_some())
                .expect("the independent Div owns a captured paint source");
            assert!(window.mounted_scroll_routing.borrow().exact_bindings());
            assert_eq!(window.rendered_frame.mounted_scroll_sources.iter()
                .filter(|source| source.binding() == Some(MountedScrollBinding::View(key))).count(), 1);
            let source = page.source.clone();
            let sample = page.binding.sampled;
            let before = (roots.get(), builds.get());
            window.dispatch_event(wheel(8., -120.), app);
            if moving {
                window.dispatch_event(wheel(208., -20.), app);
                let (_, owners) = window.invalidator.pending_placement().expect("pending mixed sources");
                assert_eq!(owners.len(), 1);
                assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::MissingCapture)));
            }
            let (_, _, entered, _) = window.rendered_frame.scroll_rows.uniform_boundary_runs()
                .expect("the list crosses its captured boundary");
            assert!(!entered.is_empty());
            window.draw(app).clear();
            assert_eq!(roots.get(), before.0);
            assert_eq!(builds.get(), before.1 + entered.len());
            assert!(window.mounted_scroll_routing.borrow().exact_bindings());
            assert_eq!(window.rendered_frame.mounted_scroll_sources.iter()
                .filter(|source| source.binding() == Some(MountedScrollBinding::View(key))).count(), 1);
            let page = &window.rendered_frame.scroll_views.views[&key];
            assert!(Arc::ptr_eq(&page.source, &source));
            assert_eq!(page.binding.sampled, sample + point(px(0.), px(if moving { -20. } else { 0. })));
            assert!(window.rendered_frame.mounted_scroll_sources.iter().all(|source| source.unchanged()));
            let marker = page.content.as_ref().unwrap().paint.scene_range(window.rendered_frame.scene()).unwrap().start;
            assert!(matches!(window.rendered_frame.scene().paint_operations.view(marker),
                Some(crate::scene::PaintOperationRef::DeferredScroll(_))));
            assert!(window.test_present().is_accepted());

            // A subsequent scroll must consume the relocated native range,
            // not the former marker or a full application rebuild.
            window.dispatch_event(wheel(208., -20.), app);
            if moving {
                window.dispatch_event(wheel(8., -1.), app);
            }
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!(roots.get(), before.0);
            assert_eq!(builds.get(), before.1 + entered.len());
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn independent_boundary_and_div_move_share_placement_epoch(cx: &mut crate::TestAppContext) {
        use crate::{
            AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement,
            PlatformInput, Render, ScrollDelta, ScrollHandle, ScrollWheelEvent,
            StatefulInteractiveElement, Styled, UniformListScrollHandle, div, uniform_list_each,
        };
        use std::cell::Cell;

        struct Rows {
            renders: Rc<Cell<usize>>,
            builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let builds = self.builds.clone();
                uniform_list_each("mixed-boundary-rows", 100, move |row, _, _| {
                    builds.set(builds.get() + 1);
                    div().h(px(24.)).w_full()
                        .bg(if row % 2 == 0 { crate::blue() } else { crate::red() })
                })
                .with_item_height(px(24.))
                .with_row_revision(|_| 0)
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.)).flex_shrink_0()
            }
        }

        struct Page {
            renders: Rc<Cell<usize>>,
            scroll: ScrollHandle,
        }
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().id("mixed-boundary-page").w(px(160.)).h(px(120.)).flex_shrink_0()
                    .overflow_y_scroll().track_scroll(&self.scroll)
                    .children((0..20).map(|row| {
                        div().id(row).h(px(20.)).w_full().flex_shrink_0().bg(crate::green())
                    }))
            }
        }

        struct Pair {
            roots: Rc<Cell<usize>>,
            rows: Entity<Rows>,
            page: Entity<Page>,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.roots.set(self.roots.get() + 1);
                div().flex().flex_row().child(self.rows.clone()).child(self.page.clone())
            }
        }
        let roots = Rc::new(Cell::new(0));
        let rows = Rc::new(Cell::new(0));
        let builds = Rc::new(Cell::new(0));
        let pages = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, cx| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Pair {
                roots: roots.clone(),
                rows: cx.new(|_| Rows {
                    renders: rows.clone(), builds: builds.clone(),
                    scroll: UniformListScrollHandle::new(),
                }),
                page: cx.new(|_| Page { renders: pages.clone(), scroll: ScrollHandle::new() }),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(8., -1.), app);
                window.dispatch_event(wheel(208., -1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let (&key, page) = window.rendered_frame.scroll_views.views.iter()
                .find(|(_, view)| view.content.is_some()).expect("direct page capture");
            let source = page.source.clone();
            let old_sample = page.binding.sampled;
            let before = (roots.get(), rows.get(), pages.get(), builds.get());
            window.dispatch_event(wheel(8., -120.), app);
            window.dispatch_event(wheel(208., -20.), app);
            let (_, owners) = window.invalidator.pending_placement().expect("two pending sources");
            assert_eq!(owners.len(), 2);
            let entered = window.rendered_frame.scroll_rows.uniform_boundary_entered_counts();
            assert_eq!(entered.len(), 1);
            assert!(entered[0] > 0);
            assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::MissingCapture)));
            window.draw(app).clear();
            assert_eq!((roots.get(), rows.get(), pages.get()), (before.0, before.1, before.2));
            assert_eq!(builds.get(), before.3 + entered[0]);
            let page = &window.rendered_frame.scroll_views.views[&key];
            assert!(Arc::ptr_eq(&page.source, &source));
            assert_eq!(page.binding.sampled, old_sample + point(px(0.), px(-20.)));
            assert!(window.rendered_frame.mounted_scroll_sources.iter().all(|source| source.unchanged()));
            assert!(window.invalidator.pending_placement().is_none());
            assert!(window.test_present().is_accepted());

            window.dispatch_event(wheel(208., -1.), app);
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!((roots.get(), rows.get(), pages.get()), (before.0, before.1, before.2));
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn independent_boundary_preserves_stable_sibling_list(cx: &mut crate::TestAppContext) {
        assert_multi_list_boundary(cx, BoundaryPairScenario::Alternating);
    }

    #[gpui::test]
    fn simultaneous_boundaries_share_one_scratch_and_placement_epoch(cx: &mut crate::TestAppContext) {
        assert_multi_list_boundary(cx, BoundaryPairScenario::BothStructural);
    }

    #[gpui::test]
    fn mixed_boundary_keeps_following_placement_rows(cx: &mut crate::TestAppContext) {
        assert_multi_list_boundary(cx, BoundaryPairScenario::LeftStructural);
    }

    #[gpui::test]
    fn mixed_boundary_keeps_preceding_placement_rows(cx: &mut crate::TestAppContext) {
        assert_multi_list_boundary(cx, BoundaryPairScenario::RightStructural);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BoundaryPairScenario {
        Alternating,
        BothStructural,
        LeftStructural,
        RightStructural,
    }

    fn assert_multi_list_boundary(cx: &mut crate::TestAppContext, scenario: BoundaryPairScenario) {
        use crate::{Context, IntoElement, ParentElement, PlatformInput, Render, ScrollDelta,
            ScrollWheelEvent, Styled, UniformListScrollHandle, div, uniform_list_each};
        use std::cell::Cell;

        struct Pair {
            roots: Rc<Cell<usize>>,
            left_builds: Rc<Cell<usize>>,
            right_builds: Rc<Cell<usize>>,
            left: UniformListScrollHandle,
            right: UniformListScrollHandle,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.roots.set(self.roots.get() + 1);
                let list = |id: &'static str, builds: Rc<Cell<usize>>, scroll: UniformListScrollHandle| {
                    uniform_list_each(id, 100, move |row, _, _| {
                        builds.set(builds.get() + 1);
                        div().w_full().h(px(24.)).bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                    })
                    .with_item_height(px(24.))
                    .with_row_revision(|_| 0)
                    .track_scroll(scroll)
                    .w(px(200.)).h(px(120.)).flex_shrink_0()
                };
                div().flex().flex_row()
                    .child(list("left", self.left_builds.clone(), self.left.clone()))
                    .child(list("right", self.right_builds.clone(), self.right.clone()))
            }
        }
        let roots = Rc::new(Cell::new(0));
        let left = Rc::new(Cell::new(0));
        let right = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Pair {
                roots: roots.clone(), left_builds: left.clone(), right_builds: right.clone(),
                left: UniformListScrollHandle::new(), right: UniformListScrollHandle::new(),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(8., -1.), app);
                window.dispatch_event(wheel(208., -1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 2);
            assert!(window.mounted_scroll_routing.borrow().exact_bindings());
            assert_eq!(window.rendered_frame.mounted_scroll_sources.iter()
                .filter(|source| matches!(source.binding(), Some(MountedScrollBinding::Row(_)))).count(), 2);
            let initial = (roots.get(), left.get(), right.get());
            if scenario != BoundaryPairScenario::Alternating {
                let left_structural = scenario != BoundaryPairScenario::RightStructural;
                let right_structural = scenario != BoundaryPairScenario::LeftStructural;
                window.dispatch_event(wheel(8., if left_structural { -120. } else { -1. }), app);
                window.dispatch_event(wheel(208., if right_structural { -144. } else { -1. }), app);
                assert_eq!(window.rendered_frame.mounted_scroll_sources.iter().filter(|source| !source.unchanged()).count(), 2);
                assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::MissingCapture)));
                let entered = window.rendered_frame.scroll_rows.uniform_boundary_entered_counts();
                assert_eq!(entered.len(), usize::from(left_structural) + usize::from(right_structural));
                assert!(entered.iter().all(|count| *count != 0));
                let previous = window.rendered_frame.published_paint();
                window.draw(app).clear();
                assert_eq!(roots.get(), initial.0, "boundary batch must skip Root Render");
                assert_eq!(left.get() > initial.1, left_structural);
                assert_eq!(right.get() > initial.2, right_structural);
                assert!(window.rendered_frame.mounted_scroll_sources.iter().all(|source| source.unchanged()));
                assert_eq!(left.get() + right.get(), initial.1 + initial.2 + entered.iter().sum::<usize>());
                assert!(window.rendered_frame.scroll_rows.uniform_boundary_entered_counts().is_empty());
                assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 2);
                assert_ne!(previous.scene.revision, window.rendered_frame.published_paint().scene.revision);
                assert!(!window.invalidator.is_dirty());
                assert!(window.test_present().is_accepted());

                let before = (left.get(), right.get());
                window.dispatch_event(wheel(8., -1.), app);
                window.dispatch_event(wheel(208., -1.), app);
                assert!(window.prepare_scroll_placement(app).is_ok());
                window.draw(app).clear();
                assert_eq!((roots.get(), left.get(), right.get()), (initial.0, before.0, before.1));
                assert!(window.test_present().is_accepted());
                return;
            }
            window.dispatch_event(wheel(8., -120.), app);
            assert!(matches!(window.prepare_scroll_placement(app), Err(Outcome::MissingCapture)));
            let (_, _, entered, _) = window.rendered_frame.scroll_rows.uniform_boundary_runs()
                .expect("left list leaves overscan");
            assert!(!entered.is_empty());
            window.draw(app).clear();
            assert_eq!((roots.get(), left.get(), right.get()), (initial.0, initial.1 + entered.len(), initial.2));
            assert!(window.test_present().is_accepted());
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 2);

            // The unaffected list must still have valid marker, input and
            // dispatch coordinates for a later structural or position edit.
            window.dispatch_event(wheel(208., -1.), app);
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!(right.get(), initial.2);
            assert_eq!(roots.get(), initial.0);
            assert!(window.test_present().is_accepted());

            window.dispatch_event(wheel(208., -120.), app);
            let (_, _, entered, _) = window.rendered_frame.scroll_rows.uniform_boundary_runs()
                .expect("right list leaves overscan");
            let before = (left.get(), right.get());
            window.draw(app).clear();
            assert_eq!(roots.get(), initial.0);
            assert_eq!((left.get(), right.get()), (before.0, before.1 + entered.len()));
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn measured_uniform_rows_reuse_overscan_without_rebuilding(cx: &mut crate::TestAppContext) {
        use crate::{
            Context, InteractiveElement, IntoElement, ParentElement, PlatformInput, Render, ScrollDelta,
            ScrollWheelEvent, Styled, UniformListScrollHandle, div, uniform_list,
        };
        use std::cell::Cell;

        struct Rows {
            root_builds: Rc<Cell<usize>>,
            row_builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.root_builds.set(self.root_builds.get() + 1);
                let builds = self.row_builds.clone();
                div().w(px(200.)).h(px(120.)).rounded(px(8.)).overflow_hidden().child(
                    uniform_list("measured-placement", 100, move |range, _, _| {
                        builds.set(builds.get() + range.len());
                        range.map(|row| {
                            div().w_full().h(px(24.))
                                .bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                                .hover(|style| style.bg(crate::green()))
                                .child(div().overflow_hidden().child("cell"))
                        }).collect()
                    })
                    .track_scroll(self.scroll.clone())
                    .size_full(),
                )
            }
        }
        let root_builds = Rc::new(Cell::new(0));
        let row_builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows {
                root_builds: root_builds.clone(),
                row_builds: row_builds.clone(),
                scroll: UniformListScrollHandle::new(),
            }
        });
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(8.), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(-1.), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            window.dispatch_event(wheel(-1.), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let before = (root_builds.get(), row_builds.get());

            window.dispatch_event(wheel(-24.), app);
            let candidate = match window.prepare_scroll_placement(app) {
                Ok(candidate) => candidate,
                Err(outcome) => panic!("buffered row placement rejected with {outcome:?}"),
            };
            assert!(candidate.rows.len() == 1);
            window.draw(app).clear();
            assert_eq!((root_builds.get(), row_builds.get()), before);
            let paint = window.rendered_frame.published_paint();
            let materialized = paint.owner_fallback().unwrap().unwrap();
            assert!(materialized.scene.quads.iter().any(|quad| {
                quad.content_mask.corner_radii.top_left == px(8.).scale(window.scale_factor())
            }));
            assert!(window.test_present().is_accepted());

            window.dispatch_event(wheel(-72.), app);
            assert!(window.prepare_scroll_placement(app).is_err());
            window.draw(app).clear();
            assert!(row_builds.get() > before.1);
        });
    }

    #[gpui::test]
    fn measured_variable_rows_reuse_overscan_without_rebuilding(cx: &mut crate::TestAppContext) {
        use crate::{
            Context, IntoElement, ListAlignment, ListState, PlatformInput, Render, ScrollDelta,
            ScrollWheelEvent, Styled, div, list,
        };
        use std::cell::Cell;

        struct Rows {
            state: ListState,
            builds: Rc<Cell<usize>>,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let builds = self.builds.clone();
                list(self.state.clone(), move |row, _, _| {
                    builds.set(builds.get() + 1);
                    div().w_full().h(px(if row % 2 == 0 { 20. } else { 30. }))
                        .bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                        .into_any_element()
                })
                .w(px(200.)).h(px(55.))
            }
        }
        let builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { state: ListState::new(50, ListAlignment::Top, px(100.)), builds: builds.clone() }
        });
        let wheel = |dy| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(4.), px(4.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            ..Default::default()
        });
        let visible_quads = |window: &Window| {
            let paint = window.rendered_frame.published_paint();
            let materialized = paint.owner_fallback().unwrap().unwrap_or(paint);
            materialized.scene.quads.iter()
                .map(|quad| (quad.bounds, quad.content_mask, quad.background))
                .collect::<Vec<_>>()
        };
        cx.update(|window, app| {
            window.draw(app).clear();
            for dy in [-1., -20.] {
                window.dispatch_event(wheel(dy), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let before = builds.get();
            window.dispatch_event(wheel(-30.), app);
            let candidate = match window.prepare_scroll_placement(app) {
                Ok(candidate) => candidate,
                Err(outcome) => panic!("buffered variable row placement rejected with {outcome:?}"),
            };
            assert!(candidate.rows.len() == 1);
            window.draw(app).clear();
            assert_eq!(builds.get(), before);
            assert_eq!(window.last_generation_stats.prepaint_elapsed, Duration::ZERO);
            let retained = visible_quads(window);
            window.refresh();
            window.draw(app).clear();
            assert_eq!(visible_quads(window), retained);
        });
    }

    #[gpui::test]
    fn independent_owner_boundaries_share_atomic_publication(cx: &mut crate::TestAppContext) {
        assert_independent_owner_boundary(cx, false);
    }

    #[gpui::test]
    fn mixed_owner_boundary_and_placement_share_atomic_publication(cx: &mut crate::TestAppContext) {
        assert_independent_owner_boundary(cx, true);
    }

    fn assert_independent_owner_boundary(cx: &mut crate::TestAppContext, mixed: bool) {
        use crate::{AppContext as _, Context, Entity, IntoElement, ParentElement, PlatformInput,
            Render, ScrollDelta, ScrollWheelEvent, Styled, UniformListScrollHandle, div, uniform_list_each};
        use std::cell::Cell;

        struct Rows {
            renders: Rc<Cell<usize>>,
            builds: Rc<Cell<usize>>,
            model: Entity<u32>,
            shared: Entity<u32>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let builds = self.builds.clone();
                let model = self.model.clone();
                let shared = self.shared.clone();
                uniform_list_each("rows", 100, move |row, _, cx| {
                    builds.set(builds.get() + 1);
                    let value = *model.read(cx) + *shared.read(cx);
                    div().w_full().h(px(24.)).bg(if (row + value as usize) % 2 == 0 {
                        crate::red()
                    } else { crate::blue() })
                })
                .with_item_height(px(24.))
                .with_row_revision(|_| 0)
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.)).flex_shrink_0()
            }
        }
        struct Pair {
            left: Entity<Rows>,
            right: Entity<Rows>,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().flex().flex_row().child(self.left.clone()).child(self.right.clone())
            }
        }
        let root = Rc::new(Cell::new(0));
        let left = Rc::new(Cell::new(0));
        let right = Rc::new(Cell::new(0));
        let left_rows = Rc::new(Cell::new(0));
        let right_rows = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, cx| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            let shared = cx.new(|_| 1u32);
            let left_model = cx.new(|_| 2u32);
            let right_model = cx.new(|_| 3u32);
            Pair {
                left: cx.new(|_| Rows {
                    renders: left.clone(), builds: left_rows.clone(), model: left_model,
                    shared: shared.clone(), scroll: UniformListScrollHandle::new(),
                }),
                right: cx.new(|_| Rows {
                    renders: right.clone(), builds: right_rows.clone(), model: right_model,
                    shared, scroll: UniformListScrollHandle::new(),
                }),
                renders: root.clone(),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            for _ in 0..2 {
                window.dispatch_event(wheel(8., -1.), app);
                window.dispatch_event(wheel(208., -1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let before = (root.get(), left.get(), right.get());
            let left_before = left_rows.get();
            let right_before = right_rows.get();
            let row_before = left_before + right_before;
            window.dispatch_event(wheel(8., -120.), app);
            window.dispatch_event(wheel(208., if mixed { -1. } else { -144. }), app);
            let (_, owners) = window.invalidator.pending_placement().expect("pending owner set");
            assert_eq!(owners.len(), 2);
            let entered = window.rendered_frame.scroll_rows.uniform_boundary_entered_counts();
            assert_eq!(entered.len(), if mixed { 1 } else { 2 });
            assert!(entered.iter().all(|count| *count > 0));
            window.draw(app).clear();
            assert_eq!((root.get(), left.get(), right.get()), before);
            assert!(left_rows.get() > left_before);
            assert_eq!(right_rows.get() > right_before, !mixed);
            assert!(window.rendered_frame.mounted_scroll_sources.iter().all(|source| source.unchanged()));
            assert_eq!(left_rows.get() + right_rows.get(), row_before + entered.iter().sum::<usize>());
            assert!(window.rendered_frame.scroll_rows.uniform_boundary_entered_counts().is_empty());
            assert!(!window.invalidator.is_dirty());
            assert!(window.test_present().is_accepted());
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -1.), app);
            assert!(window.prepare_scroll_placement(app).is_ok());
            window.draw(app).clear();
            assert_eq!((root.get(), left.get(), right.get()), before);
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn independent_uniform_lists_share_one_atomic_placement(cx: &mut crate::TestAppContext) {
        use crate::{AppContext as _, Context, Entity, IntoElement, ParentElement, PlatformInput,
            Render, ScrollDelta, ScrollWheelEvent, Styled, UniformListScrollHandle, div, uniform_list_each};
        use std::cell::Cell;

        struct Rows {
            builds: Rc<Cell<usize>>,
            scroll: UniformListScrollHandle,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                uniform_list_each("rows", 100, |row, _, _| {
                    div().w_full().h(px(24.)).bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                })
                .with_item_height(px(24.))
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.)).flex_shrink_0()
            }
        }
        struct Pair {
            left: Entity<Rows>,
            right: Entity<Rows>,
            builds: Rc<Cell<usize>>,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                div().flex().flex_row().child(self.left.clone()).child(self.right.clone())
            }
        }
        let root_builds = Rc::new(Cell::new(0));
        let left_builds = Rc::new(Cell::new(0));
        let right_builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, cx| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Pair {
                left: cx.new(|_| Rows { builds: left_builds.clone(), scroll: UniformListScrollHandle::new() }),
                right: cx.new(|_| Rows { builds: right_builds.clone(), scroll: UniformListScrollHandle::new() }),
                builds: root_builds.clone(),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -1.), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let before = (root_builds.get(), left_builds.get(), right_builds.get());

            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -2.), app);
            let candidate = window.prepare_scroll_placement(app).expect("independent list placement");
            assert_eq!(candidate.rows.len(), 2);
            assert!(candidate.members.is_empty());
            let previous = window.rendered_frame.published_paint();
            window.draw(app).clear();
            assert_eq!((root_builds.get(), left_builds.get(), right_builds.get()), before);
            let published = window.rendered_frame.published_paint();
            assert_ne!(published.scene.revision, previous.scene.revision);
            assert!(!window.invalidator.is_dirty());
            assert!(window.test_present().is_accepted());

            // One list leaves its captured range. Neither list may commit
            // a partial position variant before the normal draw fallback.
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -240.), app);
            assert!(window.prepare_scroll_placement(app).is_err());
            assert!(Arc::ptr_eq(&published, &window.rendered_frame.published_paint()));
            assert!(window.invalidator.is_dirty());
        });
    }

    #[gpui::test]
    fn same_owner_uniform_lists_share_one_atomic_placement(cx: &mut crate::TestAppContext) {
        use crate::{Context, IntoElement, ParentElement, PlatformInput, Render, ScrollDelta,
            ScrollWheelEvent, Styled, UniformListScrollHandle, div, uniform_list_each};
        use std::cell::Cell;

        struct Pair {
            builds: Rc<Cell<usize>>,
            left: UniformListScrollHandle,
            right: UniformListScrollHandle,
        }
        impl Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                let list = |id: &'static str, scroll: UniformListScrollHandle| {
                    uniform_list_each(id, 100, |row, _, _| {
                        div().w_full().h(px(24.)).bg(if row % 2 == 0 { crate::red() } else { crate::blue() })
                    })
                    .with_item_height(px(24.))
                    .track_scroll(scroll)
                    .w(px(200.)).h(px(120.)).flex_shrink_0()
                };
                div().flex().flex_row()
                    .child(list("left", self.left.clone()))
                    .child(list("right", self.right.clone()))
            }
        }
        let builds = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Pair {
                builds: builds.clone(),
                left: UniformListScrollHandle::new(),
                right: UniformListScrollHandle::new(),
            }
        });
        let wheel = |x, delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(x), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -1.), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let before = builds.get();
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -2.), app);
            let candidate = window.prepare_scroll_placement(app).expect("same-owner list placement");
            assert_eq!(candidate.owners.len(), 1);
            assert_eq!(candidate.rows.len(), 2);
            assert!(candidate.members.is_empty());
            let previous = window.rendered_frame.published_paint();
            window.draw(app).clear();
            assert_eq!(builds.get(), before);
            let published = window.rendered_frame.published_paint();
            assert_ne!(published.scene.revision, previous.scene.revision);
            assert!(!window.invalidator.is_dirty());
            assert!(window.test_present().is_accepted());

            // A source outside its captured membership cannot be skipped
            // while the other source publishes against the shared epoch.
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -240.), app);
            assert!(window.prepare_scroll_placement(app).is_err());
            assert!(Arc::ptr_eq(&published, &window.rendered_frame.published_paint()));
            assert!(window.invalidator.is_dirty());
        });
    }

    #[test]
    fn placement_batch_rejects_overlapping_scene_and_input_records() {
        let mut spans = [12..18, 2..8, 8..12];
        assert!(disjoint_placement_ranges(&mut spans));
        let mut spans = [2..8, 7..12];
        assert!(!disjoint_placement_ranges(&mut spans));

        let delta = point(px(0.), px(-2.));
        let other = point(px(0.), px(-3.));
        let mut moves = smallvec::smallvec![(3..5, delta), (1..3, delta), (8..9, other), (2..2, other)];
        assert!(normalize_input_moves(&mut moves));
        assert_eq!(moves.as_slice(), &[(1..5, delta), (8..9, other)]);
        moves.push((4..7, other));
        assert!(!normalize_input_moves(&mut moves));
    }

    #[test]
    fn placement_requires_the_same_live_source_and_exact_sample() {
        let first = Rc::new(ScrollOffset::default());
        let second = Rc::new(ScrollOffset::default());
        let old = ScrollBinding::new(Rc::downgrade(&first), Point::default()).unwrap();
        let replacement = ScrollBinding::new(Rc::downgrade(&second), Point::default()).unwrap();
        assert_eq!(replacement.delta_from(&old), None);
        *first.borrow_mut() = point(px(0.), px(-20.));
        assert!(!old.sample_still_current());
        assert!(ScrollBinding::new(Rc::downgrade(&first), Point::default()).is_none());
        let new = ScrollBinding::new(Rc::downgrade(&first), point(px(0.), px(-20.))).unwrap();
        assert_eq!(new.delta_from(&old), Some(point(px(0.), px(-20.))));
        assert!(new.sample_still_current());
        drop(first);
        assert!(!new.sample_still_current());
    }
}
