//! Uniform-list row reuse, from GPUI Fast's lists/paint phases.
//! Capture paint past the viewport so a translated row can reveal pixels
//! that the prior frame never submitted.

use super::{PaintIndex, PrepaintStateIndex, RetainedPaintContext, scroll_paint::{ScrollPaint, ScrollPaintTarget}};
use crate::{TextAccessContext, TextAccessSource};
use crate::{
    AnyElement, App, AvailableSpace, Bounds, GlobalElementId, Pixels, Point,
    ScrollCapture, Size, StateRead, StateReadValidation, StateMutationCursor, RenderDependencies, Window,
};
use collections::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::{any::TypeId, cell::{Cell, RefCell}, collections::VecDeque, ops::Range, rc::{Rc, Weak}, sync::Arc};
use super::lifecycle::{RowNotification, WindowInvalidator};
use super::scroll_dependencies::{MountedScrollBinding, MountedScrollSource, ScrollOffset};
use super::scroll_paint::ScrollPlacement;
use super::view_retention::{RetainedPaintRange, RetainedPrepaintRange, ViewCoverage, ViewEnvelope, ViewStructureSplice};
use super::frame::{RecordId, RecordPages, RecordSpan, RecordSplicePlan};
use super::native_occurrences::OccurrenceId;
use crate::diagnostics::scroll_placement::Outcome;

#[derive(Clone)]
struct RowPlacementBinding {
    owner: crate::EntityId,
    revision: u64,
    source: RowPlacementSource,
    source_read: Option<StateRead>,
    sampled: Point<Pixels>,
    visible: Range<usize>,
    captured: Range<usize>,
    // Buffering is an admitted paint mode, not an inference from revision
    // or measurement availability. Visible-only Entity rows can be versioned.
    buffered: bool,
    row_revision: Option<RowRevision>,
    proof: Option<Rc<RowPlacementTopology>>,
    builder: Option<UniformRowBuilder>,
}

#[derive(Clone)]
enum RowPlacementSource {
    Uniform {
        offset: Weak<ScrollOffset>,
        item_count: usize,
        item_height: Pixels,
        padded: Bounds<Pixels>,
        padding_top: Pixels,
        min_y: Pixels,
        measurement: Option<Rc<RowMeasurement>>,
    },
    Variable(crate::ListPlacementProof),
}

/// The factory owns captures independently of the short-lived list element.
/// No AnyElement, element arena, or mutable App borrow survives publication.
/// Buffered placement and certified visible Entity row domains can retain
/// a builder, including visible domains rebuilt by scoped notifications.
#[derive(Clone)]
#[allow(dead_code)] // Boundary execution must restore these native scopes.
struct UniformRowBuilder {
    renderer: UniformRowRenderer,
    context: Rc<ListContext>,
    layout_parent: u64,
    dispatch_parent: OccurrenceId,
    // The factory runs before the list's row-specific mask is pushed.
    // Preserve that scope separately from the clipped row context.
    application_prefix: GlobalElementId,
    owner_path: Vec<crate::EntityId>,
    factory_context: RetainedPaintContext,
    row_mask: crate::ContentMask<Pixels>,
    // Paint inherits the interactivity paint scope, which need not match
    // the factory's prepaint scope. Capture it from the live traversal.
    paint_context: Option<RetainedPaintContext>,
    paint_key: Option<u64>,
}

impl UniformRowBuilder {
    /// The independent path deliberately uses the same materialization
    /// implementation as the ordinary UniformList. The caller must hold
    /// the native speculative claim transaction and remap the parent first.
    #[allow(dead_code)]
    fn materialize(
        &self, window: &mut Window, parent: crate::DispatchNodeId,
        row: usize, visible: &Range<usize>, origin: Point<Pixels>,
        plan: &mut RowPlan, cx: &mut App,
    ) -> Option<AnyElement> {
        if row >= self.context.item_count || plan.key != self.layout_parent
            || !plan.matches_context(&self.context)
        {
            return None;
        }
        self.with_native_scope(window, parent, super::DrawPhase::Prepaint, &self.factory_context, |window| {
            let read_start = cx.entities.dependency_read_index();
            let item = (self.renderer)(row, window, cx);
            let reads = cx.entities.row_reads_since(read_start);
            window.with_content_mask(Some(self.row_mask), |window| {
                window.materialize_uniform_row(
                    item, row, visible, origin, self.context.available_space,
                    &reads, plan, cx,
                )
            })
        }).flatten()
    }

    /// Consume only a newly materialized Element from this speculative
    /// transaction. Keep native scroll capture and dependency recording on
    /// the ordinary paint path; do not invoke retained application code a
    /// second time or paint without its real row prepaint records.
    #[allow(dead_code)]
    fn paint_materialized(
        &self, window: &mut Window, parent: crate::DispatchNodeId,
        row: usize, item: AnyElement, plan: &mut RowPlan, cx: &mut App,
    ) -> Option<()> {
        let context = self.paint_context.as_ref()?;
        if !plan.matches_context(&self.context)
            || plan.prepainted.front().is_none_or(|(index, _)| *index != row)
        {
            return None;
        }
        self.with_native_scope(window, parent, super::DrawPhase::Paint, context, |window| {
            window.paint_planned_scroll_row(Some(plan), row, Some(item), cx);
        })?;
        let record = window.next_frame.scroll_rows.rows.get(&(plan.key, row))?;
        let range = record.paint.scene_range(window.next_frame.scene())?;
        let marker = range.start;
        if range.len() != 1
            || !matches!(window.next_frame.painter.paint_operations.view(marker),
                Some(crate::scene::PaintOperationRef::DeferredScroll(_)))
        {
            return None;
        }
        Some(())
    }

    /// Restore only native scopes, not an Element or a second layout tree.
    /// The caller owns a live speculative prepaint transaction and has
    /// already relocated the dispatch parent into that transaction.
    /// In particular this must not run against the committed Frame.
    #[allow(dead_code)]
    fn with_native_scope<R>(
        &self, window: &mut Window, parent: crate::DispatchNodeId,
        phase: super::DrawPhase, context: &RetainedPaintContext,
        f: impl FnOnce(&mut Window) -> R,
    ) -> Option<R> {
        if window.invalidator.phase() != phase
            || window.next_frame.dispatch_tree.active_node_id() != Some(parent)
            || window.scale_factor() != context.device_scale_factor
            || self.owner_path.last().copied() != Some(self.context.owner)
            || window.scene_animation.is_some()
        {
            return None;
        }
        // Move the enclosing stacks aside. The captured immutable path
        // and effective values are sufficient; no copied ancestor Elements.
        use std::mem;
        let application = mem::replace(&mut window.element_id_stack,
            crate::element::ElementIdStack::from_prefix(self.application_prefix.clone()));
        let owners = mem::replace(&mut window.rendered_entity_stack, self.owner_path.clone());
        let text = mem::replace(&mut window.text_style_stack,
            crate::fast::text_style::TextStyleStack::with_inherited(&context.text_style));
        let logical = mem::replace(&mut window.content_mask_stack, vec![context.content_mask]);
        let visual = mem::replace(&mut window.visual_content_mask_stack, vec![context.visual_content_mask]);
        let offsets = mem::replace(&mut window.element_offset_stack, vec![context.element_offset]);
        let opacity = mem::replace(&mut window.element_opacity, context.opacity);
        let transform = mem::replace(&mut window.element_visual_transform,
            super::state::ElementVisualTransform { scale: context.scale, translation: context.translation });
        let raster = mem::replace(&mut window.scene_text_raster_scale, context.text_raster_scale);
        let result = window.with_rem_size(Some(context.rem_size), |window| {
            if phase == super::DrawPhase::Prepaint {
                let enclosing = crate::fast::layout_key::enter_prepaint_scope(window, self.layout_parent);
                let result = window.with_parent_layout_key(Some(self.layout_parent), f);
                crate::fast::layout_key::exit_prepaint_scope(window, enclosing);
                result
            } else {
                let previous = mem::replace(&mut window.paint_layout_key, self.paint_key);
                let result = f(window);
                window.paint_layout_key = previous;
                // Drawable::paint activates its own native prepaint node.
                window.next_frame.dispatch_tree.set_active_node(parent);
                result
            }
        });
        window.scene_text_raster_scale = raster;
        window.element_visual_transform = transform;
        window.element_opacity = opacity;
        window.element_offset_stack = offsets;
        window.visual_content_mask_stack = visual;
        window.content_mask_stack = logical;
        window.text_style_stack = text;
        window.rendered_entity_stack = owners;
        window.element_id_stack = application;
        Some(result)
    }
}

/// Native topology is owned by its captured scene interval. A boundary
/// retires only certificates whose scene or owner dependencies changed.
struct RowPlacementTopology {
    scope: super::frame::FragmentSceneSpan,
    slots: Vec<RecordId>,
    damage_limit: Option<Bounds<crate::ScaledPixels>>,
}

pub(crate) fn uniform_visible_range(
    offset: Pixels, item_height: Pixels, viewport_height: Pixels,
    padding_top: Pixels, count: usize,
) -> Range<usize> {
    let top = -offset.to_f64();
    let height = item_height.to_f64();
    let start = ((top - padding_top.to_f64()) / height).floor() as usize;
    let end = ((top + viewport_height.to_f64()) / height).ceil() as usize;
    start..end.min(count)
}

/// The ordinary list build and independent boundary preparation must
/// select exactly the same logical rows for an identical scroll sample.
fn uniform_capture_range(
    visible: &Range<usize>, count: usize, versioned: bool,
    sampled: Point<Pixels>, previous: Option<Point<Pixels>>,
) -> Range<usize> {
    let overscan = (visible.len() / 4).clamp(2, 8);
    let (before, after) = if versioned {
        let forward = (visible.len() / 2).clamp(3, 8);
        match previous.map(|previous| sampled.y.0.total_cmp(&previous.y.0)) {
            Some(std::cmp::Ordering::Less) => (overscan, forward),
            Some(std::cmp::Ordering::Greater) => (forward, overscan),
            _ => (forward, forward),
        }
    } else {
        (overscan, overscan)
    };
    visible.start.saturating_sub(before)..visible.end.saturating_add(after).min(count)
}

/// Pure membership preparation; native Frame ownership is still required
/// before any entering row can be materialized from this builder.
#[allow(dead_code)]
struct UniformBoundaryMembership {
    sampled: Point<Pixels>,
    version: crate::StateVersion,
    visible: Range<usize>,
    captured: Range<usize>,
    delta: VisibleRangeDelta,
}

impl RowPlacementBinding {
    fn measurement(&self) -> Option<&RowMeasurement> {
        match &self.source {
            RowPlacementSource::Uniform { measurement, .. } => measurement.as_deref(),
            RowPlacementSource::Variable(_) => None,
        }
    }

    fn measurement_unchanged(&self, invalidator: &WindowInvalidator, font_generation: u64) -> bool {
        self.measurement().is_none_or(|measurement| {
            measurement.unchanged(invalidator, font_generation)
        })
    }

    fn buffered(&self) -> bool {
        self.buffered
    }

    fn sample_uniform(&self) -> Option<(Point<Pixels>, crate::StateVersion, Range<usize>)> {
        let RowPlacementSource::Uniform { offset, item_count, item_height, padded, padding_top, min_y, .. } =
            &self.source else { return None; };
        let offset = offset.upgrade()?;
        let sampled = *offset.borrow();
        if sampled.x != Pixels::ZERO || !sampled.y.0.is_finite()
            || sampled.y < *min_y || sampled.y > Pixels::ZERO
        {
            return None;
        }
        let visible = uniform_visible_range(
            sampled.y, *item_height, padded.size.height, *padding_top, *item_count,
        );
        (!visible.is_empty()).then(|| (sampled, offset.version.clone(), visible))
    }

    fn sample(&self) -> Option<(Point<Pixels>, crate::StateVersion, Range<usize>)> {
        match &self.source {
            RowPlacementSource::Variable(proof) => proof.sample(),
            RowPlacementSource::Uniform { .. } => {
                let (sampled, version, visible) = self.sample_uniform()?;
                if if self.buffered() {
                    visible.start < self.captured.start || visible.end > self.captured.end
                } else {
                    visible != self.captured
                } {
                    return None;
                }
                Some((sampled, version, visible))
            }
        }
    }

    #[allow(dead_code)] // The final boundary commit will consume the entering runs.
    fn boundary_membership(&self) -> Option<UniformBoundaryMembership> {
        let builder = self.builder.as_ref()?;
        let (sampled, version, visible) = self.sample_uniform()?;
        if builder.context.owner != self.owner
            || if self.buffered() {
                visible.start >= self.captured.start && visible.end <= self.captured.end
            } else { visible == self.captured }
        {
            return None;
        }
        let captured = if self.buffered() {
            uniform_capture_range(
                &visible, builder.context.item_count, self.row_revision.is_some(), sampled, Some(self.sampled),
            )
        } else {
            // Visible leaf captures never materialize opaque hidden views.
            visible.clone()
        };
        let delta = VisibleRangeDelta::between(&self.captured, &captured);
        Some(UniformBoundaryMembership { sampled, version, visible, captured, delta })
    }

    /// Mixed structural transactions keep an already captured list's
    /// membership unchanged. They must not recalculate overscan or
    /// materialize rows just because a sibling crosses its boundary.
    fn transaction_membership(&self) -> Option<UniformBoundaryMembership> {
        if let Some(boundary) = self.boundary_membership() {
            return Some(boundary);
        }
        let builder = self.builder.as_ref()?;
        let (sampled, version, visible) = self.sample_uniform()?;
        if !self.buffered() || builder.context.owner != self.owner
            || visible.start < self.captured.start || visible.end > self.captured.end
            || sampled == self.sampled
        {
            return None;
        }
        let captured = self.captured.clone();
        let delta = VisibleRangeDelta::between(&captured, &captured);
        Some(UniformBoundaryMembership { sampled, version, visible, captured, delta })
    }

    fn origin(&self, row: usize, offset: Point<Pixels>, previous: Point<Pixels>) -> Point<Pixels> {
        match &self.source {
            RowPlacementSource::Variable(_) => previous + (offset - self.sampled),
            RowPlacementSource::Uniform { item_height, padded, padding_top, .. } =>
                padded.origin + crate::point(offset.x, Pixels::from(
                    item_height.to_f64() * row as f64 + offset.y.to_f64() + padding_top.to_f64()
                )),
        }
    }
}

pub(super) struct RowPlacementCandidate {
    key: u64,
    version: crate::StateVersion,
    pub(super) sample_read: StateRead,
    pub(super) sampled: Point<Pixels>,
    visible: Range<usize>,
    pub(super) owner: crate::EntityId,
    pub(super) mounted_source: usize,
    pub(super) stale_input: bool,
    pub(super) input_moves: SmallVec<[(Range<usize>, Point<Pixels>); 4]>,
    pub(super) scene_span: Range<usize>,
    pub(super) placements: Vec<(usize, ScrollPlacement)>,
    origins: Vec<(RowKey, Point<Pixels>)>,
    entity_damage: Vec<(usize, Bounds<crate::ScaledPixels>)>,
    proof: Rc<RowPlacementTopology>,
    cache_topology: bool,
    pub(super) damage: Bounds<crate::ScaledPixels>,
}

impl RowPlacementCandidate {
    pub(super) fn commit(self, frame: &mut super::Frame) {
        for (key, origin) in self.origins {
            frame.scroll_rows.rows.get_mut(&key).expect("validated row").move_origin(origin);
        }
        for (fragment, bounds) in self.entity_damage {
            frame.retained_scene_segments[fragment].bounds = bounds;
        }
        let binding = frame.scroll_rows.row_placements.get_mut(&self.key)
            .expect("validated row binding");
        binding.sampled = self.sampled;
        binding.source_read = Some(StateRead::new(&self.version));
        binding.visible = self.visible;
        if !self.cache_topology || binding.proof.as_ref().is_none_or(|proof|
            !Rc::ptr_eq(proof, &self.proof))
        {
            for &id in &self.proof.slots {
                let slot = frame.view_retention_records.position(id)
                    .expect("validated placement topology slot");
                if let Some(record) = frame.view_retention_records[slot].record.as_mut() {
                    record.splice_safe = false;
                }
            }
            binding.proof = self.cache_topology.then_some(self.proof);
        }
        frame.mounted_scroll_sources[self.mounted_source].acknowledge(&self.version);
    }
}

/// Difference of two contiguous visible ranges. Retained hidden rows are
/// not marker replacements; entering/leaving rows change visibility and
/// the intersection changes position. No per-row membership set needed.
#[derive(Debug, PartialEq, Eq)]
struct VisibleRangeDelta {
    kept: Range<usize>,
    entered: [Range<usize>; 2],
    exited: [Range<usize>; 2],
}

impl VisibleRangeDelta {
    fn between(old: &Range<usize>, new: &Range<usize>) -> Self {
        let start = old.start.max(new.start);
        let end = old.end.min(new.end);
        if start >= end {
            return Self { kept: start..start, entered: [new.clone(), 0..0], exited: [old.clone(), 0..0] };
        }
        Self {
            kept: start..end,
            entered: [new.start..start, end..new.end],
            exited: [old.start..start, end..old.end],
        }
    }

    fn changes_marker(&self, row: usize) -> bool {
        self.kept.contains(&row)
            || self.entered.iter().any(|range| range.contains(&row))
            || self.exited.iter().any(|range| range.contains(&row))
    }

    fn marker_count(&self) -> usize {
        self.kept.len() + self.entered.iter().map(Range::len).sum::<usize>()
            + self.exited.iter().map(Range::len).sum::<usize>()
    }
}

/// Adjacent records with the same translation share a single hitbox span
/// update. Reject overlap rather than translate a record twice.
fn append_row_input_move(
    moves: &mut SmallVec<[(Range<usize>, Point<Pixels>); 4]>,
    input: Range<usize>, delta: Point<Pixels>,
) -> Result<(), Outcome> {
    if let Some((previous, previous_delta)) = moves.last_mut() {
        if input.start < previous.end {
            return Err(Outcome::InputRecords);
        }
        if input.start == previous.end && delta == *previous_delta {
            previous.end = input.end;
            return Ok(());
        }
    }
    moves.push((input, delta));
    Ok(())
}

pub(super) fn experimental_row_boundary_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(test) || *ENABLED.get_or_init(|| std::env::var_os("GPUI_EXPERIMENTAL_ROW_BOUNDARY")
        .is_some_and(|value| value == "1"))
}

type RowKey = (u64, usize);

/// Exact captured row membership, compacted by logical list and contiguous
/// row index. Unlike a viewport range this excludes uncaptured rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowRun {
    list: u64,
    start: usize,
    end: usize,
}

/// Ordinary frames keep compact runs. Boundary-capable captures can
/// aggregate their already known phase coordinates while registering
/// rows, then publish relative coverage with the native membership.
#[derive(Default)]
struct RowRuns {
    runs: Vec<RowRun>,
    native: Option<Box<RowRunNode>>,
    // Only the admitted build path owns these entries. Each run and
    // its envelope are moved together; publication consumes this buffer
    // directly, without a second run directory or a zip allocation.
    registered: Vec<(RowRun, Option<RowCoverageSeed>)>,
    collect_coverage: bool,
    publish_coverage: bool,
    registration_invalid: bool,
}

const ROW_RUN_LEAF: usize = 8;
// A large list gets its own leaf instead of making unrelated nearby
// lists pay its row-by-row fallback cost.
const ROW_RUN_LEAF_ROWS: usize = 64;

struct RowRunNode {
    len: usize,
    coverage: RefCell<Option<Rc<RowBoundaryCoverage>>>,
    kind: RowRunKind,
}

enum RowRunKind {
    Single(RowRun),
    Leaf(Box<[RowRun]>),
    Branch(Box<[RowRunNode; 2]>),
}

impl RowRunNode {
    fn build(runs: &[RowRun]) -> Self {
        let len = runs.len();
        debug_assert!(len != 0);
        let bounded = len <= ROW_RUN_LEAF && runs.iter().fold(0usize, |total, run|
            total.saturating_add(run.end - run.start)) <= ROW_RUN_LEAF_ROWS;
        let kind = if len == 1 {
            RowRunKind::Single(runs[0])
        } else if bounded {
            RowRunKind::Leaf(runs.into())
        } else {
            let (left, right) = runs.split_at(len / 2);
            RowRunKind::Branch(Box::new([Self::build(left), Self::build(right)]))
        };
        Self { len, coverage: RefCell::default(), kind }
    }

    /// Consume registered envelopes, not RowRecord payloads. Every
    /// certified child contributes its bounds directly to its parent.
    fn build_registered(frame: &super::Frame, text: TextAccessContext<'_>,
        entries: &mut [(RowRun, Option<RowCoverageSeed>)],
    ) -> (Self, Option<RowCoverageSeed>) {
        let len = entries.len();
        debug_assert!(len != 0);
        let bounded = len <= ROW_RUN_LEAF && entries.iter().fold(0usize, |total, (run, _)|
            total.saturating_add(run.end - run.start)) <= ROW_RUN_LEAF_ROWS;
        let (kind, seed) = if len == 1 || bounded {
            let kind = if len == 1 {
                RowRunKind::Single(entries[0].0)
            } else {
                RowRunKind::Leaf(entries.iter().map(|(run, _)| *run).collect())
            };
            let mut seeds = entries.iter_mut().map(|(_, seed)| seed.take());
            let mut merged = seeds.next().flatten();
            for seed in seeds {
                merged = RowCoverageSeed::combine(merged, seed);
            }
            (kind, merged)
        } else {
            let (left, right) = entries.split_at_mut(len / 2);
            let (left, a) = Self::build_registered(frame, text, left);
            let (right, b) = Self::build_registered(frame, text, right);
            (RowRunKind::Branch(Box::new([left, right])), RowCoverageSeed::combine(a, b))
        };
        let coverage = seed.as_ref().and_then(|seed| seed.capture(frame, text)).map(Rc::new);
        // A failed child certificate must not be hidden by a larger
        // envelope, even if that envelope's endpoints are resolvable.
        let seed = coverage.as_ref().and(seed);
        (Self { len, coverage: RefCell::new(coverage), kind }, seed)
    }

    fn get(&self, index: usize) -> Option<&RowRun> {
        if index >= self.len { return None; }
        match &self.kind {
            RowRunKind::Single(run) => Some(run),
            RowRunKind::Leaf(runs) => runs.get(index),
            RowRunKind::Branch(children) => {
                let left = &children[0];
                if index < left.len { left.get(index) }
                else { children[1].get(index - left.len) }
            }
        }
    }

    fn replace(&mut self, index: usize, list: u64, captured: Range<usize>) {
        *self.coverage.get_mut() = None;
        match &mut self.kind {
            RowRunKind::Single(run) => {
                debug_assert_eq!(index, 0);
                debug_assert_eq!(run.list, list);
                run.start = captured.start;
                run.end = captured.end;
            }
            RowRunKind::Leaf(runs) => {
                let run = &mut runs[index];
                debug_assert_eq!(run.list, list);
                run.start = captured.start;
                run.end = captured.end;
            }
            RowRunKind::Branch(children) => {
                let left = children[0].len;
                if index < left { children[0].replace(index, list, captured); }
                else { children[1].replace(index - left, list, captured); }
            }
        }
    }

    fn certificate(&self, frame: &super::Frame, text: TextAccessContext<'_>) -> Option<Rc<RowBoundaryCoverage>> {
        if let Some(proof) = self.coverage.borrow().as_ref() { return Some(proof.clone()); }
        let proof = match &self.kind {
            RowRunKind::Single(run) => RowBoundaryCoverage::capture_runs(frame, std::slice::from_ref(run), text)?,
            RowRunKind::Leaf(runs) => RowBoundaryCoverage::capture_runs(frame, runs, text)?,
            RowRunKind::Branch(children) => {
                let left = children[0].certificate(frame, text)?;
                let right = children[1].certificate(frame, text)?;
                RowBoundaryCoverage::merge(frame, &left, &right, text)?
            }
        };
        let proof = Rc::new(proof);
        *self.coverage.borrow_mut() = Some(proof.clone());
        Some(proof)
    }

    /// Discover topology dependencies without revoking phase coverage.
    /// A failed topology envelope is not a changed phase record.
    fn visit_topology(
        &self, skip: &mut impl FnMut(&Self) -> bool,
        visit: &mut impl FnMut(RowRun) -> Option<()>,
    ) -> Option<()> {
        if skip(self) { return Some(()); }
        match &self.kind {
            RowRunKind::Single(run) => visit(*run)?,
            RowRunKind::Leaf(runs) => {
                for &run in runs.iter() { visit(run)?; }
            }
            RowRunKind::Branch(children) => {
                children[0].visit_topology(skip, visit)?;
                children[1].visit_topology(skip, visit)?;
            }
        }
        Some(())
    }

    /// Skip an entire native owner when its closed relative envelope
    /// survives. Changed membership slots are excluded before checking
    /// the certificate, not discovered by scanning sibling list IDs.
    fn visit_unpreserved(
        &self, base: usize, changed: &[usize],
        certify: &mut impl FnMut(&Self) -> bool,
        visit: &mut impl FnMut(RowRun) -> Option<()>,
    ) -> Option<()> {
        let end = base + self.len;
        let first = changed.partition_point(|slot| *slot < base);
        let affected = changed.get(first).is_some_and(|slot| *slot < end);
        if !affected && certify(self) { return Some(()); }
        // Any descendant recapture or membership change revokes the
        // enclosing aggregate. Unvisited child proofs stay resident.
        *self.coverage.borrow_mut() = None;
        match &self.kind {
            RowRunKind::Branch(children) => {
                children[0].visit_unpreserved(base, changed, certify, visit)?;
                children[1].visit_unpreserved(base + children[0].len, changed, certify, visit)?;
            }
            RowRunKind::Single(run) => {
                if changed.binary_search(&base).is_err() { visit(*run)?; }
            }
            RowRunKind::Leaf(runs) => {
                for (offset, run) in runs.iter().copied().enumerate() {
                    if changed.binary_search(&(base + offset)).is_err() { visit(run)?; }
                }
            }
        }
        Some(())
    }
}

impl RowRuns {
    fn len(&self) -> usize {
        self.native.as_ref().map_or_else(
            || self.runs.len() + self.registered.len(), |root| root.len,
        )
    }

    fn get(&self, index: usize) -> Option<&RowRun> {
        if let Some(root) = &self.native {
            root.get(index)
        } else if !self.registered.is_empty() {
            self.registered.get(index).map(|(run, _)| run)
        } else {
            self.runs.get(index)
        }
    }

    fn iter(&self) -> impl Iterator<Item = &RowRun> {
        let mut stack = SmallVec::<[&RowRunNode; 16]>::new();
        if let Some(root) = self.native.as_deref() { stack.push(root); }
        let mut registered = self.registered.iter();
        let mut leaf = self.runs.iter();
        std::iter::from_fn(move || loop {
            if let Some((run, _)) = registered.next() { return Some(run); }
            if let Some(run) = leaf.next() { return Some(run); }
            match &stack.pop()?.kind {
                RowRunKind::Single(run) => return Some(run),
                RowRunKind::Leaf(runs) => leaf = runs.iter(),
                RowRunKind::Branch(children) => {
                    stack.push(&children[1]);
                    stack.push(&children[0]);
                }
            }
        })
    }

    fn prepare_native(&mut self) {
        debug_assert!(self.registered.is_empty());
        if self.native.is_none() && !self.runs.is_empty() {
            let runs = std::mem::take(&mut self.runs);
            self.native = Some(Box::new(RowRunNode::build(&runs)));
        }
    }

    fn clear(&mut self) {
        self.native = None;
        self.runs.clear();
        self.registered = Vec::new();
        self.collect_coverage = false;
        self.publish_coverage = false;
        self.registration_invalid = false;
    }

    fn discard_registration(&mut self) {
        if self.registered.is_empty() { return; }
        debug_assert!(self.runs.is_empty());
        self.runs = std::mem::take(&mut self.registered)
            .into_iter().map(|(run, _)| run).collect();
    }

    fn invalidate_registration(&mut self) {
        if !self.registered.is_empty() {
            self.discard_registration();
            self.registration_invalid = true;
        }
    }

    fn record_registered(&mut self, (list, row): RowKey, seed: Option<RowCoverageSeed>) {
        debug_assert!(self.native.is_none());
        if self.registration_invalid || (seed.is_none() && self.registered.is_empty()) {
            self.record((list, row));
            return;
        }
        if self.registered.is_empty() {
            // The prefix may predate admission. Its coordinates are not
            // known, so keep its membership but never certify that prefix.
            self.registered = std::mem::take(&mut self.runs)
                .into_iter().map(|run| (run, None)).collect();
        }
        if let Some((last, previous)) = self.registered.last_mut()
            && last.list == list && last.end == row
        {
            last.end += 1;
            *previous = RowCoverageSeed::combine(previous.take(), seed);
            return;
        }
        self.registered.push((RowRun { list, start: row, end: row + 1 }, seed));
    }

    /// Called before the ordinary Frame is published, with the same
    /// sealed native streams and committed text generation the boundary
    /// will use. Unqualified frames keep their original flat storage.
    fn publish_registered(&mut self, frame: &super::Frame, text: TextAccessContext<'_>) {
        if !self.publish_coverage || self.registration_invalid {
            self.discard_registration();
            return;
        }
        let mut entries = std::mem::take(&mut self.registered);
        if entries.is_empty() { return; }
        debug_assert!(self.runs.is_empty());
        if !entries.windows(2).all(|pair|
            (pair[0].0.list, pair[0].0.start) <= (pair[1].0.list, pair[1].0.start))
        {
            entries.sort_unstable_by_key(|(run, _)| (run.list, run.start));
        }
        let mut written = 0;
        for index in 0..entries.len() {
            let run = entries[index].0;
            let seed = entries[index].1.take();
            if written != 0 {
                let (last, previous) = &mut entries[written - 1];
                if last.list == run.list && run.start <= last.end {
                    // Duplicate/overwritten rows are not a unique
                    // registration. Keep membership but use the normal
                    // native proof path for that coalesced run.
                    *previous = if run.start == last.end {
                        RowCoverageSeed::combine(previous.take(), seed)
                    } else { None };
                    last.end = last.end.max(run.end);
                    continue;
                }
            }
            entries[written] = (run, seed);
            written += 1;
        }
        entries.truncate(written);
        let (root, _) = RowRunNode::build_registered(frame, text, &mut entries);
        self.native = Some(Box::new(root));
    }

    fn replace(&mut self, index: usize, list: u64, captured: Range<usize>) {
        debug_assert!(self.registered.is_empty());
        if let Some(root) = &mut self.native {
            root.replace(index, list, captured);
        } else {
            let run = &mut self.runs[index];
            debug_assert_eq!(run.list, list);
            run.start = captured.start;
            run.end = captured.end;
        }
    }

    fn visit_unpreserved(
        &self, changed: &[usize], mut certify: impl FnMut(&RowRunNode) -> bool,
        mut visit: impl FnMut(RowRun) -> Option<()>,
    ) -> Option<()> {
        if let Some(root) = &self.native {
            root.visit_unpreserved(0, changed, &mut certify, &mut visit)
        } else {
            for (slot, run) in self.iter().copied().enumerate() {
                if changed.binary_search(&slot).is_err() { visit(run)?; }
            }
            Some(())
        }
    }

    fn visit_topology(&self, mut skip: impl FnMut(&RowRunNode) -> bool,
        mut visit: impl FnMut(RowRun) -> Option<()>) -> Option<()> {
        if let Some(root) = &self.native {
            root.visit_topology(&mut skip, &mut visit)
        } else {
            for &run in self.iter() { visit(run)?; }
            Some(())
        }
    }

    fn record(&mut self, (list, row): RowKey) {
        debug_assert!(self.native.is_none() && self.registered.is_empty());
        if let Some(last) = self.runs.last_mut()
            && last.list == list
            && last.end == row
        {
            last.end += 1;
            return;
        }
        self.runs.push(RowRun { list, start: row, end: row + 1 });
    }

    fn normalize(&mut self) {
        if self.native.is_some() { return; }
        debug_assert!(self.registered.is_empty(), "publish membership registrations before normalization");
        if !self.runs.windows(2).all(|pair| {
            pair[0].list < pair[1].list
                || (pair[0].list == pair[1].list && pair[0].end < pair[1].start)
        }) {
            // Paint order need not be the order of list identities. Sort
            // runs, not individual rows, and coalesce any repeated ranges.
            self.runs.sort_unstable_by_key(|run| (run.list, run.start));
            let mut written = 0;
            for index in 0..self.runs.len() {
                let run = self.runs[index];
                if written != 0 {
                    let last = &mut self.runs[written - 1];
                    if last.list == run.list && run.start <= last.end {
                        last.end = last.end.max(run.end);
                        continue;
                    }
                }
                self.runs[written] = run;
                written += 1;
            }
            self.runs.truncate(written);
        }
    }

    /// An independently materialized domain owns one complete normalized
    /// run. Do not overwrite membership belonging to another list.
    fn single_run(&self, list: u64) -> Option<(usize, RowRun)> {
        let index = if self.native.is_some() || !self.registered.is_empty() {
            let mut low = 0;
            let mut high = self.len();
            while low < high {
                let mid = low + (high - low) / 2;
                if self.get(mid)?.list < list { low = mid + 1; } else { high = mid; }
            }
            low
        } else {
            self.runs.partition_point(|run| run.list < list)
        };
        let run = *self.get(index)?;
        if run.list != list || self.get(index + 1).is_some_and(|next| next.list == list) {
            return None;
        }
        Some((index, run))
    }

    /// Old minus new, expressed as ranges. Never enumerate kept row keys.
    fn visit_retired(&self, next: &Self, mut visit: impl FnMut(RowRun)) {
        let mut next = next.iter().peekable();
        for old in self.iter() {
            let mut start = old.start;
            while let Some(kept) = next.peek().copied() {
                if kept.list < old.list || (kept.list == old.list && kept.end <= start) {
                    next.next();
                    continue;
                }
                if kept.list != old.list || kept.start >= old.end {
                    break;
                }
                if start < kept.start {
                    visit(RowRun { list: old.list, start, end: kept.start });
                }
                start = start.max(kept.end);
                if start >= old.end {
                    // This kept interval may also overlap the next old run.
                    break;
                }
                next.next();
            }
            if start < old.end {
                visit(RowRun { list: old.list, start, end: old.end });
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RowDependencyKey {
    Entity(crate::EntityId),
    Global(TypeId, Option<bool>),
    State(usize),
}

// A typical dependency is read by only one or two rows. High fan-out
// dependencies (notably UniformList batches) need constant expected-time
// retirement rather than repeated linear scans of a large reader list.
enum RowReaders {
    Small(SmallVec<[RowKey; 2]>),
    Many(FxHashSet<RowKey>),
}

impl Default for RowReaders {
    fn default() -> Self { Self::Small(SmallVec::new()) }
}

impl RowReaders {
    const PROMOTE_AT: usize = 8;
    const DEMOTE_AT: usize = 2;

    fn insert(&mut self, row: RowKey) {
        match self {
            Self::Small(rows) => {
                if rows.contains(&row) { return; }
                if rows.len() == Self::PROMOTE_AT {
                    let mut many = FxHashSet::default();
                    many.extend(rows.iter().copied());
                    many.insert(row);
                    *self = Self::Many(many);
                } else {
                    rows.push(row);
                }
            }
            Self::Many(rows) => { rows.insert(row); }
        }
    }

    fn remove(&mut self, row: RowKey) {
        match self {
            Self::Small(rows) => {
                if let Some(index) = rows.iter().position(|&reader| reader == row) {
                    rows.swap_remove(index);
                }
            }
            Self::Many(rows) => {
                rows.remove(&row);
                if rows.len() <= Self::DEMOTE_AT {
                    *self = Self::Small(rows.iter().copied().collect());
                } else if rows.capacity() > rows.len().saturating_mul(4) {
                    rows.shrink_to(rows.len().saturating_mul(2));
                }
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Small(rows) => rows.is_empty(),
            Self::Many(rows) => rows.is_empty(),
        }
    }

    fn visit(&self, mut visit: impl FnMut(RowKey)) {
        match self {
            Self::Small(rows) => rows.iter().copied().for_each(&mut visit),
            Self::Many(rows) => rows.iter().copied().for_each(&mut visit),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Small(rows) => rows.len(),
            Self::Many(rows) => rows.len(),
        }
    }
}

/// Index only the immutable, committed row snapshots. The original
/// dependency slices remain authoritative and shared with owner recording.
#[derive(Default)]
struct RowNotificationRouting {
    edges: FxHashMap<RowDependencyKey, RowReaders>,
    dirty: FxHashSet<RowKey>,
    cursor: Option<u64>,
    overflow: bool,
    state_cursor: Option<StateMutationCursor>,
    state_generation: Option<u64>,
    state_dirty: FxHashSet<RowKey>,
}

impl RowNotificationRouting {
    const MIN_ROWS: usize = 16;

    fn has_reads(reads: &RenderDependencies) -> bool {
        !reads.entities.is_empty() || !reads.globals.is_empty()
    }

    fn insert(&mut self, key: RowDependencyKey, row: RowKey) {
        self.edges.entry(key).or_default().insert(row);
    }

    fn remove(&mut self, key: RowDependencyKey, row: RowKey) {
        if let Some(rows) = self.edges.get_mut(&key) {
            rows.remove(row);
            if rows.is_empty() {
                self.edges.remove(&key);
            }
        }
    }

    // Both entity and global snapshots are sorted and unique. Do not
    // touch the shared reverse edges when only a subset of reads changes.
    fn update_keys<T: Copy + Ord>(
        &mut self, row: RowKey, old: &[T], new: &[T],
        key: impl Fn(T) -> RowDependencyKey,
    ) {
        if std::ptr::eq(old, new) {
            return;
        }
        let (mut i, mut j) = (0, 0);
        while i < old.len() && j < new.len() {
            match old[i].cmp(&new[j]) {
                std::cmp::Ordering::Less => { self.remove(key(old[i]), row); i += 1; }
                std::cmp::Ordering::Greater => { self.insert(key(new[j]), row); j += 1; }
                std::cmp::Ordering::Equal => { i += 1; j += 1; }
            }
        }
        for &value in &old[i..] { self.remove(key(value), row); }
        for &value in &new[j..] { self.insert(key(value), row); }
    }

    fn update(&mut self, row: RowKey, old: Option<&RenderDependencies>, new: Option<&RenderDependencies>) {
        if !matches!((old, new), (Some(a), Some(b)) if a.same_routes(b)) {
            self.update_keys(row,
            old.map_or(&[][..], |reads| reads.entities.as_ref()),
            new.map_or(&[][..], |reads| reads.entities.as_ref()),
            RowDependencyKey::Entity);
        self.update_keys(row,
            old.map_or(&[][..], |reads| reads.globals.as_ref()),
            new.map_or(&[][..], |reads| reads.globals.as_ref()),
            |(global, exists)| RowDependencyKey::Global(global, exists));
        }
        let old_states = old.map_or(&[][..], |reads| reads.states.as_ref());
        let new_states = new.map_or(&[][..], |reads| reads.states.as_ref());
        // State reads preserve first-observation order, not identity order.
        // Equal identity sequences require no edge changes, even if versions
        // changed. For reordered or changed sets, sort only identity scratch.
        if !std::ptr::eq(old_states, new_states)
            && !(old_states.len() == new_states.len()
                && old_states.iter().zip(new_states).all(|(a, b)| a.id() == b.id()))
        {
            let mut before: SmallVec<[usize; 8]> = old_states.iter().map(StateRead::id).collect();
            let mut after: SmallVec<[usize; 8]> = new_states.iter().map(StateRead::id).collect();
            before.sort_unstable();
            after.sort_unstable();
            before.dedup();
            after.dedup();
            self.update_keys(row, &before, &after, RowDependencyKey::State);
        }
    }

    /// The reverse index spans the whole Window, but a scoped dependency
    /// snapshot may only be protected by readers belonging to that owner.
    /// The caller counts departing edges from that owner's actual rows.
    fn boundary_retirement_reads(
        &self, retired: &FxHashMap<RowDependencyKey, usize>,
        mut belongs_to_owner: impl FnMut(RowKey) -> Option<bool>,
    ) -> Option<(RenderDependencies, RenderDependencies)> {
        let mut retired_entities = Vec::new();
        let mut retired_globals = Vec::new();
        let mut kept_entities = Vec::new();
        let mut kept_globals = Vec::new();
        for (&key, &count) in retired {
            let readers = self.edges.get(&key)?;
            let total = readers.len();
            if count == 0 || count > total { return None; }
            // If every reader departs, no surviving reader can protect
            // this edge. Otherwise inspect only this affected reverse
            // chain, not unrelated rows or dependency snapshots.
            let mut surviving = false;
            if count != total {
                let mut scoped = 0usize;
                let mut valid = true;
                readers.visit(|row| {
                    if !valid || scoped > count { return; }
                    match belongs_to_owner(row) {
                        Some(true) => scoped += 1,
                        Some(false) => {}
                        None => valid = false,
                    }
                });
                if !valid || scoped < count { return None; }
                surviving = scoped > count;
            }
            match key {
                RowDependencyKey::Entity(entity) => {
                    retired_entities.push(entity);
                    if surviving { kept_entities.push(entity); }
                }
                RowDependencyKey::Global(global, exists) => {
                    retired_globals.push((global, exists));
                    if surviving { kept_globals.push((global, exists)); }
                }
                RowDependencyKey::State(_) => return None,
            }
        }
        // Build each unique dependency snapshot once, rather than merge
        // progressively larger immutable slices for every departing row.
        retired_entities.sort_unstable();
        retired_globals.sort_unstable();
        kept_entities.sort_unstable();
        kept_globals.sort_unstable();
        Some((
            RenderDependencies {
                entities: retired_entities.into(), globals: retired_globals.into(),
                ..Default::default()
            },
            RenderDependencies {
                entities: kept_entities.into(), globals: kept_globals.into(),
                ..Default::default()
            },
        ))
    }

    fn mark_state(&mut self, identity: usize) {
        if let Some(readers) = self.edges.get(&RowDependencyKey::State(identity)) {
            let dirty = &mut self.state_dirty;
            readers.visit(|row| { dirty.insert(row); });
        }
    }

    fn refresh_state_proof(&mut self, rows: &FxHashMap<RowKey, RowRecord>, generation: u64) {
        self.state_dirty.clear();
        for (&key, row) in rows {
            if !row.prepaint.validation.unchanged(&row.prepaint.reads.states) {
                self.state_dirty.insert(key);
            }
        }
        self.state_cursor = Some(StateMutationCursor::current());
        self.state_generation = Some(generation);
    }

    fn state_unchanged(
        &mut self, rows: &FxHashMap<RowKey, RowRecord>, key: RowKey,
        row: &RowRecord, invalidator: &WindowInvalidator,
    ) -> bool {
        if row.prepaint.reads.states.is_empty() {
            return true;
        }
        if rows.len() < Self::MIN_ROWS {
            return row.prepaint.validation.unchanged(&row.prepaint.reads.states);
        }
        if self.cursor.is_none() {
            self.build(rows, invalidator.row_notification_epoch());
        }
        let generation = crate::state_generation();
        if self.state_generation != Some(generation) {
            let next = self.state_cursor.and_then(|cursor| {
                cursor.visit_since((rows.len() / 2).max(16), |identity| self.mark_state(identity))
            });
            if let Some(next) = next {
                self.state_cursor = Some(next);
                self.state_generation = Some(generation);
            } else {
                // Initial observation, overflow or dense mutation: certify
                // every row before advancing the shared state cursor.
                self.refresh_state_proof(rows, generation);
            }
        }
        if !self.state_dirty.contains(&key) {
            return true;
        }
        // A mutation may predate a newly captured snapshot, or match an
        // identity whose version was already observed. Verify only hits.
        if row.prepaint.validation.unchanged(&row.prepaint.reads.states) {
            self.state_dirty.remove(&key);
            true
        } else {
            false
        }
    }

    fn route(
        &mut self, event: RowNotification, sequence: u64, now: u64,
        epoch_of: impl Fn(RowKey) -> Option<u64>,
    ) {
        let edges = &self.edges;
        let dirty = &mut self.dirty;
        let mut mark = |key| {
            if let Some(rows) = edges.get(&key) {
                rows.visit(|row| {
                    // A row captured after this notification already
                    // observed the new value. Compare relative ages to
                    // preserve ordering across sequence wraparound.
                    if epoch_of(row).is_some_and(|epoch|
                        now.wrapping_sub(epoch) > now.wrapping_sub(sequence))
                    {
                        dirty.insert(row);
                    }
                });
            }
        };
        match event {
            RowNotification::Entity(entity) => mark(RowDependencyKey::Entity(entity)),
            RowNotification::Global(global, exists) => {
                mark(RowDependencyKey::Global(global, None));
                mark(RowDependencyKey::Global(global, Some(!exists)));
            }
        }
    }

    fn reset_cursor(&mut self, oldest: u64) {
        self.cursor = Some(oldest);
        self.dirty.clear();
        self.overflow = false;
    }

    // A structural boundary changes only entering and retired snapshots.
    // Existing dirty rows and the consumed notification cursor remain
    // authoritative unless an entering snapshot predates that cursor.
    fn finish_boundary_notifications(
        &mut self, now: u64, previous_oldest: Option<u64>, oldest_entered: Option<u64>,
        exact_oldest: impl FnOnce() -> u64,
    ) -> Option<u64> {
        if let Some(cursor) = self.cursor {
            if self.overflow || oldest_entered.is_some_and(|epoch|
                now.wrapping_sub(epoch) > now.wrapping_sub(cursor))
            {
                let oldest = exact_oldest();
                self.reset_cursor(oldest);
                return Some(oldest);
            }
        }
        // Keep a conservative lower bound when its original reader retires.
        // A full rebuild or overflow recovery recomputes the exact oldest
        // snapshot; the normal boundary never walks stable rows for it.
        previous_oldest.into_iter().chain(oldest_entered)
            .max_by_key(|epoch| now.wrapping_sub(*epoch))
    }

    fn oldest_epoch(rows: &FxHashMap<RowKey, RowRecord>, now: u64) -> u64 {
        rows.values().filter(|row| Self::has_reads(&row.prepaint.reads))
            .map(|row| row.notification_epoch)
            .max_by_key(|epoch| now.wrapping_sub(*epoch))
            .unwrap_or(now)
    }

    fn build(&mut self, rows: &FxHashMap<RowKey, RowRecord>, now: u64) {
        self.edges.clear();
        self.state_cursor = None;
        self.state_generation = None;
        self.state_dirty.clear();
        for (&key, row) in rows {
            self.update(key, None, Some(&row.prepaint.reads));
        }
        self.reset_cursor(Self::oldest_epoch(rows, now));
    }

    fn unchanged(
        &mut self, rows: &FxHashMap<RowKey, RowRecord>, key: RowKey,
        row: &RowRecord, invalidator: &WindowInvalidator,
    ) -> bool {
        let now = invalidator.row_notification_epoch();
        if row.notification_epoch == now || !Self::has_reads(&row.prepaint.reads) {
            return true;
        }
        if rows.len() < Self::MIN_ROWS {
            return invalidator.row_dependencies_unchanged(row.notification_epoch, &row.prepaint.reads);
        }
        if self.cursor.is_none() {
            self.build(rows, now);
        }
        if !self.overflow {
            let since = self.cursor.expect("committed row notification cursor");
            if since != now {
                let next = invalidator.visit_row_notifications(since, |sequence, event| {
                    self.route(event, sequence, now, |key| rows.get(&key).map(|row| row.notification_epoch));
                });
                if let Some(next) = next {
                    self.cursor = Some(next);
                } else {
                    self.overflow = true;
                }
            }
        }
        if self.overflow {
            // A lagging frame cannot prove coverage from the shared cursor.
            // Rows with newer snapshots may still prove their own history.
            return invalidator.row_dependencies_unchanged(row.notification_epoch, &row.prepaint.reads);
        }
        !self.dirty.contains(&key)
    }

    fn reconcile(
        &mut self, old: &FxHashMap<RowKey, RowRecord>,
        new: &FxHashMap<RowKey, RowRecord>, old_runs: &RowRuns, new_runs: &RowRuns,
        changed: &[RowKey], oldest: u64,
    ) {
        old_runs.visit_retired(new_runs, |run| {
            for index in run.start..run.end {
                let key = (run.list, index);
                let row = &old[&key];
                self.update(key, Some(&row.prepaint.reads), None);
                self.state_dirty.remove(&key);
            }
        });
        // The candidate records actual dependency changes as rows are
        // published. Kept runs never need per-row retirement lookups.
        for &key in changed {
            let Some(row) = new.get(&key) else { continue; };
            let previous = old.get(&key);
            self.update(key, previous.map(|row| &row.prepaint.reads), Some(&row.prepaint.reads));
            if self.state_cursor.is_some()
                && !previous.is_some_and(|old| Rc::ptr_eq(&old.prepaint.reads.states, &row.prepaint.reads.states))
            {
                self.state_dirty.remove(&key);
                if !row.prepaint.validation.unchanged(&row.prepaint.reads.states) {
                    self.state_dirty.insert(key);
                }
            }
        }
        self.reset_cursor(oldest);
        let target = self.edges.len().max(Self::MIN_ROWS);
        if self.edges.capacity() > target.saturating_mul(4) {
            self.edges.shrink_to(target);
        }
        let row_target = new.len().max(Self::MIN_ROWS);
        if self.dirty.capacity() > row_target.saturating_mul(4) {
            self.dirty.shrink_to(row_target);
        }
        if self.state_dirty.capacity() > row_target.saturating_mul(4) {
            self.state_dirty.shrink_to(row_target);
        }
    }
}

#[derive(Default)]
pub(super) struct ScrollRows {
    rows: FxHashMap<RowKey, RowRecord>,
    notification_routing: RefCell<RowNotificationRouting>,
    changed_rows: Vec<RowKey>,
    membership: RowRuns,
    row_placements: FxHashMap<u64, RowPlacementBinding>,
    oldest_notification_epoch: Option<u64>,
    measurements: FxHashMap<GlobalElementId, (u64, Rc<RowMeasurement>)>,
    pub(super) enabled: bool,
    blocked: bool,
}

impl ScrollRows {
    fn placement_bindings<'a>(
        &'a self, exact: bool, sources: impl Iterator<Item = &'a MountedScrollSource> + 'a,
    ) -> impl Iterator<Item = (u64, &'a RowPlacementBinding)> + 'a {
        (!exact).then_some(&self.row_placements).into_iter()
            .flat_map(|bindings| bindings.iter().map(|(&key, binding)| (key, binding)))
            .chain(sources.filter_map(move |source| {
                if !exact { return None; }
                let MountedScrollBinding::Row(key) = source.binding()? else { return None; };
                Some((key, self.row_placements.get(&key)?))
            }))
    }

    #[cfg(test)]
    pub(super) fn retained_uniform_builder_count(&self) -> usize {
        self.row_placements.values().filter(|binding| binding.builder.is_some()).count()
    }

    #[cfg(test)]
    pub(super) fn uniform_boundary_runs(&self) -> Option<(Range<usize>, Range<usize>, Vec<usize>, Vec<usize>)> {
        let mut candidates = self.row_placements.values().filter_map(RowPlacementBinding::boundary_membership);
        let boundary = candidates.next()?;
        if candidates.next().is_some() { return None; }
        Some((boundary.visible, boundary.captured,
            boundary.delta.entered.into_iter().flatten().collect(),
            boundary.delta.exited.into_iter().flatten().collect()))
    }

    #[cfg(test)]
    pub(super) fn uniform_boundary_entered_counts(&self) -> Vec<usize> {
        self.row_placements.values().filter_map(RowPlacementBinding::boundary_membership)
            .map(|boundary| boundary.delta.entered.iter().map(Range::len).sum())
            .collect()
    }

    pub(super) fn collect_atlas_tile_ids_into(&self, live: &mut collections::FxHashSet<(crate::AtlasTextureId, u32)>) {
        for row in self.rows.values() {
            row.content.collect_atlas_tile_ids_into(live);
        }
    }

    pub(super) fn invalidate_membership_registration(&mut self) {
        self.membership.invalidate_registration();
    }

    pub(super) fn clear(&mut self) {
        self.rows.clear();
        *self.notification_routing.get_mut() = Default::default();
        self.changed_rows.clear();
        self.membership.clear();
        self.row_placements.clear();
        self.oldest_notification_epoch = None;
        self.measurements.clear();
        self.enabled = false;
        self.blocked = false;
    }

    /// Transfer an already-built index only after successful publication.
    /// Candidate frames cannot mutate the previous frame's reverse edges.
    pub(super) fn inherit_notification_routing(&mut self, previous: &mut Self, now: u64) {
        // Normalize even when the index is not yet allocated: the committed
        // frame may lazily build it at the next notification.
        self.membership.normalize();
        // Small frames may now lazily build an index for boundary
        // retirement, but ordinary capture only records changed_rows when
        // the previous frame meets MIN_ROWS. Do not inherit an incomplete
        // change log across that threshold.
        if self.rows.len() < RowNotificationRouting::MIN_ROWS
            || previous.rows.len() < RowNotificationRouting::MIN_ROWS
        {
            return;
        }
        let mut routing = std::mem::take(previous.notification_routing.get_mut());
        if routing.cursor.is_some() {
            routing.reconcile(&previous.rows, &self.rows, &previous.membership,
                &self.membership, &self.changed_rows, self.oldest_notification_epoch.unwrap_or(now));
            *self.notification_routing.get_mut() = routing;
        }
    }

    pub(super) fn trim_for_reuse(&mut self, current: &Self) {
        let target = current.rows.len().max(32);
        if self.rows.capacity() > target.saturating_mul(4) {
            self.rows.shrink_to(target);
        }
        if self.changed_rows.capacity() > target.saturating_mul(4) {
            self.changed_rows.shrink_to(target);
        }
        let run_target = current.membership.len().max(4);
        if self.membership.runs.capacity() > run_target.saturating_mul(4) {
            self.membership.runs.shrink_to(run_target);
        }
        let binding_target = current.row_placements.len().max(4);
        if self.row_placements.capacity() > binding_target.saturating_mul(4) {
            self.row_placements.shrink_to(binding_target);
        }
        let target = current.measurements.len().max(4);
        if self.measurements.capacity() > target * 4 {
            self.measurements.shrink_to(target);
        }
    }
}

pub(crate) type RowRevision = Rc<dyn Fn(usize) -> u64>;
/// Independent row factory, shared with its committed placement binding.
pub(crate) type UniformRowRenderer = Rc<dyn Fn(usize, &mut Window, &mut App) -> AnyElement>;

#[derive(PartialEq)]
struct ListContext {
    owner: crate::EntityId,
    versioned: bool,
    identity: RowListIdentity,
    item_count: usize,
    available_space: Size<AvailableSpace>,
    inherited: RetainedPaintContext,
}

#[derive(PartialEq)]
pub(crate) enum RowListIdentity {
    Uniform(GlobalElementId, Size<Pixels>),
    Variable(StateRead),
}

pub(crate) struct RowPlan {
    key: u64,
    revision: u64,
    notification_epoch: u64,
    placement_only: bool,
    allow_reuse: bool,
    row_placement: Option<RowPlacementBinding>,
    buffered_visible: Option<Range<usize>>,
    row_revision: Option<RowRevision>,
    context: Rc<ListContext>,
    // Rows captured by one plan share exactly one immutable context.
    // Compare its inherited style and list identity once per source group.
    previous_context: RefCell<Option<(Rc<ListContext>, bool)>>,
    hover_held: bool,
    // Both list implementations prepaint and paint rows in the same order.
    // The transient records therefore need no per-frame hash table.
    prepainted: VecDeque<(usize, RowPrepaint)>,
    replay_paint: VecDeque<(usize, Range<PaintIndex>)>,
}

/// Resolved coordinates in the committed frame, consumed within one draw.
pub(crate) struct RowReplay {
    prepaint: Range<PrepaintStateIndex>,
    paint: Range<PaintIndex>,
}

pub(crate) struct UniformRowPlacement<'a> {
    pub offset: &'a Rc<ScrollOffset>,
    pub sampled: Point<Pixels>,
    pub item_height: Pixels,
    pub padded: Bounds<Pixels>,
    pub padding_top: Pixels,
    pub min_y: Pixels,
    pub fixed_height: bool,
}

impl RowPlan {
    pub(crate) fn buffer_rows(&mut self, visible: Range<usize>) {
        self.buffered_visible = Some(visible);
    }

    fn paint_target(&self, row: usize) -> ScrollPaintTarget {
        self.buffered_visible.as_ref()
            .map_or(ScrollPaintTarget::Row, |visible| ScrollPaintTarget::BufferedRow {
                visible: visible.contains(&row),
            })
    }

    pub(crate) fn bind_variable_placement(
        &mut self, proof: crate::ListPlacementProof, captured: Range<usize>,
    ) {
        if self.row_revision.is_none() && let Some((sampled, version, visible)) = proof.sample() {
            self.row_placement = Some(RowPlacementBinding {
                owner: self.context.owner, revision: self.revision,
                buffered: proof.buffered(),
                source: RowPlacementSource::Variable(proof), sampled, visible, captured,
                source_read: Some(StateRead::new(&version)),
                row_revision: None, proof: None, builder: None,
            });
        }
    }

    pub(crate) fn row_revision(&self, row: usize) -> u64 {
        self.row_revision.as_ref().map_or(0, |revision| revision(row))
    }

    pub(crate) fn has_row_revisions(&self) -> bool {
        self.row_revision.is_some()
    }

    fn matches_context(&self, previous: &Rc<ListContext>) -> bool {
        if Rc::ptr_eq(&self.context, previous) {
            return true;
        }
        let mut cached = self.previous_context.borrow_mut();
        if let Some((owner, matches)) = &*cached
            && Rc::ptr_eq(owner, previous)
        {
            return *matches;
        }
        let matches = *self.context == **previous;
        *cached = Some((Rc::clone(previous), matches));
        matches
    }

    pub(crate) fn record_prepaint(&mut self, row: usize, prepaint: RowPrepaint) {
        debug_assert!(self.prepainted.back().is_none_or(|(previous, _)| *previous < row));
        self.prepainted.push_back((row, prepaint));
    }

    fn take_prepaint(&mut self, row: usize) -> Option<RowPrepaint> {
        let (next, _) = self.prepainted.front()?;
        debug_assert!(*next >= row, "scroll prepaint records must follow paint order");
        (*next == row).then(|| self.prepainted.pop_front().unwrap().1)
    }

    pub(crate) fn can_capture(&self, item: &mut AnyElement) -> bool {
        if self.context.inherited.visual_content_mask.corner_radii == Default::default() {
            // Button callbacks in the wheel hold are rebuilt before non-wheel
            // dispatch. Keep exact viewport clips for these rows.
            item.can_capture_scroll_paint()
                || (self.hover_held && self.placement_only && self.row_revision.is_some()
                    && matches!(self.context.identity, RowListIdentity::Uniform(..))
                    && experimental_row_boundary_enabled()
                    && item.can_capture_scrolling_subtree(ScrollCapture::PositionalRow))
        } else {
            item.can_capture_scrolling_subtree(ScrollCapture::RoundedViewport)
        }
    }
}

pub(crate) struct RowPrepaint<R = Range<PrepaintStateIndex>, V = Range<usize>> {
    pub(crate) row_revision: u64,
    /// No nested input clip or visual transform changed during capture.
    pub(crate) fixed_input_clip: bool,
    pub(crate) origin: Point<Pixels>,
    pub(crate) records: R,
    /// Native reservation interval from this row's actual prepaint.
    /// Empty when no captured View ownership can be published.
    pub(crate) view_slots: V,
    pub(crate) reads: RenderDependencies,
    pub(crate) validation: StateReadValidation,
    /// Native layout ownership is optional: ordinary paint replay remains
    /// valid even when a row has transient nodes or no detached claim proof.
    pub(crate) layout_claims: Option<(crate::LayoutId, crate::layout::LayoutClaimBlocks)>,
}

struct RowRecord {
    revision: u64,
    notification_epoch: u64,
    context: Rc<ListContext>,
    prepaint: RowPrepaint<RetainedPrepaintRange, Option<RecordSpan>>,
    paint: RetainedPaintRange,
    content: Arc<ScrollPaint>,
    mouse_geometry_stale: bool,
}

/// Independent uniform rows with a certified fixed or measured height.
/// The surrounding list may remain interactive. Only the rows being
/// spliced may own fixed-clip hitboxes, isolated state, text and non-wheel
/// callbacks under the existing hover-restoration contract.
struct StaticUniformBoundary {
    key: u64,
    binding: RowPlacementBinding,
    membership: UniformBoundaryMembership,
    sample_read: StateRead,
    mounted_source: usize,
    scene: Range<usize>,
    dispatch: Range<usize>,
    hitboxes: Range<usize>,
    mouse: Range<usize>,
    prepaint_states: Range<usize>,
    paint_states: Range<usize>,
    text: RowTextDomain,
    prepaint_base: PrepaintStateIndex,
    paint_base: PaintIndex,
    retired_claims: Vec<(crate::LayoutId, crate::layout::LayoutClaimBlocks)>,
    // Contiguous native View Slot and Scene Fragment ranges. The offsets
    // are transient row boundaries, relative to both stream starts.
    leaf_slots: Option<(Range<usize>, Range<usize>, Vec<usize>)>,
}

/// Native structural splices require a single consecutive edit interval
/// per retained ancestor. Merge in physical record order and reject gaps
/// rather than attributing another domain's edit to an unrelated owner.
fn coalesce_structural_ancestor_edits(
    slots: &mut Vec<(usize, Range<usize>)>,
    fragments: &mut Vec<(usize, Range<usize>, Bounds<crate::ScaledPixels>)>,
) -> Option<()> {
    let mut valid = true;
    slots.sort_unstable_by_key(|(index, edits)| (*index, edits.start));
    slots.dedup_by(|next, previous| {
        if next.0 != previous.0 { return false; }
        if previous.1.end != next.1.start { valid = false; return false; }
        previous.1.end = next.1.end;
        true
    });
    fragments.sort_unstable_by_key(|(index, edits, _)| (*index, edits.start));
    fragments.dedup_by(|next, previous| {
        if next.0 != previous.0 { return false; }
        if previous.1.end != next.1.start { valid = false; return false; }
        previous.1.end = next.1.end;
        previous.2 = previous.2.union(&next.2);
        true
    });
    valid.then_some(())
}

/// Match the captured owners against their own native reservation interval.
/// The dispatch forest separately proves global uniqueness of owner routes.
fn matches_captured_reservations<'a>(
    mut slots: impl Iterator<Item = &'a super::view_retention::ViewRecordSlot>,
    mut captured: impl Iterator<Item = (u64, crate::EntityId)>,
) -> bool {
    slots.all(|slot| {
        slot.record.is_none() && captured.next() == Some((slot.key, slot.owner))
    }) && captured.next().is_none()
}

/// Phase-major ranges, with independent plain and wrapped text streams.
struct RowTextDomain {
    generation: u64,
    spans: [[Range<usize>; 2]; 2],
}

impl RowTextDomain {
    fn at_start(row: &RowRecord, generation: u64, text: TextAccessContext<'_>) -> Option<Self> {
        let prepaint = row.text_spans(false, generation, text)?;
        let paint = row.text_spans(true, generation, text)?;
        Some(Self { generation, spans: [
            prepaint.map(|span| span.start..span.start),
            paint.map(|span| span.start..span.start),
        ] })
    }

    fn append(&mut self, row: &RowRecord, text: TextAccessContext<'_>) -> Option<()> {
        for phase in 0..2 {
            let spans = row.text_spans(phase == 1, self.generation, text)?;
            for (domain, span) in self.spans[phase].iter_mut().zip(spans) {
                if span.start != domain.end || span.start > span.end { return None; }
                domain.end = span.end;
            }
        }
        Some(())
    }

    fn within(&self, end: &super::LineLayoutIndex, exact: bool) -> bool {
        let (generation, lines, wrapped) = end.components();
        if generation != self.generation { return false; }
        [lines, wrapped].into_iter().enumerate().all(|(stream, limit)| {
            let prepaint = &self.spans[0][stream];
            let paint = &self.spans[1][stream];
            prepaint.end <= paint.start && paint.end <= limit
                && (!exact || (prepaint.start == 0 && prepaint.end == paint.start && paint.end == limit))
        })
    }
}

use super::frame::RowDomainEdits;

struct BoundaryRowUpdate {
    key: RowKey,
    origin: Point<Pixels>,
    prepaint: Option<RetainedPrepaintRange>,
    paint: Option<RetainedPaintRange>,
    // None preserves the existing relative reservation; Some(empty)
    // explicitly clears it. Fresh rows always supply their target span.
    view_slots: Option<Range<usize>>,
    fresh_claims: Option<(crate::LayoutId, crate::layout::LayoutClaimBlocks)>,
}

struct BoundaryRowAdoption {
    bindings: Vec<(u64, usize, RowPlacementBinding)>,
    invalidated_topologies: SmallVec<[u64; 4]>,
    moved_rows: Vec<(RowKey, Point<Pixels>)>,
    updates: Vec<BoundaryRowUpdate>,
    retired_keys: Vec<RowKey>,
    retired: Vec<RowRecord>,
}

impl BoundaryRowAdoption {
    /// Move only entered/retired row owners; kept records remain in the
    /// existing map. Their content and dependency allocation stay intact.
    fn adopt(mut self, old: &mut ScrollRows, replacement: &mut ScrollRows,
        slots: &RecordPages<super::view_retention::ViewRecordSlot>, now: u64) -> Vec<RowRecord> {
        let routing = old.notification_routing.get_mut();
        let mut oldest_entered = None::<u64>;
        for key in self.retired_keys {
            let row = old.rows.remove(&key).expect("validated retired row");
            if routing.cursor.is_some() {
                routing.update(key, Some(&row.prepaint.reads), None);
                routing.dirty.remove(&key);
                routing.state_dirty.remove(&key);
            }
            self.retired.push(row);
        }
        for (key, origin) in self.moved_rows {
            old.rows.get_mut(&key).expect("validated moved row").move_origin(origin);
        }
        for update in self.updates {
            let key = update.key;
            let row = if let Some(claims) = update.fresh_claims {
                let mut row = replacement.rows.remove(&key).expect("validated entering row");
                row.prepaint.layout_claims = Some(claims);
                if RowNotificationRouting::has_reads(&row.prepaint.reads)
                    && oldest_entered.is_none_or(|epoch|
                        now.wrapping_sub(row.notification_epoch) > now.wrapping_sub(epoch))
                {
                    oldest_entered = Some(row.notification_epoch);
                }
                if routing.cursor.is_some() {
                    routing.update(key, None, Some(&row.prepaint.reads));
                }
                old.rows.insert(key, row);
                old.rows.get_mut(&key).expect("inserted row")
            } else {
                old.rows.get_mut(&key).expect("validated kept row")
            };
            row.move_origin(update.origin);
            if let Some(prepaint) = update.prepaint { row.prepaint.records = prepaint; }
            if let Some(range) = update.view_slots {
                row.prepaint.view_slots = if range.is_empty() { None } else {
                    Some(RecordSpan::capture(slots, range).expect("validated row reservation"))
                };
            }
            if let Some(paint) = update.paint { row.paint = paint; }
        }
        old.oldest_notification_epoch = routing.finish_boundary_notifications(
            now, old.oldest_notification_epoch, oldest_entered,
            || RowNotificationRouting::oldest_epoch(&old.rows, now),
        );
        for (key, membership_slot, binding) in self.bindings {
            old.membership.replace(membership_slot, key, binding.captured.clone());
            old.row_placements.insert(key, binding);
        }
        for key in self.invalidated_topologies {
            if let Some(binding) = old.row_placements.get_mut(&key) {
                binding.proof = None;
            }
        }
        old.changed_rows.clear();
        self.retired
    }
}

/// Closed relative coverage of native membership owners, built from
/// bounded leaves or their existing child certificates. No row payload
/// or separately ordered membership index is copied.
struct RowBoundaryCoverage {
    phases: ViewCoverage,
    slots: Option<RecordSpan>,
    // Bounds of actual row owners, not hashed list keys. This is a
    // conservative exclusion test; a leaf checks the exact binding owner.
    owners: (u64, u64),
}

/// Only the build-time aggregate uses ranks. The committed proof is
/// captured from native identities before publication. The individual
/// row descriptors were already successfully captured at registration.
struct RowCoverageSeed {
    envelope: ViewEnvelope,
    slots: Option<Range<usize>>,
    owners: (u64, u64),
}

impl RowCoverageSeed {
    fn row(owner: crate::EntityId, pre: Range<PrepaintStateIndex>, paint: Range<PaintIndex>,
        slots: Range<usize>,
    ) -> Self {
        let owner = owner.as_u64();
        Self { envelope: ViewEnvelope { pre, paint, layout: None },
            slots: (!slots.is_empty()).then_some(slots), owners: (owner, owner) }
    }

    fn combine(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        let mut left = left?;
        let right = right?;
        left.envelope.merge(right.envelope)?;
        if let Some(range) = right.slots {
            if let Some(slots) = &mut left.slots {
                slots.start = slots.start.min(range.start);
                slots.end = slots.end.max(range.end);
            } else { left.slots = Some(range); }
        }
        left.owners = (left.owners.0.min(right.owners.0), left.owners.1.max(right.owners.1));
        Some(left)
    }

    fn capture(&self, frame: &super::Frame, text: TextAccessContext<'_>) -> Option<RowBoundaryCoverage> {
        Some(RowBoundaryCoverage {
            phases: ViewCoverage::capture(frame, text, self.envelope.clone())?,
            slots: match &self.slots {
                Some(range) => Some(RecordSpan::capture(&frame.view_retention_records, range.clone())?),
                None => None,
            },
            owners: self.owners,
        })
    }
}

struct TopologyMovement {
    list: Option<u64>,
    scene: Range<usize>,
}

struct TopologyChanges<'a> {
    scene: &'a RecordSplicePlan,
    moved: &'a [TopologyMovement],
    // None means routes could not be authenticated. Never skip on it.
    owners: Option<&'a [u64]>,
}

impl TopologyChanges<'_> {
    fn preserves(&self, scope: Range<usize>, owners: (u64, u64), own_list: Option<u64>) -> bool {
        let Some(changed) = self.owners else { return false; };
        let at = changed.partition_point(|owner| *owner < owners.0);
        if changed.get(at).is_some_and(|owner| *owner <= owners.1) { return false; }
        self.scene.preserves_closed_coverage(scope.clone(), false)
            && self.moved.iter().all(|movement|
                (own_list.is_some() && movement.list == own_list)
                || movement.scene.end <= scope.start || scope.end <= movement.scene.start)
    }
}

impl RowBoundaryCoverage {
    fn capture_runs(frame: &super::Frame, runs: &[RowRun], text: TextAccessContext<'_>) -> Option<Self> {
        let mut envelope = None;
        let mut slots: Option<Range<usize>> = None;
        let mut owners = (u64::MAX, 0);
        for (run, row) in runs.iter().flat_map(|run| (run.start..run.end).map(move |row| (run, row))) {
            let record = frame.scroll_rows.rows.get(&(run.list, row))?;
            let owner = record.context.owner.as_u64();
            owners = (owners.0.min(owner), owners.1.max(owner));
            let pre = record.prepaint.records.resolve(&frame.accessed_element_states,
                &frame.hitboxes, &frame.dispatch_tree, text)?;
            let paint = record.paint.resolve(frame.scene(), &frame.accessed_element_states,
                &frame.mouse_listeners, &frame.input_handlers, text)?;
            // A row proof must not conceal malformed individual ranges.
            let valid = |start: usize, end: usize, limit: usize| start <= end && end <= limit;
            if !valid(pre.start.hitboxes_index, pre.end.hitboxes_index, frame.hitboxes.len())
                || !valid(pre.start.dispatch_tree_index, pre.end.dispatch_tree_index, frame.dispatch_tree.len())
                || !valid(paint.start.scene_index, paint.end.scene_index, frame.scene().len())
                || !valid(paint.start.input_handlers_index, paint.end.input_handlers_index, frame.input_handlers.len())
            { return None; }
            ViewEnvelope::include(&mut envelope, ViewEnvelope { pre, paint, layout: None })?;
            let range = record.view_slot_range(frame)?;
            if !range.is_empty() {
                if let Some(slots) = &mut slots {
                    slots.start = slots.start.min(range.start);
                    slots.end = slots.end.max(range.end);
                } else { slots = Some(range); }
            }
        }
        Some(Self {
            phases: ViewCoverage::capture(frame, text, envelope?)?,
            owners,
            slots: match slots {
                Some(range) => Some(RecordSpan::capture(&frame.view_retention_records, range)?),
                None => None,
            },
        })
    }

    fn merge(frame: &super::Frame, left: &Self, right: &Self, text: TextAccessContext<'_>) -> Option<Self> {
        let mut envelope = Some(left.phases.resolve(frame, text)?);
        ViewEnvelope::include(&mut envelope, right.phases.resolve(frame, text)?)?;
        let slots = match (&left.slots, &right.slots) {
            (Some(a), Some(b)) => {
                let a = a.resolve(&frame.view_retention_records)?;
                let b = b.resolve(&frame.view_retention_records)?;
                Some(RecordSpan::capture(&frame.view_retention_records,
                    a.start.min(b.start)..a.end.max(b.end))?)
            }
            (Some(span), None) | (None, Some(span)) => Some(span.clone()),
            (None, None) => None,
        };
        Some(Self { phases: ViewCoverage::capture(frame, text, envelope?)?, slots,
            owners: (left.owners.0.min(right.owners.0), left.owners.1.max(right.owners.1)) })
    }

    fn preserves_topology(&self, frame: &super::Frame, changes: &TopologyChanges<'_>) -> bool {
        self.phases.scene_range(frame.scene()).is_some_and(|scope|
            changes.preserves(scope, self.owners, None))
    }

    fn preserved(&self, old: &super::Frame, candidate: &super::frame::BoundaryRecordCandidate<'_>,
        maps: &super::frame::BoundaryIndexSplices<'_>, text: TextAccessContext<'_>,
        structure: Option<(&ViewStructureSplice<'_>, &RecordSplicePlan)>,
    ) -> Option<()> {
        self.phases.preserved(old, &candidate.paint.scene, candidate.state_access(old),
            candidate.mouse_listeners(old), candidate.input_handlers(old), &candidate.hitboxes, candidate.dispatch.tree(),
            maps, text, &[])?;
        if let Some(span) = &self.slots {
            let range = span.resolve(&old.view_retention_records)?;
            if let Some((candidate, plan)) = structure {
                if !candidate.preserves_row_slots(range, plan) { return None; }
            }
        }
        Some(())
    }
}

/// The splice has already certified the target coordinates. Match native
/// endpoints at their forward ranks before recapturing a descriptor.
/// Only entering records or changed native anchors need a new value.
fn phase_delta<R, T>(
    entering: bool, expected: Range<T>, matches: impl FnOnce(&Range<T>) -> bool,
    capture: impl FnOnce(Range<T>) -> Option<R>,
) -> Option<Option<R>> {
    if !entering && matches(&expected) {
        Some(None)
    } else {
        Some(Some(capture(expected)?))
    }
}

impl RowRecord {
    fn phase_delta(
        &self, old: &super::Frame, candidate: &super::frame::BoundaryRecordCandidate<'_>,
        text: TextAccessContext<'_>, entering: bool,
        prepaint: Range<PrepaintStateIndex>, paint: Range<PaintIndex>,
    ) -> Option<(Option<RetainedPrepaintRange>, Option<RetainedPaintRange>)> {
        let states = candidate.state_access(old);
        let mouse = candidate.mouse_listeners(old);
        let ime = candidate.input_handlers(old);
        let dispatch = candidate.dispatch.tree();
        let scene = &candidate.paint.scene;
        let prepaint = phase_delta(entering, prepaint,
            |range| self.prepaint.records.matches_at(states, &candidate.hitboxes, dispatch, text, range),
            |range| RetainedPrepaintRange::capture(states, &candidate.hitboxes, dispatch, text, range))?;
        let paint = phase_delta(entering, paint,
            |range| self.paint.matches_at(scene, states, mouse, ime, text, range),
            |range| self.paint.project(scene, states, mouse, ime, text, range))?;
        Some((prepaint, paint))
    }

    fn view_slot_range(&self, frame: &super::Frame) -> Option<Range<usize>> {
        match &self.prepaint.view_slots {
            Some(span) => span.resolve(&frame.view_retention_records),
            None => Some(0..0),
        }
    }

    fn move_origin(&mut self, origin: Point<Pixels>) {
        if self.prepaint.origin != origin && self.paint.has_mouse_listeners() {
            self.mouse_geometry_stale = true;
        }
        self.prepaint.origin = origin;
    }

    /// Validate unchanged side streams after removing coordinates whose
    /// actual ownership is independently certified and spliced.
    fn static_boundary_checkpoints(&self, frame: &super::Frame) -> Option<(PrepaintStateIndex, PaintIndex, usize)> {
        // This checkpoint deliberately excludes state coordinates.
        // The caller validates the actual state spans separately.
        let prepaint = self.prepaint.records.side.start.clone().with_states(0usize).with_text(super::LineLayoutIndex::default()).with_input(0usize, 0usize)
            ..self.prepaint.records.side.end.clone().with_states(0usize).with_text(super::LineLayoutIndex::default()).with_input(0usize, 0usize);
        let range = self.paint.scene_range(frame.scene())?;
        let marker = range.start;
        let single_marker = range.len() == 1;
        let ime = self.paint.ime_span(&frame.input_handlers)?;
        let paint = self.paint.side.start.clone().with_coordinates(0usize, 0usize, 0usize).with_text(super::LineLayoutIndex::default()).with_ime(ime.start)
            ..self.paint.side.end.clone().with_coordinates(0usize, 0usize, 0usize).with_text(super::LineLayoutIndex::default()).with_ime(ime.end);
        if prepaint.start != prepaint.end || paint.start != paint.end
            || !self.prepaint.fixed_input_clip
            || self.prepaint.layout_claims.is_none()
            || !single_marker
            || self.dispatch_span(frame)?.is_empty()
        {
            return None;
        }
        Some((prepaint.start, paint.start, marker))
    }

    fn text_spans(&self, paint: bool, generation: u64, text: TextAccessContext<'_>) -> Option<[Range<usize>; 2]> {
        let range = if paint { self.paint.text_range(text)? }
            else { self.prepaint.records.text_range(text)? };
        let (a, line_start, wrapped_start) = range.start.components();
        let (b, line_end, wrapped_end) = range.end.components();
        if a != generation || b != generation || line_start > line_end || wrapped_start > wrapped_end { return None; }
        Some([line_start..line_end, wrapped_start..wrapped_end])
    }

    fn mouse_span(&self, frame: &super::Frame) -> Option<Range<usize>> {
        self.paint.mouse_span(&frame.mouse_listeners)
    }

    /// The existing scroll-hover lifecycle refreshes positional callbacks
    /// before dispatching non-wheel input. Wheel handlers must remain
    /// live throughout scrolling, so they cannot use that contract.
    fn boundary_mouse_is_safe(&self, frame: &super::Frame) -> bool {
        let Some(range) = self.mouse_span(frame) else { return false; };
        frame.mouse_listeners.contains(&range)
            && frame.mouse_listeners.range(range)
                .all(|listener| !listener.handles(TypeId::of::<crate::ScrollWheelEvent>(), false))
    }

    fn state_span(&self, paint: bool, frame: &super::Frame) -> Option<Range<usize>> {
        if paint { self.paint.state_span(&frame.accessed_element_states) }
        else { self.prepaint.records.state_span(&frame.accessed_element_states) }
    }

    fn hitbox_span(&self, frame: &super::Frame) -> Option<Range<usize>> {
        self.prepaint.records.hitbox_span(&frame.hitboxes)
    }

    fn dispatch_span(&self, frame: &super::Frame) -> Option<Range<usize>> {
        self.prepaint.records.dispatch_span(&frame.dispatch_tree)
    }

    /// Certify the exact captured owner forest and contiguous native
    /// reservations. External Entity and Global reads are published by
    /// their scoped owners; state snapshots are validated separately.
    /// Positional input still rejects this visual-only boundary.
    fn captured_coordinates(&self, frame: &super::Frame)
        -> Option<(SmallVec<[crate::EntityId; 4]>, Range<usize>, Range<usize>)>
    {
        if !self.hitbox_span(frame)?.is_empty() || self.paint.has_mouse_listeners()
        { return None; }
        let mut owners = SmallVec::<[crate::EntityId; 4]>::new();
        let slots = self.view_slot_range(frame)?;
        if !frame.view_retention_records.contains_range(&slots) || !matches_captured_reservations(
            frame.view_retention_records.range(slots.clone()), self.content.captured_view_slots(),
        ) { return None; }
        let mut fragments = 0..0;
        let paint_range = self.paint.scene_range(frame.scene())?;
        for (_, owner) in self.content.captured_view_slots() {
            if owner == self.context.owner || owners.contains(&owner) { return None; }
            let fragment = frame.retained_scene_index.get(&owner)?.single_position(&frame.retained_scene_segments)?;
            let segment = &frame.retained_scene_segments[fragment];
            if segment.scene_range(frame.scene()) != Some(paint_range.clone()) {
                return None;
            }
            if owners.is_empty() {
                fragments = fragment..fragment.checked_add(1)?;
            } else {
                if fragments.end != fragment { return None; }
                fragments.end = fragment.checked_add(1)?;
            }
            owners.push(owner);
        }
        if owners.is_empty()
            || owners.iter().any(|id| self.prepaint.reads.entities.binary_search(id).is_err())
            || !frame.dispatch_tree.visual_row_range(self.dispatch_span(frame)?, &owners)
        { return None; }
        Some((owners, slots, fragments))
    }

    fn boundary_dependencies_unchanged(&self, invalidator: &WindowInvalidator, nested: bool) -> bool {
        (self.prepaint.reads.states.is_empty()
            || (nested && self.prepaint.validation.unchanged(&self.prepaint.reads.states)))
            && invalidator.row_dependencies_unchanged(self.notification_epoch, &self.prepaint.reads)
    }
}

impl Window {
    /// Invoked only after the ordinary placement gate rejects a changed
    /// capture range. A speculative boundary owns the ordinary scratch
    /// Frame, not a duplicate of the committed Frame or layout tree.
    pub(super) fn try_commit_uniform_boundary(&mut self, cx: &mut App, started: std::time::Instant) -> bool {
        let Some((epoch, owners)) = self.invalidator.pending_placement() else { return false; };
        if owners.is_empty() { return false; }
        if self.next_frame.scene().len() != 0
            || self.next_frame.dispatch_tree.len() != 0
            || !self.next_frame.scroll_rows.rows.is_empty()
            || !self.next_frame.scroll_views.is_empty()
            || !self.fast_layout.is_empty()
            || self.element_id_stack.len() != 0
            || !self.rendered_entity_stack.is_empty()
            || !self.view_bounds_stack.is_empty()
            || cx.entities.tracking_frame_dependencies()
        {
            return false;
        }
        let Some(moves) = self.prepare_boundary_scroll_moves(cx, epoch, &owners) else { return false; };
        let mut stable_rows = SmallVec::<[RowPlacementCandidate; 1]>::new();
        let Some(boundaries) = self.prepare_static_uniform_boundaries(cx, epoch, &owners, &moves, &mut stable_rows) else { return false; };
        let stable_damage: SmallVec<[_; 1]> = stable_rows.iter().map(|row| row.damage).collect();
        let mut row_owners = SmallVec::<[crate::EntityId; 4]>::new();
        for boundary in &boundaries {
            if !row_owners.contains(&boundary.binding.owner) {
                row_owners.push(boundary.binding.owner);
            }
        }
        let retired_claims: Vec<_> = boundaries.iter().flat_map(|boundary| boundary.retired_claims.iter().cloned()).collect();
        if self.element_states.begin_boundary().is_none() { return false; }
        if self.layout_engine.as_mut().and_then(|engine| engine.begin_detached_boundary(&retired_claims)).is_none() {
            self.element_states.cancel_boundary();
            return false;
        }
        let scratch = std::mem::take(&mut cx.entities.frame_entity_scratch);
        let input_readers = std::mem::take(self.next_input_readers.get_mut());
        let input_owner = self.input_dependency_owner.take();
        let autoscroll = self.requested_autoscroll.take();
        cx.entities.begin_frame_dependencies();
        let result = {
            let _reads = cx.entities.begin_state_reads();
            self.execute_static_uniform_boundary(boundaries, epoch, &owners, &moves, stable_rows, cx)
        };
        cx.entities.discard_frame_dependencies();
        cx.entities.frame_entity_scratch = scratch;
        *self.next_input_readers.get_mut() = input_readers;
        self.input_dependency_owner = input_owner;
        self.requested_autoscroll = autoscroll;
        self.invalidator.set_phase(super::DrawPhase::None);
        self.fast_layout.end_frame();
        self.text_system.cancel_boundary_layouts();
        self.element_states.cancel_boundary();
        if let Some((paint, damage, retired_records, retired_rows, retired_states)) = result {
            self.scroll_hover.row_owners.extend(row_owners);
            self.finish_scroll_placement_publication(
                paint, std::iter::once(damage)
                    .chain(moves.iter().map(|movement| movement.damage()))
                    .chain(stable_damage),
                true, started, cx,
            );
            // Do not destroy committed callback, row or scene owners until
            // the replacement CPU records and GPU publication are visible.
            drop(retired_records);
            drop(retired_rows);
            drop(retired_states);
            self.next_frame.clear();
            log::trace!(target: "gpui::diagnostics", "gpui independent uniform boundary committed");
            true
        } else {
            let restored = self.layout_engine.as_mut()
                .is_some_and(|engine| engine.cancel_detached_boundary());
            self.global_ids.get_mut().abort_frame();
            self.next_frame.clear();
            if !restored {
                self.force_view_cache_refresh = true;
                self.invalidator.set_dirty(true);
            }
            // An unsuccessful speculative boundary never consumes its
            // placement invalidation; the original draw proceeds.
            log::trace!(target: "gpui::diagnostics", "gpui independent uniform boundary rejected");
            false
        }
    }

    /// Build and paint exactly the entering rows into the existing scratch
    /// Frame. All unsupported side streams reject the candidate before
    /// any committed CPU/GPU owner can move.
    fn execute_static_uniform_boundary(
        &mut self, boundaries: Vec<StaticUniformBoundary>, epoch: super::lifecycle::PlacementEpoch,
        owners: &[crate::EntityId], moves: &[super::scroll_views::BoundaryScrollMove],
        mut stable_rows: SmallVec<[RowPlacementCandidate; 1]>, cx: &mut App,
    ) -> Option<(Arc<super::Paint>, Bounds<crate::ScaledPixels>, super::frame::RetiredBoundaryRecords, Vec<RowRecord>, Vec<Box<dyn std::any::Any>>)> {
        use super::frame::{BoundaryIndexSplices, RecordSplicePlan};
        let source_revision = self.rendered_frame.scene().revision;
        let structural_leaf = boundaries.iter().any(|boundary| boundary.leaf_slots.is_some());
        // Retained rows were validated before entering the scratch frame.
        // A recorded state mutation during materialization revokes that proof.
        let state_cursor = StateMutationCursor::current();
        let scale = self.scale_factor();
        let opaque = self.platform_window.background_appearance() == crate::WindowBackgroundAppearance::Opaque;
        let committed_text = self.text_system.committed_layout_index()?;
        let generation = committed_text.components().0;
        if self.text_system.layout_index().components() != (generation, 0, 0)
            || boundaries.iter().any(|boundary| !boundary.text.within(&committed_text, false))
        { return None; }
        let read_start = cx.entities.dependency_read_index();
        let notification_epoch = self.invalidator.row_notification_epoch();
        let mut scratch = Vec::with_capacity(boundaries.len());
        let mut entered_claim_domains = Vec::with_capacity(boundaries.len());
        let mut domain_reads = Vec::with_capacity(boundaries.len());
        self.invalidator.set_phase(super::DrawPhase::Prepaint);
        for boundary in &boundaries {
            let key = boundary.key;
            cx.entities.set_render_dependency_owner(Some(boundary.binding.owner));
            let domain_read_start = cx.entities.dependency_read_index();
            let builder = boundary.binding.builder.as_ref()?.clone();
            let membership = &boundary.membership;
            let mut binding = boundary.binding.clone();
            binding.sampled = membership.sampled;
            binding.source_read = Some(StateRead::new(&membership.version));
            binding.visible = membership.visible.clone();
            binding.captured = membership.captured.clone();
            binding.proof = None;
            let mut plan = RowPlan {
                key, revision: epoch.content, notification_epoch,
                placement_only: true, allow_reuse: false,
                row_placement: Some(binding.clone()),
                buffered_visible: binding.buffered().then(|| membership.visible.clone()),
                row_revision: binding.row_revision.clone(), context: builder.context.clone(),
                previous_context: RefCell::new(None), hover_held: true, prepainted: VecDeque::new(),
                replay_paint: VecDeque::new(),
            };
            let has_entering_rows = membership.delta.entered.iter().any(|range| !range.is_empty());
            let anchor = has_entering_rows.then(|| self.next_frame.dispatch_tree.push_node());
            let claim_start = self.claim_log_len();
            let mut items = Vec::new();
            for row in boundary.membership.delta.entered.iter().cloned().flatten() {
                let origin = binding.origin(row, membership.sampled, Point::default());
                let item = builder.materialize(self, anchor?, row, &membership.visible, origin, &mut plan, cx)?;
                items.push((row, item));
            }
            if items.is_empty() != anchor.is_none() || self.next_frame.dispatch_tree.active_node_id() != anchor {
                return None;
            }
            if anchor.is_some() {
                self.next_frame.dispatch_tree.pop_node();
            }
            entered_claim_domains.push(claim_start..self.claim_log_len());
            domain_reads.push(cx.entities.dependency_reads_since(domain_read_start));
            scratch.push((binding, builder, anchor, plan, items));
        }
        let prepaint_end = self.prepaint_index();
        let prepaint_claim_end = self.claim_log_len();
        self.invalidator.set_phase(super::DrawPhase::Paint);
        for ((binding, builder, anchor, plan, items), reads) in scratch.iter_mut().zip(&mut domain_reads) {
            cx.entities.set_render_dependency_owner(Some(binding.owner));
            let domain_read_start = cx.entities.dependency_read_index();
            if let Some(anchor) = *anchor {
                self.next_frame.dispatch_tree.set_active_node(anchor);
                for (row, item) in items.drain(..) {
                    builder.paint_materialized(self, anchor, row, item, plan, cx)?;
                }
                if !plan.prepainted.is_empty() || self.next_frame.dispatch_tree.active_node_id() != Some(anchor) {
                    return None;
                }
                self.next_frame.dispatch_tree.pop_node();
            } else if !items.is_empty() || !plan.prepainted.is_empty() {
                return None;
            }
            reads.merge_replayed(&cx.entities.dependency_reads_since(domain_read_start));
        }
        cx.entities.set_render_dependency_owner(None);
        self.invalidator.set_phase(super::DrawPhase::None);
        if self.claim_log_len() != prepaint_claim_end { return None; }

        // Only admit reads accounted for by the entering row records.
        // Preserve other committed owners and conservatively add the new
        // entity/global reverse routes after the final placement lease.
        let reads = cx.entities.dependency_reads_since(read_start);
        if (!reads.states.is_empty()
                && (!structural_leaf || !StateReadValidation::default().unchanged(&reads.states)))
            || !cx.entities.frame_entity_scratch.iter().all(|entity| reads.entities.binary_search(entity).is_ok())
            || !reads.entities.iter().all(|&entity| cx.entities.type_name_for_id(entity).is_some())
            || self.rendered_frame.scene().revision != source_revision
            || self.draw_was_degraded
            || self.requested_autoscroll.is_some()
            || !self.next_frame.mounted_scroll_sources.is_empty()
            || self.next_frame.mounted_scroll_registration.has_deferred_sources()
            || !self.next_frame.input_handlers.is_empty()
            || !self.next_frame.cursor_styles.is_empty()
            || !self.next_frame.window_control_hitboxes.is_empty()
            || !self.next_frame.tooltip_requests.is_empty()
            || !self.next_frame.deferred_draws.is_empty()
            || !self.next_frame.layer_inputs.is_empty()
            || self.next_frame.tab_stops.paint_index() != 0
            || self.next_frame.focus.is_some()
            || (!structural_leaf && (!self.next_frame.view_retention_records.is_empty()
                || !self.next_frame.retained_scene_segments.is_empty()))
            || !self.next_frame.scroll_rows.row_placements.is_empty()
            || !self.next_frame.scroll_views.is_empty()
            || !self.next_input_readers.borrow().is_empty()
        {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        if !self.next_frame.debug_bounds_records.is_empty() { return None; }
        let old = &self.rendered_frame;
        let fresh = &self.next_frame;
        let entered_count = boundaries.iter().map(|boundary| {
            boundary.membership.delta.entered.iter().map(Range::len).sum::<usize>()
        }).sum::<usize>();
        if fresh.scroll_rows.rows.len() != entered_count
            || fresh.painter.len() != entered_count
            || (!structural_leaf && !fresh.dispatch_tree.inert_row_range(0..fresh.dispatch_tree.len()))
            || (structural_leaf
                && fresh.view_retention_records.len() != fresh.retained_scene_segments.len())
        { return None; }

        let mut fresh_dispatch_end = 0;
        let mut fresh_hitbox_end = 0;
        let mut fresh_mouse_end = 0;
        let mut fresh_marker = 0;
        let mut fresh_owner_offsets = Vec::<usize>::new();
        let mut entered_rows = Vec::new();
        if structural_leaf {
            fresh_owner_offsets.push(0);
        }
        let mut row_reads = RenderDependencies::default();
        let mut owner_reads = FxHashMap::<crate::EntityId, RenderDependencies>::default();
        let mut fresh_prepaint_end = 0;
        let mut fresh_paint_end = prepaint_end.accessed_element_states_index;
        let (prepaint_generation, prepaint_lines, prepaint_wrapped) = prepaint_end.line_layout_index.components();
        if prepaint_generation != generation { return None; }
        let mut text_cursors = [[0, 0], [prepaint_lines, prepaint_wrapped]];
        for (((boundary, (binding, builder, anchor, _, _)), actual_reads), claims) in
            boundaries.iter().zip(&scratch).zip(&domain_reads).zip(&entered_claim_domains)
        {
            let mut claim_cursor = claims.start;
            let mut scoped_reads = RenderDependencies::default();
            if !structural_leaf && !actual_reads.states.is_empty() { return None; }
            if let Some(anchor) = anchor {
                if anchor.0 != fresh_dispatch_end { return None; }
                fresh_dispatch_end = anchor.0.checked_add(1)?;
            }
            let viewport = builder.context.inherited.visual_content_mask;
            for row in boundary.membership.delta.entered.iter().cloned().flatten() {
                let record = fresh.scroll_rows.rows.get(&(boundary.key, row))?;
                let (_, _, marker) = record.static_boundary_checkpoints(fresh)?;
                if structural_leaf {
                    let (children, slots, fragments) = record.captured_coordinates(fresh)?;
                    let start = *fresh_owner_offsets.last()?;
                    let end = start.checked_add(children.len())?;
                    let expected = start..end;
                    if slots != expected || fragments != expected
                        || children.iter().any(|&child| old.dispatch_tree.has_view_route(child))
                    { return None; }
                    fresh_owner_offsets.push(end);
                    entered_rows.push(children);
                }
                let (_, local) = record.prepaint.layout_claims.as_ref()?;
                let [claim_span] = local.prepaint_blocks() else { return None; };
                if !local.request_blocks().is_empty() || claim_span.start != claim_cursor
                    || claim_span.end > claims.end || claim_span.is_empty()
                { return None; }
                claim_cursor = claim_span.end;
                let span = record.dispatch_span(fresh)?;
                if !record.boundary_dependencies_unchanged(&self.invalidator, structural_leaf)
                    || marker != fresh_marker || span.start != fresh_dispatch_end
                    || record.prepaint.origin != binding.origin(row, binding.sampled, Point::default())
                    || binding.row_revision.as_ref()?(row) != record.prepaint.row_revision
                { return None; }
                let hitboxes = record.hitbox_span(fresh)?;
                if hitboxes.start != fresh_hitbox_end || !fresh.hitboxes.contains(&hitboxes)
                    || fresh.hitboxes.slices(hitboxes.clone()).any(|(slice, _)| {
                        slice.iter().any(|hitbox| hitbox.content_mask != viewport)
                    })
                { return None; }
                fresh_hitbox_end = hitboxes.end;
                let mouse = record.mouse_span(fresh)?;
                if mouse.start != fresh_mouse_end || !record.boundary_mouse_is_safe(fresh) { return None; }
                fresh_mouse_end = mouse.end;
                let prepaint = record.state_span(false, fresh)?;
                let paint = record.state_span(true, fresh)?;
                if prepaint.start != fresh_prepaint_end || paint.start != fresh_paint_end
                    || !fresh.accessed_element_states.contains(prepaint.clone())
                    || !fresh.accessed_element_states.contains(paint.clone())
                { return None; }
                fresh_prepaint_end = prepaint.end;
                fresh_paint_end = paint.end;
                for (phase, cursors) in text_cursors.iter_mut().enumerate() {
                    for (cursor, span) in cursors.iter_mut().zip(record.text_spans(phase == 1, generation, self.text_system.text_accesses(TextAccessSource::Current))?) {
                        if *cursor != span.start { return None; }
                        *cursor = span.end;
                    }
                }
                if record.context.owner != binding.owner { return None; }
                scoped_reads.merge_replayed(&record.prepaint.reads);
                fresh_dispatch_end = span.end;
                fresh_marker += 1;
            }
            if claim_cursor != claims.end || !scoped_reads.same_routes(actual_reads)
                || scoped_reads.states != actual_reads.states
            { return None; }
            row_reads.merge_replayed(&scoped_reads);
            if !structural_leaf {
                owner_reads.entry(binding.owner).or_default().merge_replayed(&scoped_reads);
            }
        }
        let current_text = self.text_system.layout_index();
        let (current_generation, current_lines, current_wrapped) = current_text.components();
        if fresh_dispatch_end != fresh.dispatch_tree.len()
            || fresh_hitbox_end != fresh.hitboxes.len()
            || fresh_mouse_end != fresh.mouse_listeners.len()
            || fresh_marker != entered_count
            || (structural_leaf && fresh_owner_offsets.last().copied()
                != Some(fresh.view_retention_records.len()))
            || fresh_prepaint_end != prepaint_end.accessed_element_states_index
            || fresh_paint_end != fresh.accessed_element_states.len()
            || current_generation != generation
            || text_cursors != [[prepaint_lines, prepaint_wrapped], [current_lines, current_wrapped]]
        { return None; }

        if !row_reads.same_routes(&reads) || row_reads.states != reads.states
            || owners.iter().any(|&owner| !self.rendered_frame.dispatch_tree.has_view_route(owner))
            || !self.invalidator.row_dependencies_unchanged(notification_epoch, &reads)
        { return None; }
        let mut owner_retirements = FxHashMap::<crate::EntityId, FxHashMap<RowDependencyKey, usize>>::default();
        for boundary in &boundaries {
            if structural_leaf { continue; }
            let owner = boundary.binding.owner;
            let retiring_counts = owner_retirements.entry(owner).or_default();
            for row in boundary.membership.delta.exited.iter().cloned().flatten() {
                let record = old.scroll_rows.rows.get(&(boundary.key, row))?;
                let reads = &record.prepaint.reads;
                if record.context.owner != owner || (!structural_leaf && !reads.states.is_empty()) { return None; }
                for &entity in reads.entities.iter() {
                    *retiring_counts.entry(RowDependencyKey::Entity(entity)).or_insert(0) += 1;
                }
                for &(global, exists) in reads.globals.iter() {
                    *retiring_counts.entry(RowDependencyKey::Global(global, exists)).or_insert(0) += 1;
                }
            }
        }
        // Reuse the existing reverse row index as a reference count. The
        // first retirement may build it; subsequent boundary adoptions
        // already maintain it in place. No surviving row union is needed.
        let mut prepared_reads = SmallVec::<[super::lifecycle::BoundaryRowReads; 4]>::new();
        let mut routing = old.scroll_rows.notification_routing.borrow_mut();
        if structural_leaf {
            // Every retiring route is checked against the committed reverse
            // row directory before preparing any entering owner. A new
            // read must not resurrect a route retired by another domain.
            let mut retired_owners = FxHashSet::default();
            let mut retired_leaves = Vec::new();
            let mut retired_domains = SmallVec::<[Range<usize>; 4]>::new();
            for boundary in &boundaries {
                let start = retired_leaves.len();
                for row in boundary.membership.delta.exited.iter().cloned().flatten() {
                    let row_key = (boundary.key, row);
                    let record = old.scroll_rows.rows.get(&row_key)?;
                    let children: SmallVec<[crate::EntityId; 4]> =
                        record.content.captured_view_slots().map(|(_, owner)| owner).collect();
                    if routing.cursor.is_none() {
                        routing.build(&old.scroll_rows.rows, self.invalidator.row_notification_epoch());
                    }
                    for &child in &children {
                        let readers = routing.edges.get(&RowDependencyKey::Entity(child))?;
                        if owners.contains(&child) || !retired_owners.insert(child) || readers.len() != 1 {
                            return None;
                        }
                        let mut exact = false;
                        readers.visit(|reader| exact = reader == row_key);
                        if !exact { return None; }
                        retired_leaves.push(child);
                        prepared_reads.push(self.invalidator.prepare_boundary_captured_owner(child, &children, None)?);
                    }
                }
                retired_domains.push(start..retired_leaves.len());
            }

            // The scratch dependency log is consumed once for the entire
            // transaction. Attribute its reads to the actual list and row
            // owners, never to the first list or the shared ancestor.
            let mut scoped = FxHashMap::default();
            cx.entities.finish_frame_dependencies().0.finish(|owner, reads, own| {
                scoped.insert(owner, (reads, own));
            });
            let mut entered_owners = FxHashMap::default();
            let mut remaining = entered_rows.as_slice();
            for ((boundary, retired), actual_reads) in boundaries.iter().zip(retired_domains).zip(&domain_reads) {
                let owner = boundary.binding.owner;
                let count = boundary.membership.delta.entered.iter().map(Range::len).sum::<usize>();
                let (domain_rows, rest) = remaining.split_at_checked(count)?;
                remaining = rest;
                for children in domain_rows {
                    for &child in children {
                        if owners.contains(&child) || retired_owners.contains(&child)
                            || entered_owners.insert(child, owner).is_some()
                        { return None; }
                    }
                }
                let parent = scoped.remove(&Some(owner)).map_or_else(RenderDependencies::default, |(reads, _)| reads);
                // Globals use the existing bounded parent route union.
                // Parent State reads and foreign Entity routes still reject.
                if !parent.states.is_empty()
                    || parent.entities.iter().any(|id| entered_owners.get(id) != Some(&owner))
                { return None; }
                let mut child_states = RenderDependencies::default();
                for children in domain_rows {
                    for &child in children {
                        let (reads, own) = scoped.remove(&Some(child)).unwrap_or_default();
                        if reads.entities.iter().any(|id| retired_owners.contains(id)) {
                            return None;
                        }
                        child_states.merge_replayed(&RenderDependencies {
                            states: reads.states.clone(), ..Default::default()
                        });
                        prepared_reads.push(self.invalidator.prepare_boundary_captured_owner(
                            child, children, Some((reads, own)))?);
                    }
                }
                if child_states.states.len() != actual_reads.states.len()
                    || actual_reads.states.iter().any(|read| !child_states.states.contains(read))
                { return None; }
                prepared_reads.push(self.invalidator.prepare_boundary_leaf_parent(
                    owner, &parent, &retired_leaves[retired],
                )?);
            }
            if !remaining.is_empty() || !scoped.is_empty() { return None; }
        }
        for &owner in owners {
            if structural_leaf { continue; }
            // A mixed owner can own both row reads and direct content.
            // Only owners with no row domain bypass row dependency delta.
            if !owner_retirements.contains_key(&owner)
                && (moves.iter().any(|movement| movement.owner == owner)
                    || stable_rows.iter().any(|row| row.owner == owner)) { continue; }
            let entered = owner_reads.remove(&owner)?;
            let retiring_counts = owner_retirements.remove(&owner)?;
            let (retired_reads, kept_reads) = if retiring_counts.is_empty() {
                (RenderDependencies::default(), RenderDependencies::default())
            } else {
                if routing.cursor.is_none() {
                    routing.build(&old.scroll_rows.rows, self.invalidator.row_notification_epoch());
                }
                routing.boundary_retirement_reads(&retiring_counts, |row| {
                    Some(old.scroll_rows.rows.get(&row)?.context.owner == owner)
                })?
            };
            if !entered.entities.is_empty() || !entered.globals.is_empty()
                || !retired_reads.entities.is_empty() || !retired_reads.globals.is_empty()
            {
                prepared_reads.push(self.invalidator.prepare_boundary_row_delta(owner, &entered, &retired_reads, &kept_reads)?);
            }
        }
        drop(routing);
        if !owner_reads.is_empty() || !owner_retirements.is_empty() { return None; }

        let mut scene_edits = Vec::new();
        let mut slot_edits = Vec::new();
        let mut fragment_edits = Vec::new();
        let mut dispatch_edits = Vec::new();
        let mut hitbox_edits = Vec::new();
        let mut mouse_edits = Vec::new();
        let mut prepaint_state_edits = Vec::new();
        let mut paint_state_edits = Vec::new();
        let mut text_edits: [[Vec<(Range<usize>, Range<usize>)>; 2]; 2] =
            std::array::from_fn(|_| std::array::from_fn(|_| Vec::new()));
        let mut all_domain_edits = Vec::with_capacity(boundaries.len());
        // Both native structural streams have identical edit ordinals,
        // even when individual row owner counts differ between domains.
        let mut structural_edits = SmallVec::<[Range<usize>; 4]>::new();
        for boundary in &boundaries {
            let structural_start = slot_edits.len();
            let key = boundary.key;
            let membership = &boundary.membership;
            let old_range = boundary.binding.captured.clone();
            let new_range = membership.captured.clone();
            // The left and right gaps are independent native stream edits.
            // A jump with no retained intersection replaces the domain once.
            let kept = &membership.delta.kept;
            let mut groups = SmallVec::<[(Range<usize>, Range<usize>); 2]>::new();
            if kept.is_empty() {
                groups.push((old_range.clone(), new_range.clone()));
            } else {
                groups.push((old_range.start..kept.start, new_range.start..kept.start));
                groups.push((kept.end..old_range.end, kept.end..new_range.end));
            }
            let mut domain_edits = RowDomainEdits {
                scene: scene_edits.len()..0,
                dispatch: dispatch_edits.len()..0,
                hitboxes: hitbox_edits.len()..0,
                mouse: mouse_edits.len()..0,
                states: [prepaint_state_edits.len()..0, paint_state_edits.len()..0],
                text: std::array::from_fn(|phase| std::array::from_fn(|stream| text_edits[phase][stream].len()..0)),
            };
            let old_dispatch_at = |row: usize| -> Option<usize> {
                if row == old_range.end { Some(boundary.dispatch.end) }
                else { Some(old.scroll_rows.rows.get(&(key, row))?.dispatch_span(old)?.start) }
            };
            let old_hitbox_at = |row: usize| -> Option<usize> {
                if row == old_range.end { Some(boundary.hitboxes.end) }
                else { Some(old.scroll_rows.rows.get(&(key, row))?.hitbox_span(old)?.start) }
            };
            let old_mouse_at = |row: usize| -> Option<usize> {
                if row == old_range.end { Some(boundary.mouse.end) }
                else { Some(old.scroll_rows.rows.get(&(key, row))?.mouse_span(old)?.start) }
            };
            for (retired, entered) in groups {
                if retired.is_empty() && entered.is_empty() { continue; }
                let start = boundary.scene.start.checked_add(retired.start.checked_sub(old_range.start)?)?;
                let end = start.checked_add(retired.len())?;
                let old_dispatch = old_dispatch_at(retired.start)?..old_dispatch_at(retired.end)?;
                let old_hitboxes = old_hitbox_at(retired.start)?..old_hitbox_at(retired.end)?;
                let (new_scene, new_dispatch, new_hitboxes) = if entered.is_empty() {
                    (0..0, 0..0, 0..0)
                } else {
                    let first = fresh.scroll_rows.rows.get(&(key, entered.start))?;
                    let last = fresh.scroll_rows.rows.get(&(key, entered.end - 1))?;
                    (first.paint.scene_range(fresh.scene())?.start..last.paint.scene_range(fresh.scene())?.end,
                        first.dispatch_span(fresh)?.start..last.dispatch_span(fresh)?.end,
                        first.hitbox_span(fresh)?.start..last.hitbox_span(fresh)?.end)
                };
                if let Some((slots, fragments, offsets)) = &boundary.leaf_slots {
                    let start = *offsets.get(retired.start.checked_sub(old_range.start)?)?;
                    let end = *offsets.get(retired.end.checked_sub(old_range.start)?)?;
                    let fresh_range = if entered.is_empty() { 0..0 } else {
                        *fresh_owner_offsets.get(new_scene.start)?
                            ..*fresh_owner_offsets.get(new_scene.end)?
                    };
                    let span = |base: usize| -> Option<Range<usize>> {
                        Some(base.checked_add(start)?..base.checked_add(end)?)
                    };
                    slot_edits.push((span(slots.start)?, fresh_range.clone()));
                    fragment_edits.push((span(fragments.start)?, fresh_range));
                }
                scene_edits.push((start..end, new_scene));
                dispatch_edits.push((old_dispatch, new_dispatch));
                if !old_hitboxes.is_empty() || !new_hitboxes.is_empty() {
                    hitbox_edits.push((old_hitboxes, new_hitboxes));
                }
                let retired_mouse = old_mouse_at(retired.start)?..old_mouse_at(retired.end)?;
                let entered_mouse = if entered.is_empty() { 0..0 } else {
                    fresh.scroll_rows.rows.get(&(key, entered.start))?.mouse_span(fresh)?.start
                        ..fresh.scroll_rows.rows.get(&(key, entered.end - 1))?.mouse_span(fresh)?.end
                };
                if !retired_mouse.is_empty() || !entered_mouse.is_empty() {
                    mouse_edits.push((retired_mouse, entered_mouse));
                }
                for (paint, edits, domain) in [
                    (false, &mut prepaint_state_edits, &boundary.prepaint_states),
                    (true, &mut paint_state_edits, &boundary.paint_states),
                ] {
                    let at = |row: usize| -> Option<usize> {
                        if row == old_range.end { Some(domain.end) }
                        else { Some(old.scroll_rows.rows.get(&(key, row))?.state_span(paint, old)?.start) }
                    };
                    let old_states = at(retired.start)?..at(retired.end)?;
                    let new_states = if entered.is_empty() { 0..0 } else {
                        fresh.scroll_rows.rows.get(&(key, entered.start))?.state_span(paint, fresh)?.start
                            ..fresh.scroll_rows.rows.get(&(key, entered.end - 1))?.state_span(paint, fresh)?.end
                    };
                    if !old_states.is_empty() || !new_states.is_empty() {
                        edits.push((old_states, new_states));
                    }
                }
                for (phase, streams) in text_edits.iter_mut().enumerate() {
                    for (stream, edits) in streams.iter_mut().enumerate() {
                        let at = |row: usize| -> Option<usize> {
                            if row == old_range.end { Some(boundary.text.spans[phase][stream].end) }
                            else { Some(old.scroll_rows.rows.get(&(key, row))?.text_spans(phase == 1, generation, self.text_system.text_accesses(TextAccessSource::Committed))?[stream].start) }
                        };
                        let retired_text = at(retired.start)?..at(retired.end)?;
                        let entering_text = if entered.is_empty() { 0..0 } else {
                            fresh.scroll_rows.rows.get(&(key, entered.start))?.text_spans(phase == 1, generation, self.text_system.text_accesses(TextAccessSource::Current))?[stream].start
                                ..fresh.scroll_rows.rows.get(&(key, entered.end - 1))?.text_spans(phase == 1, generation, self.text_system.text_accesses(TextAccessSource::Current))?[stream].end
                        };
                        if !retired_text.is_empty() || !entering_text.is_empty() {
                            edits.push((retired_text, entering_text));
                        }
                    }
                }
            }

            domain_edits.scene.end = scene_edits.len();
            domain_edits.dispatch.end = dispatch_edits.len();
            domain_edits.hitboxes.end = hitbox_edits.len();
            domain_edits.mouse.end = mouse_edits.len();
            domain_edits.states[0].end = prepaint_state_edits.len();
            domain_edits.states[1].end = paint_state_edits.len();
            for (phase, streams) in text_edits.iter().enumerate() {
                for (stream, edits) in streams.iter().enumerate() {
                    domain_edits.text[phase][stream].end = edits.len();
                }
            }

            all_domain_edits.push(domain_edits);
            if structural_leaf {
                if slot_edits.len() != fragment_edits.len() { return None; }
                structural_edits.push(structural_start..slot_edits.len());
            }
        }

        self.next_frame.painter.finish();
        self.next_frame.dispatch_tree.freeze();
        self.next_frame.hitboxes.freeze();
        self.next_frame.accessed_element_states.freeze();
        let old = &self.rendered_frame;
        let fresh = &self.next_frame;
        let scene = RecordSplicePlan::new(old.scene().len(), fresh.scene().len(), &scene_edits)?;
        let dispatch = RecordSplicePlan::new(old.dispatch_tree.len(), fresh.dispatch_tree.len(), &dispatch_edits)?;
        let hitboxes = RecordSplicePlan::new(old.hitboxes.len(), fresh.hitboxes.len(), &hitbox_edits)?;
        let state_split = prepaint_state_edits.len();
        prepaint_state_edits.extend(paint_state_edits);
        let states = RecordSplicePlan::new(old.accessed_element_states.len(), fresh.accessed_element_states.len(), &prepaint_state_edits)?;
        // Both state phases and the two text streams use explicitly
        // owned edit intervals, including empty domains at shared edges.
        let [[mut line_edits, mut wrapped_edits], [paint_line_edits, paint_wrapped_edits]] = text_edits;
        let line_split = line_edits.len();
        let wrapped_split = wrapped_edits.len();
        line_edits.extend(paint_line_edits);
        wrapped_edits.extend(paint_wrapped_edits);
        let (_, old_lines, old_wrapped) = committed_text.components();
        let (_, fresh_lines, fresh_wrapped) = current_text.components();
        let lines = RecordSplicePlan::new(old_lines, fresh_lines, &line_edits)?;
        let wrapped = RecordSplicePlan::new(old_wrapped, fresh_wrapped, &wrapped_edits)?;
        let adopt_text = lines.edit_count() != 0 || wrapped.edit_count() != 0;
        if adopt_text {
            self.text_system.prepare_boundary_layouts(generation, &lines, &wrapped)?;
        }
        // All projected persistent ranges below capture from the exact
        // candidate log, not from the old or independently built ranks.
        let text = self.text_system.text_accesses(if adopt_text {
            TextAccessSource::Prepared
        } else { TextAccessSource::Committed });
        let text_plans = [&lines, &wrapped];
        let text_splits = [line_split, wrapped_split];
        for domain in &mut all_domain_edits {
            domain.shift_paint(state_split, text_splits)?;
        }
        let mouse = RecordSplicePlan::new(old.mouse_listeners.len(), fresh.mouse_listeners.len(), &mouse_edits)?;
        let ime = RecordSplicePlan::new(old.input_handlers.len(), 0, &[])?;
        let maps = BoundaryIndexSplices {
            scene: &scene, dispatch: &dispatch, hitboxes: &hitboxes, states: &states,
            state_prepaint_edits: Some(state_split), mouse: &mouse, ime: &ime,
            text: Some((generation, &lines, &wrapped)), text_prepaint_edits: Some((line_split, wrapped_split)),
        };
        let mut attachments = Vec::new();
        for (_, builder, anchor, _, _) in &scratch {
            if let Some(anchor) = *anchor {
                attachments.push((Some(anchor), old.dispatch_tree.resolve_node_identity(builder.dispatch_parent)?));
            }
        }
        let input_domains: Vec<_> = boundaries.iter().zip(&all_domain_edits).map(|(boundary, edits)|
            super::frame::RowInputDomain {
                owner: boundary.key, hitboxes: boundary.hitboxes.clone(), edits: edits.hitboxes.clone(),
            }).collect();
        let mut candidate = old.prepare_boundary_records_under(
            fresh, &scene_edits, &hitboxes, &states, &dispatch,
            &attachments, &mouse, &ime, opaque, &input_domains,
        )?;
        let scroll_view_updates = old.scroll_views.prepare_boundary(old, &maps, moves, &candidate, text)?;
        // Callback admission certified that every mounted occurrence
        // survives. Stage only the reads owned by this placement lease.
        for boundary in &boundaries {
            candidate.callbacks.acknowledge_mounted_source(
                old, boundary.mounted_source, boundary.binding.owner, &boundary.membership.version,
            )?;
        }

        let mut damage: Option<Bounds<crate::ScaledPixels>> = None;
        let mut view_domains = Vec::with_capacity(boundaries.len());
        let mut updates = Vec::new();
        let mut moved_rows = Vec::new();
        let mut placements = Vec::new();
        let mut bindings = Vec::with_capacity(boundaries.len());
        let mut retired_keys = Vec::new();
        for (((boundary, (mut binding, builder, _, _, _)), domain_edits), entered) in
            boundaries.iter().zip(scratch).zip(all_domain_edits).zip(entered_claim_domains)
        {
            let mut domain_damage: Option<Bounds<crate::ScaledPixels>> = None;
            let mut include_damage = |bounds: Bounds<crate::ScaledPixels>| {
                if !bounds.is_empty() { domain_damage = Some(domain_damage.map_or(bounds, |old| old.union(&bounds))); }
            };
            let key = boundary.key;
            let membership = &boundary.membership;
            let old_range = boundary.binding.captured.clone();
            let new_range = binding.captured.clone();
            let viewport = builder.context.inherited.visual_content_mask;
            let prepaint_state_domain = states.enclosing_edit_span(boundary.prepaint_states.clone(), domain_edits.states[0].clone())?;
            let paint_state_domain = states.enclosing_edit_span(boundary.paint_states.clone(), domain_edits.states[1].clone())?;
            let mut text_targets = boundary.text.spans.clone();
            for (phase, streams) in text_targets.iter_mut().enumerate() {
                for (stream, target) in streams.iter_mut().enumerate() {
                    *target = text_plans[stream].enclosing_edit_span(target.clone(), domain_edits.text[phase][stream].clone())?;
                }
            }
            let scene_domain = scene.enclosing_edit_span(boundary.scene.clone(), domain_edits.scene.clone())?;
            let dispatch_domain = dispatch.enclosing_edit_span(boundary.dispatch.clone(), domain_edits.dispatch.clone())?;
            if scene_domain.len() != new_range.len() { return None; }
            let mut dispatch_cursor = dispatch_domain.start;
            for marker in boundary.scene.clone() {
                let Some(crate::scene::PaintOperationRef::DeferredScroll(row)) = old.scene().paint_operations.view(marker)
                else { return None; };
                include_damage(row.visual_bounds());
            }
            moved_rows.try_reserve(new_range.len()).ok()?;
            updates.try_reserve(membership.delta.entered.iter().map(Range::len).sum()).ok()?;
            // The rows own every record in the old contiguous hitbox domain.
            // This explicit cursor resolves even zero-length row checkpoints.
            let hitbox_domain = hitboxes.enclosing_edit_span(boundary.hitboxes.clone(), domain_edits.hitboxes.clone())?;
            let mut hitbox_cursor = hitbox_domain.start;
            let mouse_domain = mouse.enclosing_edit_span(boundary.mouse.clone(), domain_edits.mouse.clone())?;
            let mut mouse_cursor = mouse_domain.start;
            let mut prepaint_state_cursor = prepaint_state_domain.start;
            let mut paint_state_cursor = paint_state_domain.start;
            let mut text_cursors = text_targets.clone().map(|streams| streams.map(|span| span.start));
            for row in new_range.clone() {
                let row_key = (key, row);
                let entering = !old_range.contains(&row);
                let record = if entering { fresh.scroll_rows.rows.get(&row_key)? }
                    else { old.scroll_rows.rows.get(&row_key)? };
                let source_scene = record.paint.scene_range(if entering { fresh.scene() } else { old.scene() })?;
                let source_dispatch = record.dispatch_span(if entering { fresh } else { old })?;
                let (marker, node_span) = if entering {
                    (scene.replacement_span(source_scene)?.start, dispatch.replacement_span(source_dispatch)?)
                } else {
                    (scene.retained_range(source_scene)?.start, dispatch.retained_range(source_dispatch)?)
                };
                if marker != scene_domain.start.checked_add(row.checked_sub(new_range.start)?)?
                    || node_span.start != dispatch_cursor { return None; }
                dispatch_cursor = node_span.end;
                let origin = binding.origin(row, membership.sampled, record.prepaint.origin);
                let delta = record.content.translation(origin, scale)?;
                let target = if binding.buffered() {
                    ScrollPaintTarget::BufferedRow { visible: membership.visible.contains(&row) }
                } else { ScrollPaintTarget::Row };
                let placement = target.placement(&record.content, viewport, scale, delta)?;
                let Some(crate::scene::PaintOperationRef::DeferredScroll(previous)) =
                    candidate.paint.scene.paint_operations.view(marker) else { return None; };
                include_damage(placement.visual_bounds());
                if !placement.same_paint(previous) {
                    if entering { return None; }
                    placements.push((marker, placement));
                }
                let fresh_claims = if entering {
                    let (root, local) = record.prepaint.layout_claims.as_ref()?;
                    Some((*root, self.layout_engine.as_ref()?.detached_boundary_row_claims(*root, local)?))
                } else { None };
                let source_hitboxes = record.hitbox_span(if entering { fresh } else { old })?;
                let next_hitboxes = hitbox_cursor..hitbox_cursor.checked_add(source_hitboxes.len())?;
                if !source_hitboxes.is_empty() {
                    let projected = if entering { hitboxes.replacement_span(source_hitboxes)? }
                        else { hitboxes.retained_range(source_hitboxes)? };
                    if projected != next_hitboxes { return None; }
                    if !entering {
                        candidate.hitboxes.translate_committed(next_hitboxes.clone(), origin - record.prepaint.origin);
                    }
                }
                hitbox_cursor = next_hitboxes.end;
                let mut start = boundary.prepaint_base.clone();
                let mut end = start.clone();
                start.hitboxes_index = next_hitboxes.start;
                end.hitboxes_index = next_hitboxes.end;
                let project_states = |paint: bool, cursor: &mut usize| -> Option<Range<usize>> {
                    let source = record.state_span(paint, if entering { fresh } else { old })?;
                    let target = *cursor..cursor.checked_add(source.len())?;
                    if !source.is_empty() {
                        let mapped = if entering { states.replacement_span(source)? }
                            else { states.retained_range(source)? };
                        if mapped != target { return None; }
                    }
                    *cursor = target.end;
                    Some(target)
                };
                let prepaint_states = project_states(false, &mut prepaint_state_cursor)?;
                let paint_states = project_states(true, &mut paint_state_cursor)?;
                start.accessed_element_states_index = prepaint_states.start;
                end.accessed_element_states_index = prepaint_states.end;
                start.dispatch_tree_index = node_span.start;
                end.dispatch_tree_index = node_span.end;
                let mut paint_start = boundary.paint_base.clone();
                let mut paint_end = paint_start.clone();
                paint_start.scene_index = marker;
                paint_end.scene_index = marker.checked_add(1)?;
                let source_mouse = record.mouse_span(if entering { fresh } else { old })?;
                let target_mouse = mouse_cursor..mouse_cursor.checked_add(source_mouse.len())?;
                if !source_mouse.is_empty() {
                    let projected = if entering { mouse.replacement_span(source_mouse)? }
                        else { mouse.retained_range(source_mouse)? };
                    if projected != target_mouse { return None; }
                }
                paint_start.mouse_listeners_index = target_mouse.start;
                paint_end.mouse_listeners_index = target_mouse.end;
                mouse_cursor = target_mouse.end;
                paint_start.accessed_element_states_index = paint_states.start;
                paint_end.accessed_element_states_index = paint_states.end;
                let mut project_text = |phase: usize| -> Option<Range<super::LineLayoutIndex>> {
                    let sources = record.text_spans(phase == 1, generation, text.with_source(if entering { TextAccessSource::Current } else { TextAccessSource::Committed }))?;
                    let mut target = [0..0, 0..0];
                    for (stream, source) in sources.into_iter().enumerate() {
                        let cursor = &mut text_cursors[phase][stream];
                        let next = *cursor..cursor.checked_add(source.len())?;
                        if !source.is_empty() {
                            let plan = text_plans[stream];
                            let mapped = if entering { plan.replacement_span(source)? }
                                else { plan.retained_range(source)? };
                            if mapped != next { return None; }
                        }
                        *cursor = next.end;
                        target[stream] = next;
                    }
                    Some(super::LineLayoutIndex::from_components(generation, target[0].start, target[1].start)
                        ..super::LineLayoutIndex::from_components(generation, target[0].end, target[1].end))
                };
                let prepaint_text = project_text(0)?;
                let paint_text = project_text(1)?;
                start.line_layout_index = prepaint_text.start;
                end.line_layout_index = prepaint_text.end;
                paint_start.line_layout_index = paint_text.start;
                paint_end.line_layout_index = paint_text.end;
                let (prepaint, paint) = record.phase_delta(old, &candidate, text, entering,
                    start..end, paint_start..paint_end)?;
                // Nonstructural retained rows keep their reservation
                // regardless of which phase or origin changed. For a
                // structural row, defer physical slot adoption until the
                // native owner splice can certify the retained identities.
                let view_slots = if entering || (structural_leaf && record.prepaint.view_slots.is_some()) {
                    Some(record.view_slot_range(if entering { fresh } else { old })?)
                } else { None };
                if prepaint.is_some() || paint.is_some() || view_slots.is_some() {
                    updates.push(BoundaryRowUpdate { key: row_key, origin, prepaint,
                        paint, view_slots, fresh_claims });
                } else if origin != record.prepaint.origin {
                    // A position change does not own a new phase or slot
                    // descriptor. Publish only the native row origin.
                    moved_rows.push((row_key, origin));
                }
            }
            if dispatch_cursor != dispatch_domain.end || hitbox_cursor != hitbox_domain.end || mouse_cursor != mouse_domain.end
                || prepaint_state_cursor != prepaint_state_domain.end || paint_state_cursor != paint_state_domain.end
            { return None; }
            if text_cursors != text_targets.clone().map(|streams| streams.map(|span| span.end)) { return None; }
            let parent_index = old.dispatch_tree.resolve_node_identity(builder.dispatch_parent)?.0;
            let mapped_parent = dispatch.retained_range(parent_index..parent_index.checked_add(1)?)?.start;
            if candidate.dispatch.tree().resolve_node_identity(builder.dispatch_parent)?.0 != mapped_parent {
                return None;
            }
            retired_keys.extend(membership.delta.exited.iter().cloned().flatten().map(|row| (key, row)));
            let membership_slot = old.scroll_rows.membership.single_run(key)?.0;
            let domain_damage = domain_damage?;
            damage = Some(damage.map_or(domain_damage, |old| old.union(&domain_damage)));
            view_domains.push(super::view_retention::BoundaryViewDomain {
                owner: binding.owner, edits: domain_edits, entered,
                retired: boundary.retired_claims.iter().flat_map(|(_, claims)| claims.prepaint_blocks().iter().cloned()).collect(),
                damage: domain_damage,
            });
            bindings.push((key, membership_slot, binding));
        }
        let damage = damage?;
        for movement in moves {
            placements.push(movement.prepare_records(old, &mut candidate, &maps)?);
        }
        // Stable visible Entity rows do not change View Slot or Fragment
        // membership. Their markers follow the same structural edit map;
        // fragment positions stay valid until the common lease is consumed.
        for row in &mut stable_rows {
            candidate.callbacks.acknowledge_mounted_source(old, row.mounted_source, row.owner, &row.version)?;
            for (marker, placement) in row.placements.drain(..) {
                let marker = scene.retained_range(marker..marker.checked_add(1)?)?.start;
                placements.push((marker, placement));
            }
        }
        if !moves.is_empty() || !stable_rows.is_empty() {
            placements.sort_unstable_by_key(|(marker, _)| *marker);
            if placements.windows(2).any(|pair| pair[0].0 == pair[1].0) { return None; }
        }
        if !placements.is_empty() {
            candidate.paint = candidate.paint.with_scroll_placements(&placements, opaque)?;
        }
        candidate.prepare_view_records(old, fresh, &maps, self.layout_engine.as_ref()?, &view_domains, structural_leaf, text)?;
        let retired = Vec::with_capacity(retired_keys.len());
        // All fallible work completes before consuming the placement
        // epoch. The native owners cannot change between these checks
        // and the swaps on the exclusive UI thread.
        let prepared_states = if states.edit_count() != 0 || !self.element_states.boundary_is_untouched() {
            let (removed, inserted) = old.accessed_element_states.edited_accesses(
                &fresh.accessed_element_states, &states)?;
            if removed.is_empty() && inserted.is_empty() && self.element_states.boundary_is_untouched() {
                None
            } else {
                Some(self.element_states.prepare_boundary_delta(
                    old.accessed_element_states.keys(0..old.accessed_element_states.len()),
                    removed.into_iter().flat_map(|range| old.accessed_element_states.keys(range)),
                    inserted.into_iter().flat_map(|range| fresh.accessed_element_states.keys(range)),
                )?)
            }
        } else { None };
        // These plans borrow no mutable Frame payload. Prepare the real
        // native slot/fragment adoption before consuming the common lease.
        let structural_plans = if structural_leaf {
            Some((
                RecordSplicePlan::new(old.view_retention_records.len(),
                    fresh.view_retention_records.len(), &slot_edits)?,
                RecordSplicePlan::new(old.retained_scene_segments.len(),
                    fresh.retained_scene_segments.len(), &fragment_edits)?,
            ))
        } else { None };
        let mut slot_ancestors = Vec::new();
        let mut enclosing_fragments = Vec::new();
        let mut leaf_bounds = Vec::new();
        if let Some((slot_plan, fragment_plan)) = &structural_plans {
            if structural_edits.len() != boundaries.len() || view_domains.len() != boundaries.len() {
                return None;
            }
            for ((boundary, edits), view_domain) in boundaries.iter().zip(&structural_edits).zip(&view_domains) {
                let (slots, fragments, offsets) = boundary.leaf_slots.as_ref()?;
                let owner = boundary.binding.owner;
                let path = old.dispatch_tree.view_path(owner);
                let mut ancestor_owners = path.clone();
                if !ancestor_owners.contains(&owner) { ancestor_owners.push(owner); }
                for index in old.structural_ancestor_slots(&ancestor_owners)? {
                    let record = old.view_retention_records.get(index)?.record.as_ref()?;
                    let nested = record.nested_span(index)?;
                    let descendants = record.scene_segments.resolve(&old.retained_scene_segments)?;
                    if nested.start > slots.start || nested.end < slots.end
                        || descendants.start > fragments.start || descendants.end < fragments.end
                    { return None; }
                    slot_ancestors.push((index, edits.clone()));
                }
                for entity in path.iter().copied().chain(
                    (!path.contains(&owner)).then_some(owner),
                ) {
                    if let Some(entry) = old.retained_scene_index.get(&entity) {
                        for index in entry.positions(&old.retained_scene_segments) {
                            let fragment = &old.retained_scene_segments[index];
                            let range = fragment.scene_range(old.scene())?;
                            if range.start <= boundary.scene.start && range.end >= boundary.scene.end
                            {
                                enclosing_fragments.push((index, view_domain.edits.scene.clone(), view_domain.damage));
                            }
                        }
                    }
                }
                let domain = fragment_plan.enclosing_edit_span(fragments.clone(), edits.clone())?;
                let slot_domain = slot_plan.enclosing_edit_span(slots.clone(), edits.clone())?;
                let scene_domain = scene.enclosing_edit_span(boundary.scene.clone(), view_domain.edits.scene.clone())?;
                let new_rows = boundary.membership.captured.clone();
                let old_rows = &boundary.binding.captured;
                if scene_domain.len() != new_rows.len() || domain.len() != slot_domain.len() {
                    return None;
                }
                let mut fragment_cursor = domain.start;
                let mut slot_cursor = slot_domain.start;
                for (marker, row) in scene_domain.zip(new_rows) {
                    let (next_slots, next_fragments, source_fragments, source_frame) = if old_rows.contains(&row) {
                        let index = row.checked_sub(old_rows.start)?;
                        let start = *offsets.get(index)?;
                        let end = *offsets.get(index.checked_add(1)?)?;
                        let source = fragments.start.checked_add(start)?..fragments.start.checked_add(end)?;
                        (
                            slot_plan.retained_range(slots.start.checked_add(start)?..slots.start.checked_add(end)?)?,
                            fragment_plan.retained_range(source.clone())?,
                            source, old,
                        )
                    } else {
                        let index = fresh.scroll_rows.rows.get(&(boundary.key, row))?.paint.scene_range(fresh.scene())?.start;
                        let start = *fresh_owner_offsets.get(index)?;
                        let end = *fresh_owner_offsets.get(index.checked_add(1)?)?;
                        (
                            slot_plan.replacement_span(start..end)?,
                            fragment_plan.replacement_span(start..end)?,
                            start..end, fresh,
                        )
                    };
                    if next_slots.start != slot_cursor || next_fragments.start != fragment_cursor
                        || next_slots.len() != next_fragments.len()
                    { return None; }
                    slot_cursor = next_slots.end;
                    fragment_cursor = next_fragments.end;
                    let Some(crate::scene::PaintOperationRef::DeferredScroll(placement)) =
                        candidate.paint.scene.paint_operations.view(marker) else { return None; };
                    if placement.visual_bounds().is_empty() { return None; }
                    let mut indices = next_fragments;
                    let mut source = source_fragments;
                    for (owner, bounds) in placement.captured_owner_bounds() {
                        let index = indices.next()?;
                        let previous = source_frame.retained_scene_segments.get(source.next()?)?;
                        if previous.entity_id != owner { return None; }
                        // A stable fragment retains its bounds and owner page
                        // proof; do not invalidate it with an identical write.
                        if previous.bounds != bounds {
                            leaf_bounds.push((index, bounds));
                        }
                    }
                    if indices.next().is_some() || source.next().is_some() { return None; }
                }
                if fragment_cursor != domain.end || slot_cursor != slot_domain.end { return None; }
            }
            // Shared ancestors own the union of their consecutive domain
            // edits, not the full batch. Publish each ancestor only once.
            coalesce_structural_ancestor_edits(&mut slot_ancestors, &mut enclosing_fragments)?;
        }
        let structure = if let Some((slot_plan, fragment_plan)) = &structural_plans {
            Some(super::view_retention::ViewStructureSplice::prepare(
                &mut self.rendered_frame, &self.next_frame, slot_plan, fragment_plan, &scene, &candidate.paint.scene,
                &slot_ancestors, &slot_ancestors, &enclosing_fragments,
            )?)
        } else { None };
        // A structural candidate certifies physical cut identities as
        // well as logical retained membership. Move the native run owners
        // out of the build sequence once, before sparse sibling admission.
        self.rendered_frame.scroll_rows.membership.prepare_native();
        let old = &self.rendered_frame;
        let committed = text.with_source(TextAccessSource::Committed);
        let slot_structure = structure.as_ref().zip(structural_plans.as_ref())
            .map(|(candidate, (slots, _))| (candidate, slots));
        // Every retained builder has an actual row-root parent edge.
        // The native dispatch splice preserves retained edges and node
        // identities. Sibling phase validation below proves the row
        // forest itself survives; no independent builder scan is needed.
        // Route changes carry both the retired and entering ancestor
        // paths. Scene edits and moved fragment bounds are checked in
        // committed coordinates, before any native owner is adopted.
        let mut invalidated_topologies = SmallVec::<[u64; 4]>::new();
        if structural_leaf || !stable_rows.is_empty() || !moves.is_empty() {
            let mut affected = SmallVec::<[u64; 8]>::new();
            let routes_known = candidate.dispatch.visit_changed_view_ancestors(
                &old.dispatch_tree, |owner| affected.push(owner.as_u64())).is_some();
            affected.sort_unstable();
            affected.dedup();
            let moved: SmallVec<[TopologyMovement; 4]> = stable_rows.iter()
                .map(|row| TopologyMovement { list: Some(row.key), scene: row.scene_span.clone() })
                .chain(moves.iter().map(|movement| TopologyMovement {
                    list: None, scene: movement.scene_span(),
                }))
                // A structural leaf transaction may also move retained
                // leaf fragment bounds outside its entered/exited gaps.
                // Its complete old captured domain owns those writes.
                .chain(boundaries.iter().filter(|boundary| boundary.leaf_slots.is_some())
                    .map(|boundary| TopologyMovement {
                        list: Some(boundary.key), scene: boundary.scene.clone(),
                    })).collect();
            let changes = TopologyChanges { scene: &scene, moved: &moved,
                owners: routes_known.then_some(affected.as_slice()) };
            old.scroll_rows.membership.visit_topology(
                // Do not certify cold row records just for topology.
                // Missing aggregates descend to existing binding proofs.
                |node| node.coverage.borrow().as_ref().is_some_and(|proof|
                    proof.preserves_topology(old, &changes)),
                |run| {
                    if let Some(binding) = old.scroll_rows.row_placements.get(&run.list)
                        && let Some(proof) = &binding.proof
                    {
                        let owner = binding.owner.as_u64();
                        if !proof.scope.resolve(old.scene()).is_some_and(|scope|
                            changes.preserves(scope, (owner, owner), Some(run.list)))
                        {
                            invalidated_topologies.push(run.list);
                        }
                    }
                    Some(())
                })?;
            invalidated_topologies.sort_unstable();
            invalidated_topologies.dedup();
            // A stable row's own moving leaf fragments were excluded
            // from its damage limit at admission. Other moves and
            // structural edits can revoke that certificate before
            // publication. A replaced binding already has no proof.
            for row in &mut stable_rows {
                let owner = row.owner.as_u64();
                row.cache_topology &= changes.preserves(row.scene_span.clone(),
                    (owner, owner), Some(row.key));
            }
        }
        let mut changed_slots: SmallVec<[usize; 4]> = bindings.iter()
            .map(|(_, slot, _)| *slot).collect();
        changed_slots.sort_unstable();
        changed_slots.dedup();
        old.scroll_rows.membership.visit_unpreserved(&changed_slots,
            |node| node.certificate(old, committed).is_some_and(|proof|
                proof.preserved(old, &candidate, &maps, text, slot_structure).is_some()),
            |run| {
            for row in run.start..run.end {
                let row_key = (run.list, row);
                let record = old.scroll_rows.rows.get(&row_key)?;
                let source_prepaint = record.prepaint.records.resolve(&old.accessed_element_states,
                    &old.hitboxes, &old.dispatch_tree, committed)?;
                let source_paint = record.paint.resolve(old.scene(), &old.accessed_element_states,
                    &old.mouse_listeners, &old.input_handlers, committed)?;
                let (prepaint, paint) = record.phase_delta(old, &candidate, text, false,
                    maps.retained_prepaint(&source_prepaint)?, maps.retained_paint(&source_paint)?)?;
                let view_slots = if let Some((structure, plan)) = slot_structure {
                    let range = record.view_slot_range(old)?;
                    (!range.is_empty() && !structure.preserves_row_slots(range.clone(), plan)).then_some(range)
                } else { None };
                if prepaint.is_some() || paint.is_some() || view_slots.is_some() {
                    updates.push(BoundaryRowUpdate {
                        key: row_key, origin: record.prepaint.origin, prepaint, paint,
                        view_slots, fresh_claims: None,
                    });
                }
            }
            Some(())
        })?;
        if let Some((slot_structure, slot_plan)) = slot_structure {
            for update in &mut updates {
                let Some(range) = update.view_slots.take() else { continue; };
                if range.is_empty() {
                    update.view_slots = update.fresh_claims.is_some().then_some(range);
                } else if update.fresh_claims.is_some() {
                    update.view_slots = Some(slot_plan.replacement_span(range)?);
                } else {
                    let target = slot_plan.retained_range(range.clone())?;
                    if !slot_structure.preserves_row_slots(range, slot_plan) {
                        update.view_slots = Some(target);
                    }
                }
            }
            // The relative reservations of kept rows often survive the
            // physical splice unchanged. Do not publish an empty record
            // update just because their logical slot rank moved.
            updates.retain(|update| {
                if update.prepaint.is_some() || update.paint.is_some() || update.view_slots.is_some()
                    || update.fresh_claims.is_some()
                { return true; }
                let record = &old.scroll_rows.rows[&update.key];
                if record.prepaint.origin != update.origin {
                    moved_rows.push((update.key, update.origin));
                }
                false
            });
        }
        let rows = BoundaryRowAdoption {
            bindings, invalidated_topologies, moved_rows, updates, retired_keys, retired,
        };
        self.rendered_frame.scroll_rows.rows.try_reserve(entered_count).ok()?;
        if !self.global_ids.borrow().can_finish_partial_frame()
            || boundaries.iter().any(|boundary| {
                boundary.sample_read.status() != crate::StateReadStatus::Unchanged
                    || !boundary.binding.measurement_unchanged(&self.invalidator, self.text_system.font_generation())
            })
            || self.rendered_frame.scene().revision != source_revision
            || !self.rendered_frame.scroll_views.boundary_samples_unchanged(moves)
            || stable_rows.iter().any(|row| row.sample_read.status() != crate::StateReadStatus::Unchanged)
            || self.focus != self.rendered_frame.focus
            || self.viewport_epoch != self.committed_epoch
            || self.scale_factor != self.committed_scale_factor
            || self.force_full_redraw.get() || self.force_view_cache_refresh
        { return None; }
        self.layout_engine.as_mut()?.prepare_detached_boundary_commit()?;
        if structural_leaf && state_cursor.visit_since(0, |_| {}).is_none() {
            return None;
        }
        if !self.text_system.boundary_layouts_ready(generation, adopt_text) { return None; }
        // Entering-row callbacks may mutate another mounted source. Re-poll
        // the same native cursor before consuming the placement lease.
        let mut sources: SmallVec<[usize; 4]> = boundaries.iter()
            .map(|boundary| boundary.mounted_source)
            .chain(moves.iter().map(|movement| movement.mounted_source()))
            .chain(stable_rows.iter().map(|row| row.mounted_source)).collect();
        if !super::scroll_views::complete_placement_sources(
            &mut sources, &self.changed_mounted_scroll_sources(),
        ) { return None; }
        if !self.invalidator.commit_placement(epoch, owners) { return None; }
        self.layout_engine.as_mut().expect("validated layout engine").commit_detached_boundary()
            .expect("reserved detached layout commit");
        let retired_states = prepared_states.map_or_else(Vec::new, |prepared| self.element_states.commit_boundary(prepared));
        if !prepared_reads.is_empty() {
            let retired_entities = self.invalidator.commit_boundary_row_reads_batch(prepared_reads);
            cx.unregister_boundary_entities(self.handle, &retired_entities);
            cx.register_boundary_entities(self.handle, self.invalidator.clone(), &reads.entities);
        }
        let paint = candidate.paint.clone();
        let mut retired_records = candidate.adopt(&mut self.rendered_frame, &mut self.next_frame)
            .expect("validated exclusive Frame adoption");
        if let Some(structure) = structure {
            retired_records.structure = Some(structure.adopt(&mut self.rendered_frame, &mut self.next_frame));
            for (index, bounds) in leaf_bounds {
                self.rendered_frame.retained_scene_segments[index].bounds = bounds;
            }
        }
        self.rendered_frame.scroll_views.adopt_boundary(scroll_view_updates);
        for movement in moves { movement.adopt(&mut self.rendered_frame); }
        let retired_rows = rows.adopt(&mut self.rendered_frame.scroll_rows,
            &mut self.next_frame.scroll_rows, &self.rendered_frame.view_retention_records,
            self.invalidator.row_notification_epoch());
        for row in stable_rows {
            row.commit(&mut self.rendered_frame);
        }
        // The callback candidate certified the same mounted source sequence.
        // Its listener positions can change, but the routing identity and
        // source ordinal cannot; retain the native mutation cursor and index.
        self.global_ids.get_mut().finish_partial_frame();
        if adopt_text { self.text_system.commit_boundary_layouts(); }
        Some((paint, damage, retired_records, retired_rows, retired_states))
    }

    /// This runs only after the common position-transaction admission.
    /// Do not execute any application callback until native ownership of
    /// the old domain and all retired rows has been certified.
    fn prepare_static_uniform_boundaries(
        &self, cx: &App, epoch: super::lifecycle::PlacementEpoch, owners: &[crate::EntityId],
        moves: &[super::scroll_views::BoundaryScrollMove],
        stable_rows: &mut SmallVec<[RowPlacementCandidate; 1]>,
    ) -> Option<Vec<StaticUniformBoundary>> {
        let frame = &self.rendered_frame;
        if !self.scroll_hover_deadline_active(cx) { return None; }
        let mut boundaries = Vec::new();
        let changed = self.changed_mounted_scroll_sources();
        let exact = self.mounted_scroll_routing.borrow().exact_bindings();
        for &(mounted_source, source) in &changed {
            if moves.iter().any(|movement| movement.mounted_source() == mounted_source) { continue; }
            let mut candidates = frame.scroll_rows.placement_bindings(exact, std::iter::once(source))
                .filter_map(|(key, binding)| {
                if !owners.contains(&binding.owner) { return None; }
                let membership = binding.transaction_membership()?;
                source.changed_for(binding.owner, &membership.version).then_some((key, binding, membership))
            });
            if let Some((key, binding, membership)) = candidates.next() {
                if candidates.next().is_some() || boundaries.iter().any(|boundary: &StaticUniformBoundary| boundary.key == key) {
                    return None;
                }
                boundaries.push(self.prepare_static_uniform_domain(epoch, key, binding, membership, mounted_source)?);
                continue;
            }
            // The existing non-buffered Entity placement path can
            // participate without asking an opaque row factory to run.
            // Any membership change, input geometry or missing marker
            // still rejects the entire mixed transaction.
            let mut candidates = frame.scroll_rows.placement_bindings(exact, std::iter::once(source))
                .filter_map(|(key, binding)| {
                if !owners.contains(&binding.owner) || binding.buffered()
                    || binding.row_revision.is_none() { return None; }
                let (sampled, version, visible) = binding.sample()?;
                if sampled == binding.sampled || !source.changed_for(binding.owner, &version) { return None; }
                Some((key, binding, sampled, version, visible))
            });
            let (key, binding, sampled, version, visible) = candidates.next()?;
            if candidates.next().is_some() { return None; }
            let row = self.prepare_row_placement(
                cx, epoch, key, binding, sampled, version, visible, &changed, frame.published_paint_ref()?,
            ).ok()?;
            if row.mounted_source != mounted_source || row.stale_input || !row.input_moves.is_empty()
                || row.entity_damage.len() < binding.captured.len()
                || stable_rows.iter().any(|other| other.key == key)
            { return None; }
            stable_rows.push(row);
        }
        // Compose disjoint visible Entity domains with distinct owners.
        // Mixed structural/buffered/direct/stable-only batches and multiple
        // lists sharing one dependency owner still require separate proofs.
        if boundaries.iter().any(|boundary| boundary.leaf_slots.is_some())
            && (boundaries.iter().any(|boundary| boundary.leaf_slots.is_none())
                || boundaries.len() != owners.len()
                || !moves.is_empty() || !stable_rows.is_empty())
        { return None; }
        // Stable-only batches use the ordinary placement fast path.
        if !boundaries.iter().any(|boundary| boundary.membership.captured != boundary.binding.captured)
            || owners.iter().any(|owner|
                !boundaries.iter().any(|boundary| boundary.binding.owner == *owner)
                    && !moves.iter().any(|movement| movement.owner == *owner)
                    && !stable_rows.iter().any(|row| row.owner == *owner))
        { return None; }
        // Scratch follows committed scene order. Reject domains whose
        // native streams require a different order or overlap.
        boundaries.sort_unstable_by_key(|boundary| boundary.scene.start);
        for pair in boundaries.windows(2) {
            let [a, b] = pair else { unreachable!() };
            if a.scene.end > b.scene.start || a.dispatch.end > b.dispatch.start
                || a.leaf_slots.as_ref().zip(b.leaf_slots.as_ref()).is_some_and(
                    |((a_slots, a_fragments, _), (b_slots, b_fragments, _))|
                        a_slots.end > b_slots.start || a_fragments.end > b_fragments.start)
                || a.hitboxes.end > b.hitboxes.start || a.mouse.end > b.mouse.start
                || a.prepaint_states.end > b.prepaint_states.start || a.paint_states.end > b.paint_states.start
                || (0..2).any(|phase| (0..2).any(|stream|
                    a.text.spans[phase][stream].end > b.text.spans[phase][stream].start))
            { return None; }
        }
        for (index, current) in boundaries.iter().enumerate() {
            let bounds = current.binding.builder.as_ref()?.row_mask.bounds;
            if moves.iter().any(|movement| !movement.disjoint_from(
                &current.scene, &current.hitboxes, bounds.scale(self.scale_factor()),
            )) { return None; }
            if boundaries[..index].iter().any(|other|
                other.binding.builder.as_ref().is_some_and(|builder| !builder.row_mask.bounds.intersect(&bounds).is_empty()))
            { return None; }
        }
        for (index, row) in stable_rows.iter().enumerate() {
            let overlaps = |span: &Range<usize>| {
                span.start < row.scene_span.end && row.scene_span.start < span.end
            };
            if boundaries.iter().any(|boundary| {
                overlaps(&boundary.scene) || boundary.binding.builder.as_ref().is_none_or(|builder|
                    !row.damage.intersect(&builder.row_mask.bounds.scale(self.scale_factor())).is_empty())
            }) || stable_rows[..index].iter().any(|other|
                overlaps(&other.scene_span) || !row.damage.intersect(&other.damage).is_empty())
                || moves.iter().any(|movement|
                    !movement.disjoint_from(&row.scene_span, &(0..0), row.damage))
            { return None; }
        }
        Some(boundaries)
    }

    fn prepare_static_uniform_domain(
        &self, epoch: super::lifecycle::PlacementEpoch, key: u64,
        binding: &RowPlacementBinding, membership: UniformBoundaryMembership, mounted_source: usize,
    ) -> Option<StaticUniformBoundary> {
        let frame = &self.rendered_frame;
        let rows = &frame.scroll_rows;
        let builder = binding.builder.as_ref()?;
        if binding.revision != epoch.content
            || binding.row_revision.is_none() || builder.paint_context.is_none()
            || !matches!(&binding.source, RowPlacementSource::Uniform { .. })
            || !binding.measurement_unchanged(&self.invalidator, self.text_system.font_generation())
            || rows.membership.single_run(key)?.1 != (RowRun {
                list: key, start: binding.captured.start, end: binding.captured.end,
            })
        {
            return None;
        }
        let sample_read = StateRead::new(&membership.version);
        let first = rows.rows.get(&(key, binding.captured.start))?;
        let committed_text = self.text_system.committed_layout_index()?;
        let generation = committed_text.components().0;
        let mut text = RowTextDomain::at_start(first, generation, self.text_system.text_accesses(TextAccessSource::Committed))?;
        let (prepaint_base, paint_base, scene_start) = first.static_boundary_checkpoints(frame)?;
        let dispatch_start = first.dispatch_span(frame)?.start;
        let hitbox_start = first.hitbox_span(frame)?.start;
        let mouse_start = first.mouse_span(frame)?.start;
        let prepaint_state_start = first.state_span(false, frame)?.start;
        let paint_state_start = first.state_span(true, frame)?.start;
        if frame.dispatch_tree.resolve_node_identity(builder.dispatch_parent)?.0 >= dispatch_start { return None; }
        let scale = self.scale_factor();
        let viewport = builder.context.inherited.visual_content_mask;
        let mut dispatch_end = dispatch_start;
        let mut hitbox_end = hitbox_start;
        let mut mouse_end = mouse_start;
        let mut prepaint_state_end = prepaint_state_start;
        let mut paint_state_end = paint_state_start;
        let mut retired_claims = Vec::new();
        let mut leaf_slots: Option<(Range<usize>, Range<usize>, Vec<usize>)> = None;
        let leaf = !binding.buffered();
        if leaf && (!experimental_row_boundary_enabled() || binding.measurement().is_some()) { return None; }
        for (index, row) in binding.captured.clone().enumerate() {
            let record = rows.rows.get(&(key, row))?;
            let marker = scene_start.checked_add(index)?;
            let span = record.dispatch_span(frame)?;
            let (row_prepaint, row_paint, row_marker) = record.static_boundary_checkpoints(frame)?;
            if row_prepaint != prepaint_base || row_paint != paint_base
                || !Rc::ptr_eq(&record.context, &builder.context) && *record.context != *builder.context
                || record.revision != epoch.content
                || binding.row_revision.as_ref()?(row) != record.prepaint.row_revision
                || record.prepaint.origin != binding.origin(row, binding.sampled, record.prepaint.origin)
                || !record.boundary_dependencies_unchanged(&self.invalidator, leaf)
                || row_marker != marker
                || span.start != dispatch_end
                || !frame.dispatch_tree.row_parent_matches(span.clone(), builder.dispatch_parent)
                || (!leaf && !frame.dispatch_tree.inert_row_range(span.clone()))
            {
                return None;
            }
            if leaf {
                let (owners, row_slots, row_fragments) = record.captured_coordinates(frame)?;
                if let Some((slots, fragments, offsets)) = &mut leaf_slots {
                    if slots.end != row_slots.start || fragments.end != row_fragments.start {
                        return None;
                    }
                    let end = offsets.last()?.checked_add(owners.len())?;
                    offsets.push(end);
                    slots.end = row_slots.end;
                    fragments.end = row_fragments.end;
                } else {
                    leaf_slots = Some((row_slots, row_fragments, vec![0, owners.len()]));
                }
            }
            let Some(crate::scene::PaintOperationRef::DeferredScroll(old)) = frame.scene().paint_operations.view(marker)
            else { return None; };
            let delta = record.content.translation(record.prepaint.origin, scale)?;
            let target = if leaf { ScrollPaintTarget::Row } else {
                ScrollPaintTarget::BufferedRow { visible: binding.visible.contains(&row) }
            };
            let expected = target.placement(&record.content, viewport, scale, delta)?;
            if !old.same_paint(&expected) { return None; }
            let input = record.hitbox_span(frame)?;
            if input.start != hitbox_end || !frame.hitboxes.contains(&input)
                || frame.hitboxes.slices(input.clone()).any(|(slice, _)| {
                    slice.iter().any(|hitbox| hitbox.content_mask != viewport)
                })
            { return None; }
            hitbox_end = input.end;
            let mouse = record.mouse_span(frame)?;
            if mouse.start != mouse_end || !record.boundary_mouse_is_safe(frame) { return None; }
            mouse_end = mouse.end;
            let prepaint_states = record.state_span(false, frame)?;
            let paint_states = record.state_span(true, frame)?;
            if prepaint_states.start != prepaint_state_end || paint_states.start != paint_state_end
                || !frame.accessed_element_states.contains(prepaint_states.clone())
                || !frame.accessed_element_states.contains(paint_states.clone())
            { return None; }
            prepaint_state_end = prepaint_states.end;
            paint_state_end = paint_states.end;
            text.append(record, self.text_system.text_accesses(TextAccessSource::Committed))?;
            dispatch_end = span.end;
            if !membership.captured.contains(&row) {
                retired_claims.push(record.prepaint.layout_claims.as_ref()?.clone());
            }
        }
        if prepaint_state_end > paint_state_start || !text.within(&committed_text, false) { return None; }
        Some(StaticUniformBoundary {
            key, binding: binding.clone(), membership, sample_read, mounted_source,
            scene: scene_start..scene_start.checked_add(binding.captured.len())?,
            dispatch: dispatch_start..dispatch_end, hitboxes: hitbox_start..hitbox_end,
            mouse: mouse_start..mouse_end,
            prepaint_states: prepaint_state_start..prepaint_state_end,
            paint_states: paint_state_start..paint_state_end, text,
            prepaint_base, paint_base, retired_claims, leaf_slots,
        })
    }
}

struct RowMeasurement {
    owner: crate::EntityId,
    index: usize,
    count: usize,
    font_generation: u64,
    context: RetainedPaintContext,
    reads: RenderDependencies,
    notification_epoch: Cell<u64>,
    validation: StateReadValidation,
    size: Size<Pixels>,
}

impl RowMeasurement {
    fn unchanged(&self, invalidator: &WindowInvalidator, font_generation: u64) -> bool {
        self.font_generation == font_generation
            && invalidator.row_dependencies_unchanged(self.notification_epoch.get(), &self.reads)
            && self.validation.unchanged(&self.reads.states)
    }
}

// Both the committed and current owner path must agree. A directly dirty
// ancestor may have changed an otherwise untracked closure capture. A
// dirty descendant also prevents implicit reuse of the parent's row records.
// An explicit revision or a certified row-only notification may admit the
// directly dirty owner, never a directly dirty ancestor or a changed path.
fn clean_owner_path(
    owner: crate::EntityId,
    current: &[crate::EntityId],
    committed: impl Iterator<Item = crate::EntityId>,
    dirty: &FxHashSet<crate::EntityId>,
    direct: &FxHashSet<crate::EntityId>,
    versioned: bool,
    captured_descendants_only: bool,
) -> bool {
    current.last() == Some(&owner)
        && (!dirty.contains(&owner) || (versioned && direct.contains(&owner))
            || captured_descendants_only)
        && current.iter().all(|id| (versioned && *id == owner) || !direct.contains(id))
        && committed.eq(current.iter().rev().copied())
}

impl Window {
    pub(crate) fn can_buffer_scroll_rows(&self, plan: &RowPlan, visible: &Range<usize>) -> bool {
        let viewport = plan.context.inherited.visual_content_mask;
        if !plan.placement_only || !plan.hover_held
            || !self.platform_window.supports_deferred_scroll()
        {
            return false;
        }
        let scale = self.scale_factor();
        // Begin buffering only after the list has produced reusable paint.
        // A mixed list with already captured Entity rows cannot switch
        // these rows to hidden-marker semantics without a new owner proof.
        if experimental_row_boundary_enabled() && visible.clone().any(|row|
            self.rendered_frame.scroll_rows.rows.get(&(plan.key, row))
                .is_some_and(|record| plan.matches_context(&record.context)
                    && record.content.has_captured_views()))
        {
            return false;
        }
        visible.clone().any(|row| {
            self.rendered_frame.scroll_rows.rows.get(&(plan.key, row))
                .filter(|record| plan.matches_context(&record.context))
                .is_some_and(|record| !record.content.has_captured_views()
                    && record.content.supports_buffered_row(viewport, scale))
        })
    }

    pub(crate) fn bind_uniform_row_placement(
        &self,
        plan: &mut RowPlan,
        geometry: UniformRowPlacement<'_>,
        visible: Range<usize>,
    ) -> Range<usize> {
        let UniformRowPlacement { offset, sampled, item_height, padded, padding_top, min_y, fixed_height } =
            geometry;
        if visible.is_empty() || sampled.x != Pixels::ZERO
            || !item_height.0.is_finite() || item_height <= Pixels::ZERO
            || !min_y.0.is_finite() || !sampled.y.0.is_finite()
            || sampled.y < min_y || sampled.y > Pixels::ZERO
        {
            return visible;
        }
        let mut captured = visible.clone();
        let measurement = if fixed_height {
            None
        } else {
            let RowListIdentity::Uniform(id, size) = &plan.context.identity else { return visible; };
            let Some((_, measure)) = self.next_frame.scroll_rows.measurements.get(id)
                .filter(|(revision, measure)| *revision == plan.revision && measure.size == *size)
            else { return visible; };
            Some(Rc::clone(measure))
        };
        if measurement.is_some() || plan.row_revision.is_some() {
            if self.can_buffer_scroll_rows(plan, &visible) {
                let previous = self.rendered_frame.scroll_rows.row_placements.get(&plan.key);
                captured = uniform_capture_range(
                    &visible, plan.context.item_count, plan.row_revision.is_some(),
                    sampled, previous.map(|previous| previous.sampled),
                );
                plan.buffer_rows(visible.clone());
            } else if !(plan.row_revision.is_some() && experimental_row_boundary_enabled()
                && visible.clone().all(|row| {
                    self.rendered_frame.scroll_rows.rows.get(&(plan.key, row))
                        .is_some_and(|record| plan.matches_context(&record.context)
                            && record.content.has_captured_views())
                }))
            {
                return visible;
            }
            // Already captured visible Entity rows may use stable native
            // placement, but cannot speculate on opaque offscreen views.
        }
        plan.row_placement = Some(RowPlacementBinding {
            owner: plan.context.owner,
            revision: plan.revision,
            source_read: (*offset.borrow() == sampled).then(|| StateRead::new(&offset.version)),
            source: RowPlacementSource::Uniform {
                offset: Rc::downgrade(offset),
                item_count: plan.context.item_count,
                item_height,
                padded,
                padding_top,
                min_y,
                measurement,
            },
            sampled,
            visible,
            captured: captured.clone(),
            buffered: plan.buffered_visible.is_some(),
            row_revision: plan.row_revision.clone(),
            proof: None,
           
            builder: None,
        });
        captured
    }

    fn row_replay_admission(&self, versioned: bool) -> Option<(crate::EntityId, u64, bool)> {
        if !self.scroll_row_replay_is_enabled() || self.force_view_cache_refresh {
            return None;
        }
        let owner = self.rendered_entity_stack.last().copied()?;
        let (revision, placement_only) = self.invalidator.row_replay_revision()?;
        // An automatic proof never overrides a second independently dirty
        // descendant. Explicit revisions retain their existing contract.
        let allow_dirty_owner = versioned || (!placement_only
            && self.invalidator.row_only_dirty(owner)
            && self.direct_dirty_views.iter().all(|&dirty| dirty == owner
                || (self.rendered_frame.dispatch_tree.has_view_route(dirty)
                    && !self.rendered_frame.dispatch_tree.view_path_reversed(dirty)
                        .any(|ancestor| ancestor == owner))));
        // An ancestor marked dirty solely to reach a captured child does
        // not invalidate the other rows of a versioned list. Prove the
        // direct descendants against this list's existing capture records.
        // Do not grant admission for arbitrary dirty descendant views.
        let captured_descendants_only = !placement_only && versioned
            && experimental_row_boundary_enabled()
            && self.dirty_views.contains(&owner)
            && !self.direct_dirty_views.contains(&owner)
            && crate::fast::layout_key::prepaint_layout_key(self).is_some_and(|key| {
                let frame = &self.rendered_frame;
                let mut found = false;
                for &dirty in &self.direct_dirty_views {
                    if !frame.dispatch_tree.has_view_route(dirty) { return false; }
                    if !frame.dispatch_tree.view_path_reversed(dirty).any(|id| id == owner) {
                        continue;
                    }
                    found = true;
                    if !frame.scroll_rows.rows.iter().any(|(&(list, _), record)| {
                        list == key && record.context.owner == owner
                            && record.content.captured_view_slots().any(|(_, child)| child == dirty)
                    }) { return false; }
                }
                found
            });
        if !placement_only
            && (!self.has_completed_rendered_frame
                || self.rendered_frame.focus != self.focus
                || self.rendered_frame.window_active != self.active.get()
                || !clean_owner_path(
                    owner, &self.rendered_entity_stack,
                    self.rendered_frame.dispatch_tree.view_path_reversed(owner),
                    &self.dirty_views, &self.direct_dirty_views,
                    allow_dirty_owner, captured_descendants_only,
                ))
        {
            return None;
        }
        Some((owner, revision, placement_only))
    }

    pub(crate) fn scroll_row_replay_is_enabled(&self) -> bool {
        let rows = &self.next_frame.scroll_rows;
        rows.enabled && !rows.blocked
    }

    /// A uniform list need only rebuild its measurement sample when its
    /// content or inherited measurement context changes. Adapted from GPUI
    /// Fast's uniform-list measurement record.
    pub(crate) fn measure_uniform_row(
        &mut self,
        id: Option<&GlobalElementId>,
        index: usize,
        count: usize,
        cx: &mut App,
        measure: impl FnOnce(&mut Self, &mut App) -> (Size<Pixels>, bool),
    ) -> Size<Pixels> {
        let Some(id) = id else {
            return measure(self, cx).0;
        };
        let Some((owner, revision, placement_only)) = self.row_replay_admission(false) else {
            return measure(self, cx).0;
        };
        let font_generation = self.text_system.font_generation();
        if let Some((previous_revision, previous)) = self.rendered_frame.scroll_rows.measurements.get(id)
            && previous.owner == owner
            && (!placement_only || *previous_revision == revision)
            && previous.index == index
            && previous.count == count
            && self.retained_paint_context_matches(&previous.context)
            && previous.unchanged(&self.invalidator, font_generation)
        {
            let size = previous.size;
            // A successfully validated immutable measurement may advance
            // its notification proof without rebuilding or cloning reads.
            previous.notification_epoch.set(self.invalidator.row_notification_epoch());
            self.next_frame.scroll_rows.measurements.insert(id.clone(), (revision, previous.clone()));
            self.replayed_view_owners.insert(self.current_view());
            return size;
        }
        // Do not clone the inherited text style on a measurement hit.
        let context = self.current_retained_paint_context();
        let notification_epoch = self.invalidator.row_notification_epoch();
        let start = cx.entities.dependency_read_index();
        let (size, cacheable) = measure(self, cx);
        if cacheable && self.text_system.font_generation() == font_generation {
            self.next_frame.scroll_rows.measurements.insert(id.clone(), (revision, Rc::new(RowMeasurement {
                owner,
                index,
                count,
                font_generation,
                context,
                reads: cx.entities.dependency_reads_since(start),
                notification_epoch: Cell::new(notification_epoch),
                validation: StateReadValidation::default(),
                size,
            })));
        }
        size
    }

    /// A paint-only effect can change what a retained row emits without
    /// changing prepaint geometry. Its subtree must create fresh elements.
    pub(crate) fn with_scroll_replay_barrier<R>(
        &mut self,
        blocked: bool,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if !blocked || !self.scroll_row_replay_is_enabled() {
            return f(self);
        }
        self.next_frame.scroll_rows.blocked = true;
        let result = f(self);
        self.next_frame.scroll_rows.blocked = false;
        result
    }

    pub(crate) fn plan_scroll_rows(
        &self,
        identity: RowListIdentity,
        item_count: usize,
        available_space: Size<AvailableSpace>,
        row_revision: Option<RowRevision>,
        cx: &App,
    ) -> Option<RowPlan> {
        let versioned = row_revision.is_some();
        if !self.scroll_row_replay_is_enabled() || self.force_view_cache_refresh {
            return None;
        }
        let admitted = self.row_replay_admission(versioned);
        let allow_reuse = admitted.is_some();
        // A scoped content draw that cannot reuse old rows may still
        // capture freshly built rows for the next notification.
        let (owner, revision, placement_only) = match admitted {
            Some(admission) => admission,
            None => {
                let owner = self.rendered_entity_stack.last().copied()?;
                let (revision, placement_only) = self.invalidator.row_replay_revision()?;
                if placement_only { return None; }
                (owner, revision, false)
            }
        };
        let viewport = self.visual_content_mask();
        if self.visual_scale() != 1.
            || self.content_mask() != viewport
            || self.element_visual_transform.translation != Point::default()
            || viewport.bounds.is_empty()
            || cx.has_active_drag()
        {
            return None;
        }
        let debug = self.debug_visualization(cx);
        if debug.show_layout_bounds || debug.show_element_updates {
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
        let key = crate::fast::layout_key::prepaint_layout_key(self)?;
        Some(RowPlan {
            key,
            revision,
            notification_epoch: self.invalidator.row_notification_epoch(),
            placement_only,
            allow_reuse,
            row_placement: None,
            buffered_visible: None,
            row_revision,
            hover_held: self.scroll_hover_is_held(cx),
            prepainted: VecDeque::new(),
            replay_paint: VecDeque::new(),
            previous_context: RefCell::new(None),
            context: Rc::new(ListContext {
                owner,
                versioned,
                identity,
                item_count,
                available_space,
                inherited: self.current_retained_paint_context(),
            }),
        })
    }

    /// Capture the factory in the actual list prepaint scope, not when the
    /// element is constructed. The same native owner/revision and inherited
    /// context gates that admitted buffering constrain future execution.
    pub(crate) fn retain_uniform_row_builder(
        &mut self, plan: &mut RowPlan, renderer: &UniformRowRenderer,
        row_mask: crate::ContentMask<Pixels>,
    ) {
        let Some(binding) = plan.row_placement.as_mut() else { return; };
        // Buffered builders still require placement-only admission. A
        // versioned, fixed-height visible Entity domain also needs a fresh
        // builder after scoped content draws: stable placement commits do
        // not traverse the list and cannot recover a discarded factory.
        // bind_uniform_row_placement has already authenticated the visible
        // capture domain; remember_row_placement certifies the new markers
        // and parent identities before retaining the factory.
        if !plan.allow_reuse
            || if binding.buffered() {
                !plan.placement_only
            } else {
                !(experimental_row_boundary_enabled()
                    && binding.row_revision.is_some() && binding.measurement().is_none())
            }
        {
            return;
        }
        let Some(layout_parent) = crate::fast::layout_key::layout_key(self) else { return; };
        let Some(dispatch_parent) = self.next_frame.dispatch_tree.active_node_id()
            .and_then(|node| self.next_frame.dispatch_tree.node_identity(node)) else { return; };
        if layout_parent != plan.key { return; }
        binding.builder = Some(UniformRowBuilder {
            renderer: Rc::clone(renderer), context: Rc::clone(&plan.context),
            layout_parent, dispatch_parent,
            application_prefix: self.element_id_stack.global_id(),
            owner_path: self.rendered_entity_stack.clone(),
            factory_context: self.current_retained_paint_context(),
            row_mask,
            paint_context: None,
            paint_key: None,
        });
        // Prepaint has admitted a possible independent boundary factory.
        // Do not collect envelopes in frames that never admit one.
        self.next_frame.scroll_rows.membership.collect_coverage = true;
    }

    pub(crate) fn remember_row_placement(&mut self, plan: &RowPlan, cx: &App) {
        if plan.buffered_visible.is_some() {
            self.restore_scroll_row_after_wheel(cx);
        }
        if let Some(binding) = &plan.row_placement {
            let mut binding = binding.clone();
            if let Some(builder) = binding.builder.as_mut() {
                if self.element_id_stack.global_id() == builder.application_prefix
                    && self.rendered_entity_stack == builder.owner_path
                    && self.scene_animation.is_none()
                {
                    builder.paint_context = Some(self.current_retained_paint_context());
                    builder.paint_key = self.paint_layout_key;
                } else {
                    binding.builder = None;
                }
            }
            // A factory is not sufficient proof of the committed domain.
            // Do not retain captures if any row failed native capture.
            if let Some(builder) = &binding.builder
                && !binding.captured.clone().all(|row| {
                self.next_frame.scroll_rows.rows.get(&(plan.key, row)).is_some_and(|record| {
                    record.dispatch_span(&self.next_frame).is_some_and(|span| {
                        self.next_frame.dispatch_tree.row_parent_matches(span, builder.dispatch_parent)
                    }) && record.paint.scene_range(self.next_frame.scene()).is_some_and(|range| {
                        range.len() == 1 && matches!(self.next_frame.painter.paint_operations.view(range.start),
                            Some(crate::scene::PaintOperationRef::DeferredScroll(_)))
                    })
                })
            }) {
                binding.builder = None;
            }
            let overwritten = self.next_frame.scroll_rows.row_placements.contains_key(&plan.key);
            self.claim_mounted_scroll(binding.owner, binding.source_read.as_ref(),
                MountedScrollBinding::Row(plan.key), overwritten);
            let frame = &mut self.next_frame;
            frame.scroll_rows.membership.publish_coverage |= binding.builder.is_some();
            frame.scroll_rows.row_placements.insert(plan.key, binding);
        }
    }

    /// Shared native row build/measure/prepaint path. The caller supplies
    /// the original list scope and row-specific clip. No frame-local
    /// Element is retained across a publication.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn materialize_uniform_row(
        &mut self, mut item: AnyElement, row: usize, visible: &Range<usize>,
        origin: Point<Pixels>, available_space: Size<AvailableSpace>,
        build_reads: &RenderDependencies, plan: &mut RowPlan, cx: &mut App,
    ) -> Option<AnyElement> {
        let ordinary_capture = plan.can_capture(&mut item);
        // Do not speculatively prepaint an opaque Entity outside the
        // visible range. A direct built View subtree in a versioned,
        // non-buffered uniform list may qualify after actual prepaint.
        let view_candidate = !ordinary_capture && visible.contains(&row)
            && plan.buffered_visible.is_none() && plan.row_revision.is_some()
            && matches!(plan.context.identity, RowListIdentity::Uniform(..))
            && plan.context.inherited.visual_content_mask.corner_radii == Default::default()
            && experimental_row_boundary_enabled() && item.is_direct_view();
        let capture = ordinary_capture || view_candidate;
        if !capture && !visible.contains(&row) {
            return None;
        }
        let before = capture.then(|| (
            self.prepaint_index(), cx.entities.dependency_read_index(),
            self.next_frame.input_clip_epoch, self.next_frame.view_retention_records.len(),
        ));
        // Capture native ownership before buffering first becomes eligible.
        // Otherwise a row replayed from the initial visible-only frame
        // can never acquire a detached claim proof.
        let claim_start = (capture && matches!(&plan.context.identity, RowListIdentity::Uniform(..)))
            .then(|| self.layout_engine.as_ref().map(|engine| (engine.claim_log_len(), engine.transient_count())))
            .flatten();
        let text_system = (capture && plan.row_revision.is_some()
            && experimental_row_boundary_enabled()).then(|| self.text_system.clone());
        let _text_access = text_system.as_ref().map(|text| text.record_row_accesses());
        self.with_list_item_layout_key(row, |window| {
            item.layout_as_root(available_space, window, cx);
            item.prepaint_at(origin, window, cx);
        });
        let layout_claims = claim_start.and_then(|(start, transients)| {
            let engine = self.layout_engine.as_ref()?;
            if engine.transient_count() != transients { return None; }
            engine.capture_detached_row_range(start..engine.claim_log_len())
        });
        if let Some((start, read_start, clip_epoch, slot_start)) = before {
            if view_candidate {
                let end = self.prepaint_index();
                if start.hitboxes_index != end.hitboxes_index
                    || start.tooltips_index != end.tooltips_index
                    || start.deferred_draws_index != end.deferred_draws_index
                    || !item.can_capture_built_row_view()
                {
                    return Some(item);
                }
            }
            let extra = cx.entities.row_reads_since(read_start);
            let mut reads = build_reads.clone();
            reads.merge_replayed(&extra);
            plan.record_prepaint(row, RowPrepaint {
                row_revision: plan.row_revision(row),
                fixed_input_clip: clip_epoch == self.next_frame.input_clip_epoch,
                origin,
                records: start..self.prepaint_index(),
                view_slots: slot_start..self.next_frame.view_retention_records.len(),
                reads,
                validation: Default::default(),
                layout_claims,
            });
        }
        Some(item)
    }

    /// Stable-membership measured lists use the same atomic publication
    /// as full scrolling views. Fixed-clip hitboxes can move in place, but
    /// arbitrary coordinate-capturing listeners and independently retained
    /// descendants still require normal row replay.
    pub(super) fn prepare_row_placements(
        &self, cx: &App, epoch: super::lifecycle::PlacementEpoch, owner: crate::EntityId,
        changed: &[(usize, &MountedScrollSource)], paint: &super::Paint,
        candidates: &mut SmallVec<[RowPlacementCandidate; 1]>,
    ) -> Result<(), Outcome> {
        let initial = candidates.len();
        let exact = self.mounted_scroll_routing.borrow().exact_bindings();
        let sources = changed.iter().filter(|(_, source)| source.owner() == owner)
            .map(|&(_, source)| source);
        for (key, binding) in self.rendered_frame.scroll_rows.placement_bindings(exact, sources) {
            if binding.owner != owner { continue; }
            let Some((sampled, version, visible)) = binding.sample() else {
                // A sibling of this owner can still have a valid placement.
                // A structural source needs to admit the whole batch together.
                if let Some(boundary) = binding.boundary_membership()
                    && changed.iter().any(|(_, source)| source.changed_for(owner, &boundary.version))
                {
                    return Err(Outcome::MissingCapture);
                }
                continue;
            };
            if sampled == binding.sampled { continue; }
            let candidate = self.prepare_row_placement(
                cx, epoch, key, binding, sampled, version, visible, changed, paint,
            )?;
            candidates.push(candidate);
        }
        if candidates.len() == initial { return Err(Outcome::MissingCapture); }
        Ok(())
    }

    fn prepare_row_placement(
        &self, cx: &App, epoch: super::lifecycle::PlacementEpoch,
        key: u64, binding: &RowPlacementBinding, sampled: Point<Pixels>,
        version: crate::StateVersion, visible: Range<usize>,
        changed: &[(usize, &MountedScrollSource)], paint: &super::Paint,
    ) -> Result<RowPlacementCandidate, Outcome> {
        let frame = &self.rendered_frame;
        let rows = &frame.scroll_rows;
        let owner = binding.owner;
        if binding.revision != epoch.content { return Err(Outcome::CaptureDependencies); }
        let mut matching = changed.iter().filter(|(_, source)| source.changed_for(owner, &version));
        let (mounted_source, _) = matching.next().copied().ok_or(Outcome::MountedSources)?;
        if matching.next().is_some() { return Err(Outcome::MountedSources); }
        let hover_held = self.scroll_hover_deadline_active(cx);
        let buffered = binding.buffered();
        if buffered && !hover_held {
            return Err(Outcome::Hover);
        }
        if !binding.measurement_unchanged(&self.invalidator, self.text_system.font_generation()) {
            return Err(Outcome::CaptureDependencies);
        }
        let visible_delta = VisibleRangeDelta::between(&binding.visible, &visible);
        let mut placements = Vec::with_capacity(visible_delta.marker_count());
        let mut origins = Vec::with_capacity(binding.captured.len());
        let mut entity_damage = Vec::new();
        let mut damage: Option<Bounds<crate::ScaledPixels>> = None;
        let mut input_moves = SmallVec::<[(Range<usize>, Point<Pixels>); 4]>::new();
        let mut stale_input = false;
        let scale = self.scale_factor();
        let mut routing = rows.notification_routing.borrow_mut();
        // Topology covers the entire captured range, not just the markers
        // touched this frame. Later transactions can reveal hidden rows.
        let mut first = usize::MAX;
        let mut end = 0;
        let mut previous_marker = None;
        for row in binding.captured.clone() {
            let row_key = (key, row);
            let record = rows.rows.get(&row_key).ok_or(Outcome::MissingCapture)?;
            if record.revision != epoch.content || record.context.owner != owner
                || binding.row_revision.as_ref().is_some_and(|revision| {
                    revision(row) != record.prepaint.row_revision
                })
                || matches!(&record.context.identity, RowListIdentity::Variable(read)
                    if read.status() != crate::StateReadStatus::Unchanged)
                || record.prepaint.origin != binding.origin(row, binding.sampled, record.prepaint.origin)
                || !routing.unchanged(&rows.rows, row_key, record, &self.invalidator)
                || !routing.state_unchanged(&rows.rows, row_key, record, &self.invalidator)
            {
                return Err(Outcome::CaptureDependencies);
            }
            let pre = &record.prepaint.records.side;
            let span = record.paint.resolve(&paint.scene, &frame.accessed_element_states, &frame.mouse_listeners, &frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Committed)).ok_or(Outcome::Marker)?;
            let has_mouse_listeners = span.start.mouse_listeners_index != span.end.mouse_listeners_index;
            if pre.start.tooltips_index != pre.end.tooltips_index
                || pre.start.deferred_draws_index != pre.end.deferred_draws_index
                || (has_mouse_listeners && !buffered)
                || span.start.input_handlers_index != span.end.input_handlers_index
                || span.start.window_control_hitboxes_index != span.end.window_control_hitboxes_index
                || span.start.cursor_styles_index != span.end.cursor_styles_index
                || span.start.tab_handle_index != span.end.tab_handle_index
            {
                return Err(Outcome::InputRecords);
            }
            #[cfg(any(test, feature = "test-support"))]
            if span.start.debug_bounds_index != span.end.debug_bounds_index {
                return Err(Outcome::InputRecords);
            }
            let marker = span.start.scene_index;
            if span.end.scene_index != marker + 1 { return Err(Outcome::Marker); }
            if previous_marker.is_some_and(|previous| previous >= marker) {
                return Err(Outcome::MultipleCaptures);
            }
            previous_marker = Some(marker);
            first = first.min(marker);
            end = end.max(marker + 1);
            let Some(crate::scene::PaintOperationRef::DeferredScroll(old)) =
                paint.scene.paint_operations.view(marker) else { return Err(Outcome::Marker); };
            let viewport = record.context.inherited.visual_content_mask;
            let old_delta = record.content.translation(record.prepaint.origin, scale)
                .ok_or(Outcome::PreviousTranslation)?;
            let old_target = if buffered {
                ScrollPaintTarget::BufferedRow { visible: binding.visible.contains(&row) }
            } else {
                ScrollPaintTarget::Row
            };
            let expected = old_target.placement(&record.content, viewport, scale, old_delta)
                .ok_or(Outcome::PreviousPlacement)?;
            if !old.same_paint(&expected) { return Err(Outcome::PreviousMarker); }
            let origin = binding.origin(row, sampled, record.prepaint.origin);
            let logical_delta = origin - record.prepaint.origin;
            let input = record.hitbox_span(frame).ok_or(Outcome::InputRecords)?;
            if !input.is_empty() {
                if !record.prepaint.fixed_input_clip
                    || !frame.hitboxes.contains(&input)
                    || frame.hitboxes.slices(input.clone()).any(|(slice, _)| {
                        slice.iter().any(|hitbox| hitbox.content_mask != viewport)
                    })
                {
                    return Err(Outcome::InputRecords);
                }
                if !hover_held && (self.hits_scroll_row(&frame.hitboxes, input.clone(), Point::default())
                    || self.hits_scroll_row(&frame.hitboxes, input.clone(), logical_delta))
                {
                    return Err(Outcome::Hover);
                }
                stale_input |= hover_held;
                append_row_input_move(&mut input_moves, input, logical_delta)?;
            }
            let delta = record.content.translation(origin, scale).ok_or(Outcome::FractionalTranslation)?;
            stale_input |= has_mouse_listeners;
            origins.push((row_key, origin));
            if buffered && !visible_delta.changes_marker(row) {
                // Both old and new markers are hidden. Their immutable
                // canonical page remains valid; do not clone a placement.
                continue;
            }
            let new_target = if buffered {
                ScrollPaintTarget::BufferedRow { visible: visible.contains(&row) }
            } else {
                ScrollPaintTarget::Row
            };
            let placement = new_target.placement(&record.content, viewport, scale, delta)
                .ok_or(Outcome::PlacementGeometry)?;
            if placement.same_paint(old) { return Err(Outcome::FractionalTranslation); }
            if record.content.has_captured_views() {
                // A direct captured leaf has no root View replay record.
                // Its exact row marker is nevertheless a real root damage
                // fragment and must move with the immutable source.
                if buffered || !experimental_row_boundary_enabled() {
                    return Err(Outcome::NestedRetention);
                }
                let mut count = 0;
                let mut projected = placement.captured_owner_bounds();
                for (child, previous_bounds) in old.captured_owner_bounds() {
                    let (next_child, next_bounds) = projected.next().ok_or(Outcome::Damage)?;
                    if next_child != child { return Err(Outcome::Damage); }
                    if child == owner
                        || !frame.dispatch_tree.view_path_reversed(child).any(|id| id == owner)
                    { return Err(Outcome::NestedRetention); }
                    let index = frame.retained_scene_index.get(&child)
                        .and_then(|entry| entry.single_position(&frame.retained_scene_segments)).ok_or(Outcome::Damage)?;
                    let fragment = &frame.retained_scene_segments[index];
                    if fragment.scene_range(frame.scene()) != Some(marker..marker + 1)
                        || fragment.bounds != previous_bounds
                        || placement.visual_bounds().is_empty()
                    { return Err(Outcome::Damage); }
                    entity_damage.push((index, next_bounds));
                    count += 1;
                }
                if count == 0 || projected.next().is_some() { return Err(Outcome::NestedRetention); }
            }
            for bounds in [old.visual_bounds(), placement.visual_bounds()] {
                if !bounds.is_empty() {
                    damage = Some(damage.map_or(bounds, |current| current.union(&bounds)));
                }
            }
            placements.push((marker, placement));
        }
        drop(routing);
        if placements.is_empty() { return Err(Outcome::MissingCapture); }
        let damage = damage.ok_or(Outcome::Damage)?;
        entity_damage.sort_unstable_by_key(|(index, _)| *index);
        if entity_damage.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Outcome::NestedRetention);
        }
        // Retained view records must be fixed enclosing views. Do not
        // translate nested view/layout records or widen existing fragment
        // bounds in this initial transaction.
        let cached = binding.proof.as_ref().filter(|proof| {
            proof.scope.resolve(&paint.scene) == Some(first..end)
                // A structural cut can relocate an enclosing slot
                // even when the row's own scene interval is unchanged.
                && proof.slots.iter().all(|&id| frame.view_retention_records.resolve(id)
                    .is_some_and(|(_, slot)| slot.record.is_some()))
        });
        let cache_topology = cached.is_some() || rows.membership.single_run(key)
            .is_some_and(|(_, run)| run.start == binding.captured.start && run.end == binding.captured.end);
        let proof = if let Some(proof) = cached {
            Rc::clone(proof)
        } else {
            let mut slots = Vec::new();
            let ancestors = frame.dispatch_tree.view_path(owner);
            for (slot, entry) in frame.view_retention_records.iter().enumerate() {
                let Some(record) = &entry.record else { continue; };
                let range = record.paint_range.scene_range(frame.scene()).ok_or(Outcome::NestedRetention)?;
                let (start, stop) = (range.start, range.end);
                let ancestor = entry.owner == owner || ancestors.contains(&entry.owner);
                if !ancestor && frame.dispatch_tree.view_path_reversed(entry.owner).any(|id| id == owner) {
                    return Err(Outcome::NestedRetention);
                }
                if start < end && first < stop {
                    if !ancestor || start > first || stop < end {
                        return Err(Outcome::NestedRetention);
                    }
                    slots.push(frame.view_retention_records.identity(slot).ok_or(Outcome::NestedRetention)?);
                }
            }
            let mut damage_limit: Option<Bounds<crate::ScaledPixels>> = None;
            for (index, segment) in frame.retained_scene_segments.iter().enumerate() {
                if entity_damage.binary_search_by_key(&index, |(index, _)| *index).is_ok() {
                    continue;
                }
                let range = segment.scene_range(frame.scene()).ok_or(Outcome::Damage)?;
                if range.start < end && first < range.end {
                    if range.start > first || range.end < end {
                        return Err(Outcome::Damage);
                    }
                    damage_limit = Some(damage_limit.map_or(segment.bounds, |limit| limit.intersect(&segment.bounds)));
                }
            }
            let scope = super::frame::FragmentSceneSpan::capture(&paint.scene, first..end)
                .ok_or(Outcome::NestedRetention)?;
            Rc::new(RowPlacementTopology { scope, slots, damage_limit })
        };
        if proof.damage_limit.is_some_and(|limit| limit.intersect(&damage) != damage) {
            return Err(Outcome::Damage);
        }
        Ok(RowPlacementCandidate {
            key, sample_read: StateRead::new(&version), version, sampled, visible, owner, mounted_source,
            placements, origins, entity_damage, proof, cache_topology, damage, input_moves, stale_input, scene_span: first..end,
        })
    }

    pub(crate) fn prepare_scroll_row_replay(
        &self,
        plan: &RowPlan,
        row: usize,
        origin: Point<Pixels>,
    ) -> Option<RowReplay> {
        macro_rules! miss {
            ($reason:ident) => {{
                #[cfg(feature = "bench-support")]
                crate::diagnostics::retention_miss::record(crate::diagnostics::retention_miss::Miss::$reason);
                return None;
            }};
        }
        if !plan.allow_reuse { miss!(RowAdmission); }
        let key = (plan.key, row);
        let rows = &self.rendered_frame.scroll_rows;
        let Some(record) = rows.rows.get(&key) else {
            miss!(RowMissing);
        };
        // A callback may capture arbitrary absolute geometry. Once the
        // wheel hold ends, never replay it even if the row is not under
        // the pointer yet. The synchronous input restoration draw must
        // regenerate all such callbacks before the next positional event.
        if !plan.hover_held && record.paint.has_mouse_listeners()
            && (record.mouse_geometry_stale || origin != record.prepaint.origin)
        { miss!(RowMouseGeometry); }
        if plan.placement_only && record.revision != plan.revision { miss!(RowContentRevision); }
        if plan.row_placement.as_ref().is_some_and(|binding| binding.builder.is_some())
            && record.prepaint.layout_claims.is_none() && experimental_row_boundary_enabled()
        { miss!(RowLayoutClaims); }
        if !plan.matches_context(&record.context) { miss!(RowContext); }
        if record.prepaint.row_revision != plan.row_revision(row) { miss!(RowRevision); }
        if record.content.has_captured_views()
            && (plan.buffered_visible.is_some()
                || record.content.captured_view_slots().any(|(_, owner)| {
                    self.dirty_views.contains(&owner) || self.direct_dirty_views.contains(&owner)
                        || !self.rendered_frame.dispatch_tree.has_view_route(owner)
                }))
        { miss!(RowNotification); }
        {
            let mut routing = rows.notification_routing.borrow_mut();
            if !routing.unchanged(&rows.rows, key, record, &self.invalidator) { miss!(RowNotification); }
            if !routing.state_unchanged(&rows.rows, key, record, &self.invalidator) { miss!(RowState); }
        }
        // Scoped records are only borrowed from the previous committed
        // frame, after the entire owner path was certified. A carried row
        // is stamped with the current revision when remembered below.
        let scale = self.scale_factor();
        let viewport = plan
            .context
            .inherited
            .visual_content_mask
            .scale(scale)
            .bounds;
        let Some(delta) = record.content.translation(origin, scale) else {
            miss!(RowTranslation);
        };
        let logical_delta = origin - record.prepaint.origin;
        if !record.content.covers(viewport, delta) { miss!(RowCoverage); }
        let text = self.text_system.text_accesses(TextAccessSource::Committed);
        let Some(prepaint) = record.prepaint.records.resolve(&self.rendered_frame.accessed_element_states, &self.rendered_frame.hitboxes, &self.rendered_frame.dispatch_tree, text) else { miss!(RowPrepaint); };
        if !self.can_reuse_prepaint(&prepaint) { miss!(RowPrepaint); }
        let hitboxes = prepaint.start.hitboxes_index..prepaint.end.hitboxes_index;
        if !plan.hover_held && self.hits_scroll_row(&self.rendered_frame.hitboxes, hitboxes, logical_delta) {
            miss!(RowHover);
        }
        let Some(paint) = record.paint.resolve(self.rendered_frame.scene(), &self.rendered_frame.accessed_element_states, &self.rendered_frame.mouse_listeners, &self.rendered_frame.input_handlers, text) else { miss!(RowPaint); };
        if !self.can_reuse_paint(&paint) { miss!(RowPaint); }
        Some(RowReplay { prepaint, paint })
    }

    pub(crate) fn reuse_scroll_row(
        &mut self,
        plan: &mut RowPlan,
        row: usize,
        origin: Point<Pixels>,
        replay: RowReplay,
    ) {
        let record = &self.rendered_frame.scroll_rows.rows[&(plan.key, row)];
        let RowReplay { prepaint: recorded, paint } = replay;
        let captured_views = record.content.has_captured_views().then(|| record.content.clone());
        let reads = record.prepaint.reads.clone();
        let validation = record.prepaint.validation.clone();
        let row_revision = record.prepaint.row_revision;
        let fixed_input_clip = record.prepaint.fixed_input_clip;
        let layout_claims = record.prepaint.layout_claims.as_ref().and_then(|(root, spans)| {
            self.layout_engine.as_mut()?.try_keep_detached_row_claims(spans, *root)
                .map(|kept| (*root, kept))
        });
        let start = self.prepaint_index();
        let delta = origin - record.prepaint.origin;
        let hitboxes = recorded.start.hitboxes_index..recorded.end.hitboxes_index;
        if !hitboxes.is_empty() {
            self.next_frame.input_clip_epoch = self.next_frame.input_clip_epoch.wrapping_add(1);
        }
        self.next_frame.hitboxes.share(
            &self.rendered_frame.hitboxes, hitboxes, delta,
        );
        let parent = self.next_frame.dispatch_tree.active_node_id();
        self.replay_prepaint_records(recorded, |_| parent);
        self.replayed_view_owners.insert(self.current_view());
        let slot_start = self.next_frame.view_retention_records.len();
        if let Some(content) = captured_views {
            for (key, owner) in content.captured_view_slots() {
                // Preserve the real owner for dependency publication and
                // the enclosing View's future whole-subtree replay.
                self.reserve_view_retention(key, owner);
                self.replayed_view_owners.insert(owner);
            }
        }
        plan.record_prepaint(row, RowPrepaint {
            row_revision,
            fixed_input_clip,
            origin,
            records: start..self.prepaint_index(),
            view_slots: slot_start..self.next_frame.view_retention_records.len(),
            reads,
            validation,
            layout_claims,
        });
        plan.replay_paint.push_back((row, paint));
    }

    pub(crate) fn paint_planned_scroll_row(
        &mut self,
        plan: Option<&mut RowPlan>,
        row: usize,
        item: Option<AnyElement>,
        cx: &mut App,
    ) {
        let prepaint = plan.and_then(|plan| {
            plan.take_prepaint(row).map(|prepaint| (plan, prepaint))
        });
        match (item, prepaint) {
            (Some(mut item), Some((plan, prepaint))) => {
                self.paint_scroll_row(plan, row, &mut item, prepaint, cx)
            }
            (None, Some((plan, prepaint))) => {
                let (index, paint) = plan.replay_paint.pop_front().expect("retained row paint range");
                assert_eq!(index, row);
                self.paint_reused_scroll_row(plan, row, prepaint, paint, cx);
            }
            (Some(mut item), None) => item.paint(self, cx),
            (None, None) => unreachable!("retained scroll row owns its prepaint records"),
        }
    }

    fn paint_scroll_row(
        &mut self,
        plan: &RowPlan,
        row: usize,
        item: &mut AnyElement,
        mut prepaint: RowPrepaint,
        cx: &mut App,
    ) {
        // Capturing inside an effect or renderer animation changes what the
        // child would emit. Leave those paths on their regular painter.
        let viewport = self.visual_content_mask();
        let hitboxes = hitbox_range(&prepaint);
        let suppress_hover = plan.hover_held && !hitboxes.is_empty();
        let target = plan.paint_target(row);
        if self.next_frame.painter.is_capturing_blur()
            || self.scene_animation.is_some()
            || self.next_frame.hitboxes.slices(hitboxes.clone())
                .any(|(slice, _)| slice.iter().any(|hitbox| hitbox.content_mask != viewport))
            || (!suppress_hover && self.hits_scroll_row(&self.next_frame.hitboxes, hitboxes, Point::default()))
        {
            if !matches!(target, ScrollPaintTarget::BufferedRow { visible: false }) {
                item.paint(self, cx);
            }
            return;
        }
        let read_start = cx.entities.dependency_read_index();
        let start = self.paint_index();
        let previous_source = self.rendered_frame.scroll_rows.rows.get(&(plan.key, row))
            .map(|previous| Arc::clone(&previous.content));
        let row_height = match &plan.context.identity {
            RowListIdentity::Uniform(_, size) if plan.row_revision.is_some()
                && experimental_row_boundary_enabled() => Some(size.height),
            _ => None,
        };
        let text_system = row_height.map(|_| self.text_system.clone());
        let _text_access = text_system.as_ref().map(|text| text.record_row_accesses());
        let content = self.capture_scroll_paint(prepaint.origin, suppress_hover,
            previous_source.as_deref(), target, row_height, cx, |window, cx| item.paint(window, cx));
        if suppress_hover {
            self.restore_scroll_row_after_wheel(cx);
        }
        let paint = start..self.paint_index();
        self.publish_captured_row_damage(&content, &paint);
        let paint_reads = cx.entities.row_reads_since(read_start);
        if !paint_reads.states.is_empty() {
            prepaint.validation = StateReadValidation::default();
        }
        prepaint.reads.merge_replayed(&paint_reads);
        self.remember_scroll_row(plan, row, prepaint, paint, content, false);
    }

    fn paint_reused_scroll_row(
        &mut self,
        plan: &RowPlan,
        row: usize,
        prepaint: RowPrepaint,
        old_paint: Range<PaintIndex>,
        cx: &App,
    ) {
        let previous = &self.rendered_frame.scroll_rows.rows[&(plan.key, row)];
        let content = previous.content.clone();
        let same_placement = previous.prepaint.origin == prepaint.origin;
        let mouse_geometry_stale = previous.paint.has_mouse_listeners()
            && (previous.mouse_geometry_stale || !same_placement);
        let start = self.paint_index();
        let scale = self.scale_factor();
        let viewport = self.visual_content_mask();
        let delta = prepaint.origin.scale(scale) - content.origin.scale(scale);
        let old_range = old_paint.start.scene_index..old_paint.end.scene_index;
        let was_deferred = old_range.len() == 1 && matches!(
            self.rendered_frame.scene().paint_operations.view(old_range.start),
            Some(crate::scene::PaintOperationRef::DeferredScroll(_))
        );
        // Both List and UniformList enter here after validating input and
        // content dependencies. Keep the existing row's source alive and
        // replace only its native placement. New rows still paint normally.
        let target = plan.paint_target(row);
        let deferred = (!same_placement || was_deferred || matches!(target, ScrollPaintTarget::BufferedRow { .. }))
            && self.platform_window.supports_deferred_scroll()
            && self.scene_animation.is_none()
            && target.placement(&content, viewport, scale, delta)
                .is_some_and(|placement| self.next_frame.painter.push_scroll_placement_against(
                    self.rendered_frame.scene(), old_range.clone(), placement,
                ));
        if !deferred && !matches!(target, ScrollPaintTarget::BufferedRow { visible: false }) {
            if same_placement && !was_deferred {
                self.replay_validated_scene(old_range);
            } else {
                content.replay(&mut self.next_frame.painter, viewport.scale(scale), delta);
            }
        }
        self.replay_validated_paint_records(&old_paint);
        if mouse_geometry_stale || (!hitbox_range(&prepaint).is_empty() && plan.hover_held) {
            self.restore_scroll_row_after_wheel(cx);
        }
        let paint = start..self.paint_index();
        self.publish_captured_row_damage(&content, &paint);
        // Font discovery can race an already admitted row between
        // measurement, prepaint and paint. Keep its visible non-text
        // replay for this frame, but never retain old glyph content
        // under the newly published font generation.
        if old_paint.start.line_layout_index.components().0 != self.text_system.font_generation() {
            self.refresh();
            return;
        }
        self.remember_scroll_row(plan, row, prepaint, paint, content, mouse_geometry_stale);
    }

    /// All captured owners refer to the same root marker, but each has
    /// its own projected frozen primitive coverage on deferred paths.
    /// Root replay coordinates remain unchanged.
    fn publish_captured_row_damage(&mut self, content: &ScrollPaint, paint: &Range<PaintIndex>) {
        if !content.has_captured_views() { return; }
        let range = paint.start.scene_index..paint.end.scene_index;
        if range.is_empty() { return; }
        if let Some(bounds) = self.next_frame.scene().bounds_for_range(range.clone()) {
            let mut owners = SmallVec::<[(crate::EntityId, Bounds<crate::ScaledPixels>); 4]>::new();
            if range.len() == 1
                && let Some(crate::scene::PaintOperationRef::DeferredScroll(placement)) =
                    self.next_frame.scene().paint_operations.view(range.start)
            {
                owners.extend(placement.captured_owner_bounds());
            } else {
                owners.extend(content.captured_view_slots().map(|(_, owner)| (owner, bounds)));
            }
            self.fold_view_bounds(range.clone(), Some(bounds));
            for (owner, owner_bounds) in owners {
                self.next_frame.record_retained_scene_segment(owner, owner_bounds, range.clone());
            }
        }
    }

    fn restore_scroll_row_after_wheel(&mut self, cx: &App) {
        let owner = self.current_view();
        self.scroll_hover.row_owners.insert(owner);
        self.schedule_scroll_hover_restore(cx);
    }

    pub(super) fn publish_row_membership_coverage(&mut self) {
        let frame = &mut self.next_frame;
        let mut membership = std::mem::take(&mut frame.scroll_rows.membership);
        membership.publish_registered(frame, self.text_system.text_accesses(TextAccessSource::Committed));
        frame.scroll_rows.membership = membership;
    }

    fn remember_scroll_row(
        &mut self,
        plan: &RowPlan,
        row: usize,
        mut prepaint: RowPrepaint,
        paint: Range<PaintIndex>,
        content: Arc<ScrollPaint>,
        mouse_geometry_stale: bool,
    ) {
        if !content.has_captured_views() {
            prepaint.view_slots = 0..0;
        }
        if let Some((_, claims)) = prepaint.layout_claims.as_mut() {
            self.layout_engine.as_ref().expect("native layout engine")
                .resolve_claim_blocks_in_place(claims);
        }
        // A row replay descriptor belongs to the root paint stream,
        // not to the temporary capture's source-local operation stream.
        if self.next_frame.painter.scroll_capture_index().is_some() { return; }
        // Coordinates are already available at capture. Accumulate one
        // envelope per paint-order run only on placement-capable frames.
        // A later prepaint rollback invalidates this build-only seed.
        let seed = (self.next_frame.scroll_rows.membership.collect_coverage
            && !self.next_frame.scroll_rows.membership.registration_invalid)
            .then(|| RowCoverageSeed::row(plan.context.owner, prepaint.records.clone(),
                paint.clone(), prepaint.view_slots.clone()));
        let Some(paint) = RetainedPaintRange::capture(self.next_frame.scene(), &self.next_frame.accessed_element_states, &self.next_frame.mouse_listeners, &self.next_frame.input_handlers, self.text_system.text_accesses(TextAccessSource::Current), paint) else { return; };
        let Some(records) = RetainedPrepaintRange::capture(&self.next_frame.accessed_element_states, &self.next_frame.hitboxes, &self.next_frame.dispatch_tree, self.text_system.text_accesses(TextAccessSource::Current), prepaint.records) else { return; };
        let view_slots = if prepaint.view_slots.is_empty() { None } else {
            let Some(span) = RecordSpan::capture(&self.next_frame.view_retention_records, prepaint.view_slots) else { return; };
            Some(span)
        };
        let mut prepaint = RowPrepaint {
            row_revision: prepaint.row_revision, fixed_input_clip: prepaint.fixed_input_clip,
            origin: prepaint.origin, records, view_slots,
            reads: prepaint.reads, validation: prepaint.validation, layout_claims: prepaint.layout_claims,
        };
        let key = (plan.key, row);
        let previous = &self.rendered_frame.scroll_rows;
        let next = &mut self.next_frame.scroll_rows;
        let old = previous.rows.get(&key);
        if let Some(old) = old {
            let reads = &old.prepaint.reads;
            if !Rc::ptr_eq(&reads.entities, &prepaint.reads.entities)
                && reads.entities == prepaint.reads.entities
            {
                prepaint.reads.entities = reads.entities.clone();
            }
            if !Rc::ptr_eq(&reads.globals, &prepaint.reads.globals)
                && reads.globals == prepaint.reads.globals
            {
                prepaint.reads.globals = reads.globals.clone();
            }
            // Equal state observations are immutable and carry the same
            // proof. Adopt the old allocation even after a fresh capture.
            if !Rc::ptr_eq(&reads.states, &prepaint.reads.states)
                && reads.states == prepaint.reads.states
            {
                prepaint.reads.states = reads.states.clone();
                prepaint.validation = old.prepaint.validation.clone();
            }
        }
        let context = old.filter(|old| plan.matches_context(&old.context))
            .map_or_else(|| plan.context.clone(), |old| old.context.clone());
        if previous.rows.len() >= RowNotificationRouting::MIN_ROWS
            && !old.is_some_and(|old| {
                old.prepaint.reads.same_routes(&prepaint.reads)
                    && Rc::ptr_eq(&old.prepaint.reads.states, &prepaint.reads.states)
            })
        {
            next.changed_rows.push(key);
        }
        next.membership.record_registered(key, seed);
        if RowNotificationRouting::has_reads(&prepaint.reads) {
            let now = self.invalidator.row_notification_epoch();
            let epoch = plan.notification_epoch;
            if next.oldest_notification_epoch.is_none_or(|old| {
                now.wrapping_sub(epoch) > now.wrapping_sub(old)
            }) {
                next.oldest_notification_epoch = Some(epoch);
            }
        }
        next.rows.insert(
            key,
            RowRecord {
                revision: plan.revision,
                notification_epoch: plan.notification_epoch,
                context,
                prepaint,
                paint,
                content,
                mouse_geometry_stale,
            },
        );
    }

    pub(super) fn hits_scroll_row(&self, hitboxes: &super::frame::HitboxStore, range: Range<usize>, delta: Point<Pixels>) -> bool {
        !self.pointer_outside && hitboxes.any_at(range, self.mouse_position, delta)
    }
}

fn hitbox_range(prepaint: &RowPrepaint) -> Range<usize> {
    prepaint.records.start.hitboxes_index..prepaint.records.end.hitboxes_index
}

#[cfg(test)]
mod scoped_row_tests {
    use super::*;
    use crate::EntityId;

    #[test]
    fn structural_ancestor_edits_compose_only_owned_consecutive_domains() {
        let left = crate::bounds(crate::point(crate::px(0.), crate::px(0.)),
            crate::size(crate::px(20.), crate::px(10.))).scale(1.);
        let right = crate::bounds(crate::point(crate::px(20.), crate::px(0.)),
            crate::size(crate::px(20.), crate::px(10.))).scale(1.);
        let mut slots = vec![(3, 2..4), (0, 2..4), (1, 0..2), (0, 0..2)];
        let mut fragments = vec![(9, 2..4, right), (12, 2..4, right),
            (9, 0..2, left), (4, 0..2, left)];
        coalesce_structural_ancestor_edits(&mut slots, &mut fragments).unwrap();
        assert_eq!(slots, vec![(0, 0..4), (1, 0..2), (3, 2..4)]);
        assert_eq!(fragments, vec![(4, 0..2, left), (9, 0..4, left.union(&right)), (12, 2..4, right)]);
        assert!(coalesce_structural_ancestor_edits(
            &mut vec![(0, 0..1), (0, 2..3)], &mut Vec::new()).is_none());
        assert!(coalesce_structural_ancestor_edits(
            &mut Vec::new(), &mut vec![(9, 0..2, left), (9, 1..3, right)]).is_none());
    }

    #[gpui::test]
    fn visible_entity_rows_keep_content_and_owner_routes_on_sibling_updates(cx: &mut crate::TestAppContext) {
        use crate::{AppContext as _, Context, Entity, IntoElement, Render, Styled,
            UniformListScrollHandle, div, px, uniform_list_each};

        struct Leaf {
            renders: Rc<Cell<usize>>,
            changed: bool,
        }
        impl Render for Leaf {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().h(px(24.)).w_full().bg(if self.changed { crate::red() } else { crate::blue() })
            }
        }

        struct Rows {
            children: Rc<[Entity<Leaf>]>,
            scroll: UniformListScrollHandle,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let children = self.children.clone();
                uniform_list_each("entity-content-rows", children.len(), move |row, _, _| {
                    children[row].clone()
                })
                .with_item_height(px(24.))
                .with_row_revision(|_| 0)
                .track_scroll(self.scroll.clone())
                .w(px(200.)).h(px(120.))
            }
        }

        let roots = Rc::new(Cell::new(0));
        let counts: Vec<_> = (0..20).map(|_| Rc::new(Cell::new(0))).collect();
        let children: Rc<[Entity<Leaf>]> = cx.update(|cx| {
            counts.iter().map(|renders| cx.new(|_| Leaf {
                renders: renders.clone(), changed: false,
            })).collect::<Vec<_>>().into()
        });
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { children: children.clone(), scroll: UniformListScrollHandle::new(), renders: roots.clone() }
        });
        let first_id = children[0].entity_id();
        let second_id = children[1].entity_id();
        let old_source = cx.update(|window, app| {
            use crate::{PlatformInput, ScrollDelta, ScrollWheelEvent, point};
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            // Full cold-start frames intentionally do not enable row
            // replay. Establish real visible-row captures via the same
            // placement-scoped warmup as the nested boundary tests.
            for _ in 0..2 {
                window.dispatch_event(PlatformInput::ScrollWheel(ScrollWheelEvent {
                    position: point(px(8.), px(48.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-1.))),
                    ..Default::default()
                }), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let captured = &window.rendered_frame.scroll_rows.rows;
            let row = captured.values().find(|row|
                row.content.captured_view_slots().any(|(_, owner)| owner == second_id)
            ).expect("visible leaf Entity captured in its row source");
            assert!(window.rendered_frame.dispatch_tree.has_view_route(first_id));
            assert!(window.rendered_frame.dispatch_tree.has_view_route(second_id));
            assert!(window.rendered_frame.retained_scene_index.contains_key(&second_id));
            assert!(!window.rendered_frame.view_retention_records.iter().any(|slot|
                slot.owner == second_id && slot.record.is_some()));
            row.content.clone()
        });
        let before = (counts[0].get(), counts[1].get());
        cx.update(|_, app| {
            children[0].update(app, |leaf, cx| {
                leaf.changed = true;
                cx.notify();
            });
        });
        // Test App::flush_effects synchronously draws dirty windows after
        // the preceding update. Inspect that scoped notification frame,
        // not another unconditional draw with no scoped invalidation.
        cx.update(|window, _| {
            assert!(!window.invalidator.is_dirty(), "notification frame must be committed");
            assert!(counts[0].get() > before.0);
            assert_eq!(counts[1].get(), before.1);
            let row = window.rendered_frame.scroll_rows.rows.values().find(|row|
                row.content.captured_view_slots().any(|(_, owner)| owner == second_id)
            ).expect("unaffected sibling row remains captured");
            assert!(Arc::ptr_eq(&old_source, &row.content));
            assert!(window.rendered_frame.dispatch_tree.has_view_route(second_id));
            assert!(window.rendered_frame.view_retention_records.iter().any(|slot|
                slot.owner == second_id && slot.record.is_none()));
            let binding = window.rendered_frame.scroll_rows.row_placements.values()
                .next().expect("scoped notification retains row placement");
            assert!(!binding.buffered());
            assert!(binding.builder.is_some(), "scoped notification must publish a fresh visible row builder");
            assert!(window.test_present().is_accepted());
        });

        // The replayed child must keep its own dependency route: notify
        // after a sibling replay and verify it is actually rebuilt.
        cx.update(|_, app| {
            children[1].update(app, |leaf, cx| {
                leaf.changed = true;
                cx.notify();
            });
        });
        cx.update(|window, _| {
            assert!(!window.invalidator.is_dirty(), "sibling notification frame must be committed");
            assert!(counts[1].get() > before.1);
            assert!(window.rendered_frame.retained_scene_index.contains_key(&second_id));
            let binding = window.rendered_frame.scroll_rows.row_placements.values()
                .next().expect("second notification retains row placement");
            assert!(!binding.buffered());
            assert!(binding.builder.is_some(), "sibling notification must retain boundary capability");
            assert!(window.test_present().is_accepted());
        });

        // Warm up a nonaligned viewport and then move within the exact
        // same visible membership. Revision must not imply buffering.
        cx.update(|window, app| {
            use crate::{PlatformInput, ScrollDelta, ScrollWheelEvent, point};
            let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: point(px(8.), px(48.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            });
            for _ in 0..2 {
                window.dispatch_event(wheel(-1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let binding = window.rendered_frame.scroll_rows.row_placements.values()
                .next().expect("visible entity placement binding");
            assert!(binding.row_revision.is_some());
            assert!(!binding.buffered());
            assert_eq!(binding.visible, binding.captured);
            assert!(binding.builder.is_some(), "warm visible domain must own its builder");
            let before = counts.iter().map(|count| count.get()).collect::<Vec<_>>();
            let root_before = roots.get();
            window.dispatch_event(wheel(-1.), app);
            window.draw(app).clear();
            assert_eq!(counts.iter().map(|count| count.get()).collect::<Vec<_>>(), before);
            assert_eq!(roots.get(), root_before);
            assert!(window.test_present().is_accepted());

            // Crossing a row boundary must replace real owner routes,
            // reservations and root fragments without rebuilding the list.
            let (&key, binding) = window.rendered_frame.scroll_rows.row_placements.iter()
                .next().expect("committed leaf domain");
            let previous = binding.captured.clone();
            let kept = previous.start + 1;
            let source = window.rendered_frame.scroll_rows.rows[&(key, kept)].content.clone();
            assert!(binding.builder.is_some(), "stable placement must preserve the builder");
            window.dispatch_event(wheel(-24.), app);
            let binding = &window.rendered_frame.scroll_rows.row_placements[&key];
            assert!(binding.builder.is_some(), "wheel must preserve the committed builder until publication");
            let (_, _, visible) = binding.sample_uniform().expect("valid uniform scroll sample");
            assert_ne!(visible, binding.captured, "wheel must cross the visible membership");
            let membership = binding.boundary_membership().expect("independent visible leaf boundary");
            let entered: Vec<_> = membership.delta.entered.iter().cloned().flatten().collect();
            let exited: Vec<_> = membership.delta.exited.iter().cloned().flatten().collect();
            assert!(!entered.is_empty() && !exited.is_empty());
            window.draw(app).clear();
            assert_eq!(roots.get(), root_before);
            let frame = &window.rendered_frame;
            assert_eq!(frame.scroll_rows.row_placements[&key].captured, membership.captured);
            assert!(Arc::ptr_eq(&source, &frame.scroll_rows.rows[&(key, kept)].content));
            for row in 0..children.len() {
                let owner = children[row].entity_id();
                if entered.contains(&row) {
                    assert_eq!(counts[row].get(), before[row] + 1);
                    assert!(frame.dispatch_tree.has_view_route(owner));
                    assert!(frame.retained_scene_index.contains_key(&owner));
                    assert!(frame.view_retention_records.iter().any(|slot| slot.owner == owner));
                } else {
                    assert_eq!(counts[row].get(), before[row]);
                }
                if exited.contains(&row) {
                    assert!(!frame.dispatch_tree.has_view_route(owner));
                    assert!(!frame.retained_scene_index.contains_key(&owner));
                    assert!(!frame.view_retention_records.iter().any(|slot| slot.owner == owner));
                }
            }
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn nested_entity_boundary_retires_and_adopts_both_owner_routes(cx: &mut crate::TestAppContext) {
        use crate::{AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled,
            UniformListScrollHandle, PlatformInput, ScrollDelta, ScrollWheelEvent, div, point, px,
            uniform_list_each};

        struct Leaf;
        impl Render for Leaf {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().h(px(24.)).w_full().bg(crate::blue())
            }
        }
        struct Row {
            leaf: Entity<Leaf>,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Row {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().h(px(24.)).w_full().child(self.leaf.clone())
            }
        }
        struct Rows {
            children: Rc<[Entity<Row>]>,
            scroll: UniformListScrollHandle,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let children = self.children.clone();
                uniform_list_each("nested-entity-rows", children.len(), move |row, _, _| children[row].clone())
                    .with_item_height(px(24.)).with_row_revision(|_| 0)
                    .track_scroll(self.scroll.clone()).w(px(200.)).h(px(120.))
            }
        }
        let roots = Rc::new(Cell::new(0));
        let counts: Vec<_> = (0..20).map(|_| Rc::new(Cell::new(0))).collect();
        let (children, owners) = cx.update(|cx| {
            let mut children = Vec::new();
            let mut owners = Vec::new();
            for renders in &counts {
                let leaf = cx.new(|_| Leaf);
                let leaf_id = leaf.entity_id();
                let row = cx.new(|_| Row { leaf, renders: renders.clone() });
                owners.push([row.entity_id(), leaf_id]);
                children.push(row);
            }
            (Rc::<[Entity<Row>]>::from(children), owners)
        });
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { children: children.clone(), scroll: UniformListScrollHandle::new(), renders: roots.clone() }
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: point(px(8.), px(48.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            });
            for _ in 0..2 {
                window.dispatch_event(wheel(-1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let (&key, binding) = window.rendered_frame.scroll_rows.row_placements.iter().next().unwrap();
            let kept = binding.captured.start + 1;
            let source = window.rendered_frame.scroll_rows.rows[&(key, kept)].content.clone();
            assert_eq!(source.captured_view_slots().map(|(_, owner)| owner).collect::<Vec<_>>(), owners[kept].to_vec());
            let root_before = roots.get();
            let before: Vec<_> = counts.iter().map(|count| count.get()).collect();
            window.dispatch_event(wheel(-24.), app);
            let membership = window.rendered_frame.scroll_rows.row_placements[&key]
                .boundary_membership().expect("nested visible boundary");
            let entered: Vec<_> = membership.delta.entered.iter().cloned().flatten().collect();
            let exited: Vec<_> = membership.delta.exited.iter().cloned().flatten().collect();
            assert!(!entered.is_empty() && !exited.is_empty());
            window.draw(app).clear();
            assert_eq!(roots.get(), root_before);
            let frame = &window.rendered_frame;
            assert_eq!(frame.scroll_rows.row_placements[&key].captured, membership.captured);
            assert!(Arc::ptr_eq(&source, &frame.scroll_rows.rows[&(key, kept)].content));
            for (row, pair) in owners.iter().enumerate() {
                assert_eq!(counts[row].get(), before[row] + usize::from(entered.contains(&row)));
                for &owner in pair {
                    if entered.contains(&row) || exited.contains(&row) {
                        let present = entered.contains(&row);
                        assert_eq!(frame.dispatch_tree.has_view_route(owner), present);
                        assert_eq!(frame.retained_scene_index.contains_key(&owner), present);
                        assert_eq!(frame.view_retention_records.iter().any(|slot| slot.owner == owner), present);
                    }
                }
            }
            assert!(window.test_present().is_accepted());
        });
    }

    #[gpui::test]
    fn variable_owner_boundary_retires_and_adopts_native_ranges(cx: &mut crate::TestAppContext) {
        use crate::{AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled,
            UniformListScrollHandle, PlatformInput, ScrollDelta, ScrollWheelEvent, div, point, px,
            uniform_list_each};

        struct Leaf;
        impl Render for Leaf {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().h(px(24.)).w_full().bg(crate::blue())
            }
        }
        struct Row {
            leaf: Option<Entity<Leaf>>,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Row {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                // Vary only the captured Owner count. Every row needs
                // real paint, including those without a nested Leaf:
                // empty sources cannot publish a native row marker.
                let row = div().h(px(24.)).w_full().bg(crate::blue());
                if let Some(leaf) = &self.leaf { row.child(leaf.clone()) } else { row }
            }
        }
        struct Rows {
            children: Rc<[Entity<Row>]>,
            scroll: UniformListScrollHandle,
            renders: Rc<Cell<usize>>,
        }
        impl Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let children = self.children.clone();
                uniform_list_each("nested-entity-rows", children.len(), move |row, _, _| children[row].clone())
                    .with_item_height(px(24.)).with_row_revision(|_| 0)
                    .track_scroll(self.scroll.clone()).w(px(200.)).h(px(120.))
            }
        }
        let roots = Rc::new(Cell::new(0));
        let counts: Vec<_> = (0..20).map(|_| Rc::new(Cell::new(0))).collect();
        let (children, owners) = cx.update(|cx| {
            let mut children = Vec::new();
            let mut owners = Vec::new();
            for (index, renders) in counts.iter().enumerate() {
                let leaf = (index % 2 == 0).then(|| cx.new(|_| Leaf));
                let leaf_id = leaf.as_ref().map(|leaf| leaf.entity_id());
                let row = cx.new(|_| Row { leaf, renders: renders.clone() });
                let mut row_owners = vec![row.entity_id()];
                row_owners.extend(leaf_id);
                owners.push(row_owners);
                children.push(row);
            }
            (Rc::<[Entity<Row>]>::from(children), owners)
        });
        let (_, cx) = cx.add_window_view(|window, _| {
            window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
            Rows { children: children.clone(), scroll: UniformListScrollHandle::new(), renders: roots.clone() }
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: point(px(8.), px(48.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            });
            for _ in 0..2 {
                window.dispatch_event(wheel(-1.), app);
                window.draw(app).clear();
                assert!(window.test_present().is_accepted());
            }
            let (&key, binding) = window.rendered_frame.scroll_rows.row_placements.iter().next().unwrap();
            assert!(binding.captured.clone().any(|row| owners[row].len() == 1));
            assert!(binding.captured.clone().any(|row| owners[row].len() == 2));
            assert!(!binding.buffered());
            for row in binding.captured.clone() {
                let record = &window.rendered_frame.scroll_rows.rows[&(key, row)];
                assert_eq!(record.content.captured_view_slots().map(|(_, owner)| owner).collect::<Vec<_>>(), owners[row]);
                let range = record.paint.scene_range(window.rendered_frame.scene()).expect("native row scene span");
                assert_eq!(range.len(), 1, "row {row} must own a native marker");
                assert!(matches!(
                    window.rendered_frame.scene().paint_operations.view(range.start),
                    Some(crate::scene::PaintOperationRef::DeferredScroll(_))
                ), "row {row} must remain deferred");
            }
            assert!(binding.builder.is_some(), "complete visible native row domain must retain its builder");
            let kept = binding.captured.start + 1;
            let source = window.rendered_frame.scroll_rows.rows[&(key, kept)].content.clone();
            assert_eq!(source.captured_view_slots().map(|(_, owner)| owner).collect::<Vec<_>>(), owners[kept].to_vec());
            let root_before = roots.get();
            let before: Vec<_> = counts.iter().map(|count| count.get()).collect();
            window.dispatch_event(wheel(-24.), app);
            let membership = window.rendered_frame.scroll_rows.row_placements[&key]
                .boundary_membership().expect("nested visible boundary");
            let entered: Vec<_> = membership.delta.entered.iter().cloned().flatten().collect();
            let exited: Vec<_> = membership.delta.exited.iter().cloned().flatten().collect();
            assert!(!entered.is_empty() && !exited.is_empty());
            window.draw(app).clear();
            assert_eq!(roots.get(), root_before);
            let frame = &window.rendered_frame;
            assert_eq!(frame.scroll_rows.row_placements[&key].captured, membership.captured);
            assert!(Arc::ptr_eq(&source, &frame.scroll_rows.rows[&(key, kept)].content));
            for (row, pair) in owners.iter().enumerate() {
                assert_eq!(counts[row].get(), before[row] + usize::from(entered.contains(&row)));
                for &owner in pair {
                    if entered.contains(&row) || exited.contains(&row) {
                        let present = entered.contains(&row);
                        assert_eq!(frame.dispatch_tree.has_view_route(owner), present);
                        assert_eq!(frame.retained_scene_index.contains_key(&owner), present);
                        assert_eq!(frame.view_retention_records.iter().any(|slot| slot.owner == owner), present);
                    }
                }
            }
            assert!(window.test_present().is_accepted());
        });
    }

    #[test]
    fn sibling_row_run_preserves_relative_slots_and_builder_parent_after_variable_edit() {
        use super::super::frame::{BoundaryIndexSplices, PaintGeometry};
        use super::super::view_retention::ViewRecordSlot;
        use crate::{DispatchTree, ContentMask, TextStyle, Quad, point, px, size};
        const PREFIX: usize = 65;
        const ROWS: usize = 4096;
        const LIST: u64 = 7;
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = super::super::Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut fresh = super::super::Frame::new(DispatchTree::new(keymap, actions));
        let dispatch_root = old.dispatch_tree.push_node();
        for index in 0..PREFIX+ROWS {
            old.dispatch_tree.push_node();
            old.dispatch_tree.pop_node();
            old.view_retention_records.push(ViewRecordSlot {
                key: index as u64+1, owner: EntityId::from(index as u64+1), record: None,
            });
        }
        old.dispatch_tree.pop_node();
        old.dispatch_tree.freeze();
        for _ in 0..5 {
            fresh.dispatch_tree.push_node();
            fresh.dispatch_tree.pop_node();
            fresh.view_retention_records.push(ViewRecordSlot {
                key: 100_000, owner: EntityId::from(100_000_u64), record: None,
            });
        }
        fresh.dispatch_tree.freeze();
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.)));
        let mask = ContentMask::new(bounds);
        for _ in 0..ROWS {
            old.painter.insert_primitive(Quad {
                bounds: bounds.scale(1.), content_mask: ContentMask::new(bounds.scale(1.)),
                ..Default::default()
            });
        }
        old.painter.finish();
        old.publish(PaintGeometry::default(), None, true);
        fresh.painter.finish();
        let text = TextAccessContext::fixture();
        let context = Rc::new(ListContext {
            owner: EntityId::from(1_u64), versioned: true,
            identity: RowListIdentity::Uniform(GlobalElementId::default(), size(px(16.), px(16.))),
            item_count: ROWS, available_space: size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
            inherited: RetainedPaintContext {
                device_scale_factor: 1., opacity: 1., scale: 1., translation: Point::default(),
                element_offset: Point::default(), text_raster_scale: 1.,
                content_mask: mask, visual_content_mask: mask, text_style: TextStyle::default(), rem_size: px(16.),
            },
        });
        let content = ScrollPaint::empty_fixture();
        for index in 0..ROWS {
            let slot = PREFIX+index;
            let pre = PrepaintStateIndex { dispatch_tree_index: slot+1, ..Default::default() }
                ..PrepaintStateIndex { dispatch_tree_index: slot+2, ..Default::default() };
            let raw_paint = PaintIndex { scene_index: index, ..Default::default() }
                ..PaintIndex { scene_index: index+1, ..Default::default() };
            let records = RetainedPrepaintRange::capture(&old.accessed_element_states, &old.hitboxes,
                &old.dispatch_tree, text, pre.clone()).unwrap();
            let paint = RetainedPaintRange::capture(old.scene(), &old.accessed_element_states,
                &old.mouse_listeners, &old.input_handlers, text, raw_paint.clone()).unwrap();
            let view_slots = RecordSpan::capture(&old.view_retention_records, slot..slot+1).unwrap();
            old.scroll_rows.rows.insert((LIST, index), RowRecord {
                revision: 0, notification_epoch: 0, context: context.clone(),
                prepaint: RowPrepaint {
                    row_revision: 0, fixed_input_clip: true, origin: Point::default(), records,
                    view_slots: Some(view_slots), reads: RenderDependencies::default(),
                    validation: StateReadValidation::default(), layout_claims: None,
                },
                paint, content: content.clone(), mouse_geometry_stale: false,
            });
            old.scroll_rows.membership.record_registered((LIST, index),
                Some(RowCoverageSeed::row(context.owner, pre, raw_paint, slot..slot+1)));
        }
        let run = old.scroll_rows.membership.single_run(LIST).unwrap().1;
        let proof = RowBoundaryCoverage::capture_runs(&old, std::slice::from_ref(&run), text).unwrap();
        let cold_single = RowRunNode::build(std::slice::from_ref(&run));
        let cold_proof = cold_single.certificate(&old, text).unwrap();
        let expected = proof.phases.resolve(&old, text).unwrap();
        let actual = cold_proof.phases.resolve(&old, text).unwrap();
        assert!(actual.pre == expected.pre);
        assert!(actual.paint == expected.paint);
        assert!(cold_proof.slots == proof.slots);
        assert_eq!(cold_proof.owners, proof.owners);
        assert!(Rc::ptr_eq(&cold_proof, &cold_single.certificate(&old, text).unwrap()));
        // Publish the cold membership with the row map absent. The
        // registered phase coordinates, not a hidden row scan, must
        // produce the same native endpoints as the reference proof.
        let mut membership = std::mem::take(&mut old.scroll_rows.membership);
        assert_eq!(membership.registered.len(), 1);
        assert!(membership.runs.is_empty());
        membership.publish_coverage = true;
        let saved_rows = std::mem::take(&mut old.scroll_rows.rows);
        membership.publish_registered(&old, text);
        assert!(membership.registered.is_empty());
        assert!(membership.runs.is_empty());
        let root = membership.native.as_ref().unwrap();
        assert!(matches!(&root.kind, RowRunKind::Single(_)));
        let published = root.coverage.borrow().clone().unwrap();
        let expected = proof.phases.resolve(&old, text).unwrap();
        let actual = published.phases.resolve(&old, text).unwrap();
        assert!(actual.pre == expected.pre);
        assert!(actual.paint == expected.paint);
        assert!(published.slots == proof.slots);
        assert_eq!(published.owners, proof.owners);
        old.scroll_rows.rows = saved_rows;
        old.scroll_rows.membership = membership;
        // Exercise real aggregate phase and slot certificates over
        // several native ownership groups with the same fixture rows.
        let groups: Vec<_> = (0..ROWS).step_by(64).map(|start|
            RowRun { list: LIST, start, end: (start + 64).min(ROWS) }).collect();
        let aggregate = RowRunNode::build(&groups);
        let aggregate_proof = aggregate.certificate(&old, text).unwrap();
        let original = old.scroll_rows.rows[&(LIST, ROWS-1)].prepaint.view_slots.clone();
        let builder_parent = old.dispatch_tree.node_identity(crate::DispatchNodeId(PREFIX+1)).unwrap();
        let empty = RecordSplicePlan::new(0, 0, &[]).unwrap();
        let scene = RecordSplicePlan::new(ROWS, 0, &[]).unwrap();
        let dispatch = RecordSplicePlan::new(old.dispatch_tree.len(), 5, &[(2..6, 0..5)]).unwrap();
        let slots = RecordSplicePlan::new(PREFIX+ROWS, 5, &[(1..5, 0..5)]).unwrap();
        let maps = BoundaryIndexSplices {
            scene: &scene, dispatch: &dispatch, hitboxes: &empty, states: &empty,
            state_prepaint_edits: None, mouse: &empty, ime: &empty, text: None, text_prepaint_edits: None,
        };
        let candidate = old.prepare_boundary_records(&fresh, &[], &empty, &empty, &dispatch, dispatch_root,
            &empty, &empty, true).unwrap();

        // Cutting a physical page that contains the first surviving
        // reservation must not be hidden by the unchanged logical extent.
        let cut = RecordSplicePlan::new(PREFIX+ROWS, 5, &[(64..65, 0..5)]).unwrap();
        let cut_candidate = ViewStructureSplice::prepare(&mut old, &fresh, &cut, &empty, &scene,
            &candidate.paint.scene, &[], &[], &[]).unwrap();
        assert!(proof.preserved(&old, &candidate, &maps, text, Some((&cut_candidate, &cut))).is_none());
        assert!(published.preserved(&old, &candidate, &maps, text, Some((&cut_candidate, &cut))).is_none());
        assert!(aggregate_proof.preserved(&old, &candidate, &maps, text, Some((&cut_candidate, &cut))).is_none());
        drop(cut_candidate);

        let structure = ViewStructureSplice::prepare(&mut old, &fresh, &slots, &empty, &scene,
            &candidate.paint.scene, &[], &[], &[]).unwrap();
        // The warm proof must not enumerate the retained row map at all.
        let saved_rows = std::mem::take(&mut old.scroll_rows.rows);
        assert!(proof.preserved(&old, &candidate, &maps, text, Some((&structure, &slots))).is_some());
        assert!(published.preserved(&old, &candidate, &maps, text, Some((&structure, &slots))).is_some());
        let mut certified = 0;
        aggregate.visit_unpreserved(0, &[], &mut |node| {
            certified += 1;
            node.certificate(&old, text).is_some_and(|proof|
                proof.preserved(&old, &candidate, &maps, text, Some((&structure, &slots))).is_some())
        }, &mut |_| panic!("stable native group must not enumerate row records")).unwrap();
        assert_eq!(certified, 1);
        // Topology routes use the encoded EntityId, not its slot index.
        let owner = context.owner.as_u64();
        assert_eq!(aggregate_proof.owners, (owner, owner));
        let owners = [EntityId::from(100_000_u64).as_u64()];
        assert_ne!(owners[0], owner);
        let changes = TopologyChanges { scene: &scene, moved: &[], owners: Some(&owners) };
        let mut visited_groups = 0;
        aggregate.visit_topology(&mut |node| {
            visited_groups += 1;
            node.coverage.borrow().as_ref().is_some_and(|proof|
                proof.preserves_topology(&old, &changes))
        }, &mut |_| panic!("disjoint topology must keep the entire native group")).unwrap();
        assert_eq!(visited_groups, 1);
        let affected = [owner];
        let changes = TopologyChanges { scene: &scene, moved: &[], owners: Some(&affected) };
        let mut invalidated = 0;
        aggregate.visit_topology(&mut |node| node.coverage.borrow().as_ref().is_some_and(|proof|
            proof.preserves_topology(&old, &changes)), &mut |_| {
            invalidated += 1;
            Some(())
        }).unwrap();
        assert_eq!(invalidated, groups.len());
        // A topology query must not discard the phase certificates.
        assert!(aggregate.coverage.borrow().is_some());
        old.scroll_rows.rows = saved_rows;
        let record = &old.scroll_rows.rows[&(LIST, ROWS-1)];
        let prepaint = record.prepaint.records.resolve(&old.accessed_element_states,
            &old.hitboxes, &old.dispatch_tree, text).unwrap();
        let paint = record.paint.resolve(old.scene(), &old.accessed_element_states,
            &old.mouse_listeners, &old.input_handlers, text).unwrap();
        let (prepaint_delta, paint_delta) = record.phase_delta(&old, &candidate, text, false,
            maps.retained_prepaint(&prepaint).unwrap(), maps.retained_paint(&paint).unwrap()).unwrap();
        assert!(prepaint_delta.is_none());
        assert!(paint_delta.is_none());
        assert!(structure.preserves_row_slots(record.view_slot_range(&old).unwrap(), &slots));
        assert_eq!(candidate.dispatch.tree().resolve_node_identity(builder_parent), Some(crate::DispatchNodeId(PREFIX+2)));
        drop(structure.adopt(&mut old, &mut fresh));
        drop(candidate.dispatch.adopt(&mut old.dispatch_tree));
        let record = &old.scroll_rows.rows[&(LIST, ROWS-1)];
        assert_eq!(record.prepaint.view_slots, original);
        assert_eq!(record.view_slot_range(&old), Some(PREFIX+ROWS..PREFIX+ROWS+1));
        assert_eq!(record.dispatch_span(&old), Some(PREFIX+ROWS+1..PREFIX+ROWS+2));
    }

    #[test]
    fn registration_coverage_discards_incomplete_and_rolled_back_envelopes() {
        let seed = || RowCoverageSeed::row(EntityId::from(1_u64),
            PrepaintStateIndex::default()..PrepaintStateIndex::default(),
            PaintIndex::default()..PaintIndex::default(), 0..0);
        let mut runs = RowRuns::default();
        runs.record_registered((1, 0), Some(seed()));
        runs.record_registered((1, 1), None);
        assert_eq!(runs.registered.len(), 1);
        assert!(runs.registered[0].1.is_none());
        runs.record_registered((2, 0), Some(seed()));
        assert!(runs.registered[1].1.is_some());
        runs.invalidate_registration();
        runs.record_registered((3, 0), Some(seed()));
        assert!(runs.registration_invalid);
        assert!(runs.registered.is_empty());
        assert_eq!(runs.iter().count(), 3);
        runs.clear();
        assert!(!runs.registration_invalid);
        assert!(!runs.collect_coverage);
    }

    #[test]
    fn registered_membership_promotes_prefix_and_restores_flat_on_rejection() {
        let seed = || RowCoverageSeed::row(EntityId::from(1_u64),
            PrepaintStateIndex::default()..PrepaintStateIndex::default(),
            PaintIndex::default()..PaintIndex::default(), 0..0);
        let mut runs = RowRuns::default();
        runs.record_registered((9, 0), None);
        runs.record_registered((9, 1), Some(seed()));
        assert!(runs.runs.is_empty());
        assert_eq!(runs.registered.len(), 1);
        assert!(runs.registered[0].1.is_none());
        runs.record_registered((3, 0), Some(seed()));
        runs.record_registered((9, 2), Some(seed()));
        runs.record_registered((3, 0), Some(seed()));
        assert_eq!(runs.len(), 4);
        let before = runs.iter().copied().collect::<Vec<_>>();
        runs.discard_registration();
        assert!(runs.registered.is_empty());
        assert_eq!(runs.runs, before);
        runs.normalize();
        assert_eq!(runs.runs, [
            RowRun { list: 3, start: 0, end: 1 },
            RowRun { list: 9, start: 0, end: 3 },
        ]);
        runs.prepare_native();
        assert_eq!(runs.single_run(9).unwrap().1.end, 3);
    }

    #[test]
    fn boundary_reservation_span_requires_exact_capture_order_and_length() {
        use super::super::view_retention::ViewRecordSlot;
        let first = crate::EntityId::from(1_u64);
        let second = crate::EntityId::from(2_u64);
        let slots = [
            ViewRecordSlot { key: 7, owner: first, record: None },
            ViewRecordSlot { key: 7, owner: second, record: None },
        ];
        assert!(matches_captured_reservations(slots.iter(), [(7, first), (7, second)].into_iter()));
        assert!(!matches_captured_reservations(slots.iter(), [(7, second), (7, first)].into_iter()));
        assert!(!matches_captured_reservations(slots.iter(), [(7, first)].into_iter()));
        assert!(!matches_captured_reservations(slots.iter(), [(7, first), (7, second), (9, first)].into_iter()));
    }

    #[test]
    fn visible_range_delta_matches_membership_union_and_difference() {
        for a in 0..8 {
            for b in a..8 {
                for c in 0..8 {
                    for d in c..8 {
                        let old = a..b;
                        let new = c..d;
                        let delta = VisibleRangeDelta::between(&old, &new);
                        for row in 0..8 {
                            assert_eq!(delta.kept.contains(&row), old.contains(&row) && new.contains(&row));
                            assert_eq!(delta.entered.iter().any(|r| r.contains(&row)), new.contains(&row) && !old.contains(&row));
                            assert_eq!(delta.exited.iter().any(|r| r.contains(&row)), old.contains(&row) && !new.contains(&row));
                            assert_eq!(delta.changes_marker(row), old.contains(&row) || new.contains(&row));
                        }
                        assert_eq!(delta.marker_count(), (0..8).filter(|&row| old.contains(&row) || new.contains(&row)).count());
                    }
                }
            }
        }
    }

    #[test]
    fn row_input_moves_coalesce_adjacent_spans_but_reject_overlap() {
        let mut moves = SmallVec::new();
        let delta = crate::point(crate::px(0.), crate::px(-2.));
        let other = crate::point(crate::px(0.), crate::px(-3.));
        append_row_input_move(&mut moves, 1..3, delta).unwrap();
        append_row_input_move(&mut moves, 3..5, delta).unwrap();
        append_row_input_move(&mut moves, 7..8, delta).unwrap();
        append_row_input_move(&mut moves, 8..9, other).unwrap();
        assert_eq!(moves.as_slice(), &[(1..5, delta), (7..8, delta), (8..9, other)]);
        assert!(matches!(append_row_input_move(&mut moves, 8..10, other), Err(Outcome::InputRecords)));
    }

    #[test]
    fn independent_boundary_membership_matches_directional_overscan() {
        use crate::{point, px};
        let old = uniform_capture_range(&(10..16), 100, true, point(px(0.), px(-240.)), None);
        assert_eq!(old, 7..19);
        let forward = uniform_capture_range(&(18..24), 100, true,
            point(px(0.), px(-432.)), Some(point(px(0.), px(-240.))));
        assert_eq!(forward, 16..27);
        let delta = VisibleRangeDelta::between(&old, &forward);
        assert_eq!(delta.kept, 16..19);
        assert_eq!(delta.entered, [16..16, 19..27]);
        assert_eq!(delta.exited, [7..16, 19..19]);
        let reverse = uniform_capture_range(&(0..6), 100, true,
            Point::default(), Some(point(px(0.), px(-432.))));
        assert_eq!(reverse, 0..8);
        let jump = VisibleRangeDelta::between(&forward, &reverse);
        assert!(jump.kept.is_empty());
        assert_eq!(jump.entered[0], reverse);
        assert_eq!(jump.exited[0], forward);
        assert_eq!(uniform_capture_range(&(96..100), 100, false, Point::default(), None), 94..100);
    }

    #[test]
    fn uniform_placement_membership_uses_the_normal_materialization_formula() {
        use crate::px;
        let range = |y| uniform_visible_range(px(y), px(24.), px(120.), px(0.), 100);
        assert_eq!(range(0.), 0..5);
        assert_eq!(range(-1.), 0..6);
        assert_eq!(range(-2.), 0..6);
        assert_eq!(range(-23.), 0..6);
        assert_eq!(range(-24.), 1..6);
        assert_eq!(range(-25.), 1..7);
        assert_eq!(uniform_visible_range(px(-100.), px(24.), px(120.), px(4.), 6), 4..6);
    }

    #[test]
    fn row_run_retirement_matches_exhaustive_membership_difference() {
        fn runs(mask: u32) -> RowRuns {
            let mut runs = RowRuns::default();
            for index in 0..6 {
                if mask & (1 << index) != 0 {
                    runs.record((1, index));
                }
            }
            runs.normalize();
            runs
        }
        for old in 0..64 {
            for new in 0..64 {
                let mut retired = 0;
                runs(old).visit_retired(&runs(new), |run| {
                    assert_eq!(run.list, 1);
                    for index in run.start..run.end {
                        assert_eq!(retired & (1 << index), 0);
                        retired |= 1 << index;
                    }
                });
                assert_eq!(retired, old & !new);
            }
        }
    }

    #[test]
    fn row_domain_edits_shift_only_paint_phase_offsets() {
        let mut domain = RowDomainEdits {
            states: [2..4, 1..3],
            text: [[1..2, 0..0], [3..5, 2..2]],
            hitboxes: 2..3,
            ..Default::default()
        };
        domain.shift_paint(7, [8, 4]).unwrap();
        assert_eq!(domain.states, [2..4, 8..10]);
        assert_eq!(domain.text, [[1..2, 0..0], [11..13, 6..6]]);
        assert_eq!(domain.hitboxes, 2..3);
    }

    #[test]
    fn retained_phase_delta_recaptures_only_changed_anchors() {
        assert_eq!(phase_delta::<u32, _>(false, 4..8,
            |range| *range == (4..8), |_| panic!("stable native descriptor must not be recaptured")), Some(None));
        assert_eq!(phase_delta(false, 4..8,
            |range| *range == (3..7), |range| Some(range.len())), Some(Some(4)));
        assert_eq!(phase_delta(false, 4..4,
            |_| false, |range| Some(range.start)), Some(Some(4)));
        assert_eq!(phase_delta(true, 4..8,
            |_| panic!("fresh records must not match committed anchors"), |range| Some(range.end)), Some(Some(8)));
        assert_eq!(phase_delta::<u32, _>(false, 4..8, |_| false, |_| None), None);
    }

    #[test]
    fn sibling_runs_exclude_only_changed_native_slots() {
        let mut runs = RowRuns::default();
        for list in (1..4097).rev() {
            runs.record((list, 0));
            if list == 7 { runs.record((list, 2)); }
        }
        runs.normalize();
        let mut changed = [runs.single_run(3).unwrap().0, runs.single_run(4096).unwrap().0];
        changed.sort_unstable();
        runs.prepare_native();
        let mut siblings = Vec::new();
        runs.visit_unpreserved(&changed, |_| false, |run| {
            siblings.push(run);
            Some(())
        }).unwrap();
        assert_eq!(siblings.len(), 4095);
        assert!(siblings.iter().all(|run| run.list != 3 && run.list != 4096));
        assert_eq!(siblings.iter().filter(|run| run.list == 7).count(), 2);
    }

    #[test]
    fn native_topology_changes_exclude_disjoint_scene_and_exact_owners() {
        let scene = RecordSplicePlan::new(1000, 3, &[(500..501, 0..3)]).unwrap();
        let owners = [17, 42];
        let moved = [TopologyMovement { list: Some(5), scene: 700..710 },
            TopologyMovement { list: None, scene: 900..910 }];
        let changes = TopologyChanges { scene: &scene, moved: &moved, owners: Some(&owners) };
        assert!(changes.preserves(20..30, (1, 10), None));
        assert!(changes.preserves(800..810, (43, 99), None));
        assert!(!changes.preserves(20..30, (17, 17), None));
        assert!(!changes.preserves(20..30, (16, 43), None));
        assert!(!changes.preserves(499..500, (1, 10), None));
        assert!(!changes.preserves(705..720, (1, 10), None));
        assert!(changes.preserves(705..720, (1, 10), Some(5)));
        assert!(!changes.preserves(705..720, (1, 10), Some(6)));
        assert!(!changes.preserves(905..920, (1, 10), Some(5)));
        let unknown = TopologyChanges { scene: &scene, moved: &[], owners: None };
        assert!(!unknown.preserves(20..30, (1, 10), None));
    }

    #[test]
    fn sparse_native_membership_skips_unrelated_run_groups() {
        let mut runs = RowRuns::default();
        for list in 0..4096 { runs.record((list, 0)); }
        runs.normalize();
        runs.prepare_native();
        let changed = [runs.single_run(2048).unwrap().0];
        let mut certified = 0;
        let mut visited = Vec::new();
        runs.visit_unpreserved(&changed, |_| { certified += 1; true }, |run| {
            visited.push(run.list);
            Some(())
        }).unwrap();
        assert!(certified <= 12);
        assert!(visited.len() < ROW_RUN_LEAF);
        assert!(!visited.contains(&2048));
        assert_eq!(runs.iter().count(), 4096);
        runs.replace(changed[0], 2048, 10..15);
        assert_eq!(runs.single_run(2048).unwrap().1.start, 10);
    }

    #[test]
    fn native_membership_isolates_large_runs_and_retires_across_storage_modes() {
        let mut old = RowRuns::default();
        for list in 0..8 {
            for row in 0..1000 { old.record((list, row)); }
        }
        old.normalize();
        old.prepare_native();
        let mut stack = vec![old.native.as_deref().unwrap()];
        let mut single = 0;
        while let Some(node) = stack.pop() {
            match &node.kind {
                RowRunKind::Single(_) => single += 1,
                RowRunKind::Leaf(_) => panic!("large runs should use inline singletons"),
                RowRunKind::Branch(children) => stack.extend(children.iter()),
            }
        }
        assert_eq!(single, 8);
        let changed = [old.single_run(3).unwrap().0];
        old.visit_unpreserved(&changed, |_| true, |_| {
            panic!("large stable sibling must not share a changed leaf")
        }).unwrap();
        let mut next = RowRuns::default();
        for list in 0..8 {
            for row in 1..1000 { next.record((list, row)); }
        }
        next.normalize();
        let mut retired = Vec::new();
        old.visit_retired(&next, |run| retired.push(run));
        assert_eq!(retired, (0..8).map(|list| RowRun { list, start: 0, end: 1 }).collect::<Vec<_>>());
        next.prepare_native();
        let mut native_retired = Vec::new();
        old.visit_retired(&next, |run| native_retired.push(run));
        assert_eq!(native_retired, retired);
    }

    #[test]
    fn row_run_replacement_preserves_independent_list_membership() {
        let mut runs = RowRuns::default();
        for key in [(9, 5), (9, 6), (3, 1), (3, 2), (7, 0), (7, 2)] {
            runs.record(key);
        }
        runs.normalize();
        let (slot, run) = runs.single_run(3).unwrap();
        assert_eq!(run, RowRun { list: 3, start: 1, end: 3 });
        assert!(runs.single_run(7).is_none());
        assert!(runs.single_run(4).is_none());
        runs.prepare_native();
        runs.replace(slot, 3, 4..8);
        assert_eq!(runs.iter().copied().collect::<Vec<_>>(), [
            RowRun { list: 3, start: 4, end: 8 },
            RowRun { list: 7, start: 0, end: 1 },
            RowRun { list: 7, start: 2, end: 3 },
            RowRun { list: 9, start: 5, end: 7 },
        ]);
    }

    #[test]
    fn row_run_retirement_preserves_holes_and_multiple_list_identities() {
        let mut old = RowRuns::default();
        for key in [(9, 5), (9, 6), (3, 1), (3, 3), (3, 2), (9, 8), (3, 3)] {
            old.record(key);
        }
        old.normalize();
        assert_eq!(old.runs, [
            RowRun { list: 3, start: 1, end: 4 },
            RowRun { list: 9, start: 5, end: 7 },
            RowRun { list: 9, start: 8, end: 9 },
        ]);
        let mut new = RowRuns::default();
        for key in [(9, 6), (3, 2), (9, 7), (9, 8)] {
            new.record(key);
        }
        new.normalize();
        let mut retired = Vec::new();
        old.visit_retired(&new, |run| retired.extend((run.start..run.end).map(|row| (run.list, row))));
        assert_eq!(retired, [(3, 1), (3, 3), (9, 5)]);
        old.visit_retired(&old, |_| panic!("identical membership has no retirements"));
    }

    #[test]
    fn state_identity_routes_share_edges_across_versions_and_retire() {
        let state = crate::StateVersion::default();
        let other = crate::StateVersion::placement();
        let a = (1, 0);
        let b = (1, 1);
        let first = RenderDependencies {
            states: Rc::from([StateRead::new(&state), StateRead::new(&other)]),
            ..Default::default()
        };
        let second = RenderDependencies {
            states: Rc::from([StateRead::new(&state)]),
            ..Default::default()
        };
        let mut routing = RowNotificationRouting::default();
        routing.update(a, None, Some(&first));
        routing.update(b, None, Some(&second));
        let cursor = StateMutationCursor::current();
        state.bump();
        cursor.visit_since(16, |identity| routing.mark_state(identity)).unwrap();
        assert_eq!(routing.state_dirty, FxHashSet::from_iter([a, b]));
        let refreshed = RenderDependencies {
            states: Rc::from([StateRead::new(&other), StateRead::new(&state)]),
            ..Default::default()
        };
        routing.update(a, Some(&first), Some(&refreshed));
        assert_eq!(routing.edges[&RowDependencyKey::State(first.states[0].id())].len(), 2);
        routing.update(b, Some(&second), None);
        routing.state_dirty.clear();
        let cursor = StateMutationCursor::current();
        drop(other);
        cursor.visit_since(16, |identity| routing.mark_state(identity)).unwrap();
        assert_eq!(routing.state_dirty, FxHashSet::from_iter([a]));
        routing.update(a, Some(&refreshed), None);
        assert!(routing.edges.is_empty());
    }

    #[test]
    fn shared_row_readers_promote_and_retire_without_duplicates() {
        let mut readers = RowReaders::default();
        for index in 0..64 {
            readers.insert((1, index));
            readers.insert((1, index));
        }
        assert!(matches!(&readers, RowReaders::Many(_)));
        assert_eq!(readers.len(), 64);
        for index in 0..62 {
            readers.remove((1, index));
        }
        assert!(matches!(&readers, RowReaders::Small(_)));
        let mut remaining = Vec::new();
        readers.visit(|row| remaining.push(row));
        remaining.sort_unstable();
        assert_eq!(remaining, [(1, 62), (1, 63)]);
        readers.remove((1, 62));
        readers.remove((1, 63));
        assert!(readers.is_empty());
    }

    #[test]
    fn boundary_retirement_counts_only_departing_edges() {
        let model = EntityId::from(1);
        let other = EntityId::from(2);
        let global = TypeId::of::<u32>();
        let a = RenderDependencies {
            entities: Rc::from([model]),
            globals: Rc::from([(global, Some(true))]),
            ..Default::default()
        };
        let b = RenderDependencies {
            entities: Rc::from([model, other]),
            globals: Rc::from([(global, None)]),
            ..Default::default()
        };
        let mut routing = RowNotificationRouting::default();
        for row in 0..64 { routing.update((1, row), None, Some(&a)); }
        routing.update((1, 64), None, Some(&b));
        let mut counts = FxHashMap::from_iter([
            (RowDependencyKey::Entity(model), 64),
            (RowDependencyKey::Global(global, Some(true)), 64),
        ]);
        let (retired, surviving) = routing.boundary_retirement_reads(&counts, |_| Some(true)).unwrap();
        assert_eq!(retired.entities.as_ref(), &[model]);
        assert_eq!(retired.globals.as_ref(), &[(global, Some(true))]);
        assert_eq!(surviving.entities.as_ref(), &[model]);
        assert!(surviving.globals.is_empty());
        // Preparing retirement never mutates the committed index.
        assert_eq!(routing.edges[&RowDependencyKey::Entity(model)].len(), 65);
        for row in 0..64 { routing.update((1, row), Some(&a), None); }
        counts.clear();
        counts.insert(RowDependencyKey::Entity(model), 1);
        counts.insert(RowDependencyKey::Global(global, None), 1);
        let (retired, surviving) = routing.boundary_retirement_reads(&counts, |_| Some(true)).unwrap();
        assert_eq!(retired.globals.as_ref(), &[(global, None)]);
        assert!(surviving.entities.is_empty());
        assert!(surviving.globals.is_empty());
        counts.insert(RowDependencyKey::Entity(model), 2);
        assert!(routing.boundary_retirement_reads(&counts, |_| Some(true)).is_none());
        counts.clear();
        counts.insert(RowDependencyKey::Entity(other), 0);
        assert!(routing.boundary_retirement_reads(&counts, |_| Some(true)).is_none());
    }

    #[test]
    fn boundary_retirement_does_not_treat_other_owner_rows_as_local_readers() {
        let model = EntityId::from(1);
        let global = TypeId::of::<u32>();
        let reads = RenderDependencies {
            entities: Rc::from([model]), globals: Rc::from([(global, None)]),
            ..Default::default()
        };
        let mut routing = RowNotificationRouting::default();
        for row in [(1, 0), (1, 1), (2, 0)] {
            routing.update(row, None, Some(&reads));
        }
        let counts = FxHashMap::from_iter([
            (RowDependencyKey::Entity(model), 2),
            (RowDependencyKey::Global(global, None), 2),
        ]);
        let (retired, kept) = routing.boundary_retirement_reads(&counts, |row| Some(row.0 == 1)).unwrap();
        assert_eq!(retired.entities.as_ref(), &[model]);
        assert_eq!(retired.globals.as_ref(), &[(global, None)]);
        assert!(kept.entities.is_empty() && kept.globals.is_empty());
        let (retired, kept) = routing.boundary_retirement_reads(&counts, |_| Some(true)).unwrap();
        assert_eq!(retired.entities.as_ref(), kept.entities.as_ref());
        assert_eq!(retired.globals.as_ref(), kept.globals.as_ref());
        assert!(routing.boundary_retirement_reads(&counts, |row| Some(row.0 == 2)).is_none());
    }

    #[test]
    fn row_routes_preserve_common_edges_and_observation_order() {
        let model = EntityId::from(1);
        let other = EntityId::from(2);
        let global = TypeId::of::<u32>();
        let a = (10, 0);
        let b = (10, 1);
        let c = (10, 2);
        let reads = |entities, globals| RenderDependencies {
            entities, globals, ..Default::default()
        };
        let first = reads(Rc::from([model]), Rc::from([(global, Some(true))]));
        let second = reads(Rc::from([model]), Rc::from([(global, None)]));
        let third = reads(Rc::from([other]), Rc::from([(global, Some(false))]));
        let mut routing = RowNotificationRouting::default();
        routing.update(a, None, Some(&first));
        routing.update(b, None, Some(&second));
        routing.update(c, None, Some(&third));
        let epoch = |row| Some(if row == b { 12 } else { 10 });
        routing.route(RowNotification::Entity(model), 11, 12, epoch);
        assert_eq!(routing.dirty, FxHashSet::from_iter([a]));
        routing.route(RowNotification::Global(global, false), 12, 12, epoch);
        assert_eq!(routing.dirty, FxHashSet::from_iter([a]));
        routing.route(RowNotification::Global(global, true), 13, 13, epoch);
        assert_eq!(routing.dirty, FxHashSet::from_iter([a, b, c]));
        routing.update(a, Some(&first), Some(&second));
        assert!(!routing.edges.contains_key(&RowDependencyKey::Global(global, Some(true))));
        assert_eq!(routing.edges[&RowDependencyKey::Entity(model)].len(), 2);
        routing.update(b, Some(&second), None);
        let mut remaining = Vec::new();
        routing.edges[&RowDependencyKey::Entity(model)].visit(|row| remaining.push(row));
        assert_eq!(remaining, [a]);
        routing.reset_cursor(13);
        routing.route(RowNotification::Entity(model), 14, 14, |_| Some(13));
        assert_eq!(routing.dirty, FxHashSet::from_iter([a]));
        routing.reset_cursor(u64::MAX);
        routing.route(RowNotification::Entity(model), 0, 0, |_| Some(u64::MAX));
        assert_eq!(routing.dirty, FxHashSet::from_iter([a]));
    }

    #[test]
    fn boundary_notification_publication_preserves_cursor_and_unrelated_dirty_rows() {
        let mut routing = RowNotificationRouting::default();
        let dirty = (1, 7);
        routing.reset_cursor(12);
        routing.dirty.insert(dirty);
        let oldest = routing.finish_boundary_notifications(15, Some(8), Some(14),
            || panic!("clean sparse adoption must not scan stable snapshots"));
        assert_eq!(oldest, Some(8));
        assert_eq!(routing.cursor, Some(12));
        assert!(routing.dirty.contains(&dirty));

        // A new snapshot older than the consumed cursor requires replay.
        let oldest = routing.finish_boundary_notifications(15, oldest, Some(11), || 10);
        assert_eq!(oldest, Some(10));
        assert_eq!(routing.cursor, Some(10));
        assert!(routing.dirty.is_empty());

        routing.overflow = true;
        assert_eq!(routing.finish_boundary_notifications(20, oldest, None, || 18), Some(18));
        assert_eq!(routing.cursor, Some(18));
        assert!(!routing.overflow);

        // Compare ages, not raw wrapped sequence values.
        routing.reset_cursor(u64::MAX);
        routing.dirty.insert(dirty);
        assert_eq!(routing.finish_boundary_notifications(1, Some(u64::MAX - 2), Some(0),
            || panic!("wrapped cursor remains valid")), Some(u64::MAX - 2));
        assert!(routing.dirty.contains(&dirty));
        assert_eq!(routing.finish_boundary_notifications(1, Some(u64::MAX - 2),
            Some(u64::MAX - 1), || u64::MAX - 1), Some(u64::MAX - 1));
        assert!(routing.dirty.is_empty());

        // An unbuilt index does not need an eager full-row pass.
        let mut routing = RowNotificationRouting::default();
        assert_eq!(routing.finish_boundary_notifications(15, None, Some(14),
            || panic!("unbuilt index is lazy")), Some(14));
        assert_eq!(routing.cursor, None);
    }

    #[test]
    fn unrelated_sibling_can_reuse_but_dirty_owner_or_ancestor_cannot() {
        let root = EntityId::from(1);
        let left = EntityId::from(2);
        let right = EntityId::from(3);
        let path = [root, right];
        let mut dirty = FxHashSet::from_iter([root, left]);
        let mut direct = FxHashSet::from_iter([left]);
        assert!(clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, false, false));
        direct.insert(root);
        assert!(!clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, false, false));
        direct.remove(&root);
        dirty.insert(right);
        assert!(!clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, false, false));
        assert!(clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, true, true));
        direct.insert(root);
        assert!(!clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, true, true));
        direct.remove(&root);
        direct.insert(right);
        assert!(clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, true, false));
        direct.insert(root);
        assert!(!clean_owner_path(right, &path, [right, root].into_iter(), &dirty, &direct, true, false));
        direct.remove(&root);
        direct.remove(&right);
        dirty.remove(&right);
        assert!(!clean_owner_path(right, &path, [right, left, root].into_iter(), &dirty, &direct, false, false));
        assert!(!clean_owner_path(right, &path, std::iter::empty(), &dirty, &direct, false, false));
    }
}

#[cfg(test)]
mod frame_scaling;
