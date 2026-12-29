//! Multi-gap frame splicing, adapted from GPUI Fast's layout/gap transaction
//! (Apache-2.0; Zed Industries and Longbridge). Recompute native layout when
//! needed and prove clean placement before replaying the retained fragments.

mod column;
pub(super) use column::Column;
use super::*;
use crate::{Element, IntoElement, TextAccessSource, ViewElement, ViewRequestLayout};
use crate::layout::{HeldLayout, LayoutClaimBlocks, PatchNodes};

pub(super) struct PrebuiltGap {
    key: u64,
    rebuild: Rc<ViewRebuild>,
    view: ViewElement,
    layout_id: LayoutId,
    state: ViewRequestLayout,
    claims: LayoutClaimBlocks,
    states: StateAccessBlocks,
    node: Option<DispatchNodeId>,
}

pub(crate) struct ViewSplice {
    pub(crate) anchor: RetainedViewRecord,
    kept: LayoutClaimBlocks,
    kept_states: StateAccessBlocks,
    held: Vec<HeldLayout>,
    gap_parents: smallvec::SmallVec<[(LayoutId, Option<LayoutId>); 4]>,
    transient_count: usize,
    parts: Vec<SplicePart>,
}

#[derive(Default)]
struct SplicePrepaintWork {
    spans: usize,
    batched_leaves: usize,
    batches: usize,
}

enum SplicePart {
    Clean(CleanPart),
    Dirty(RetainedViewRecord, Box<PrebuiltGap>),
    Ancestor(AncestorPart),
}

struct AncestorPart {
    key: u64,
    old: RetainedViewRecord,
    claims: LayoutClaimBlocks,
    states: StateAccessBlocks,
    // Number of following entries belonging to this retained ancestor.
    descendants: usize,
    prepaint: Option<Range<PrepaintStateIndex>>,
    reservation: Option<(ViewRetentionSlot, Range<usize>)>,
}

struct CleanPart {
    key: u64,
    source_index: usize,
    old: RetainedViewRecord,
    claims: LayoutClaimBlocks,
    states: StateAccessBlocks,
    prepaint: Option<Range<PrepaintStateIndex>>,
    reservation: Option<(ViewRetentionSlot, Range<usize>)>,
}

impl SplicePart {
    fn is_clean_leaf(&self) -> bool {
        matches!(self, Self::Clean(clean) if clean.old.descendant_count == 0)
    }

    fn old(&self) -> &RetainedViewRecord {
        match self {
            Self::Clean(part) => &part.old,
            Self::Dirty(old, _) => old,
            Self::Ancestor(part) => &part.old,
        }
    }
}

impl Window {
    /// Restore application state identity; layout, prepaint and paint own their
    /// respective Fast key scopes.
    fn with_gap_scope<R>(
        &mut self,
        application_id: &GlobalElementId,
        inherited: &TextStyle,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let application = mem::replace(
            &mut self.element_id_stack,
            ElementIdStack::from_prefix(application_id.clone()),
        );
        let text = (!self.with_text_style_ref(|style| style == inherited)).then(|| {
            mem::replace(
                &mut self.text_style_stack,
                crate::fast::text_style::TextStyleStack::with_inherited(inherited),
            )
        });
        let result = f(self);
        if let Some(text) = text {
            self.text_style_stack = text;
        }
        self.element_id_stack = application;
        result
    }

    /// An abandoned gap can hand off its already-requested layout to the normal
    /// traversal. The original spans remain valid, including nested layouts.
    pub(crate) fn take_prebuilt_gap(
        &mut self, key: u64, id: Option<&GlobalElementId>, owner: EntityId,
    ) -> Option<(LayoutId, ViewRequestLayout)> {
        if self.prebuilt_gaps.is_empty() {
            return None;
        }
        // A colliding key must not consume another subtree's speculative claims.
        let rebuild = &self.prebuilt_gaps.get(&key)?.rebuild;
        if crate::fast::layout_key::parent_layout_key(self) != rebuild.parent_layout_key { return None; }
        let mut gap = self.prebuilt_gaps.remove(&key)?;
        let compatible = {
            let rebuild = &gap.rebuild;
            rebuild.view.entity_id() == owner
                && id == Some(&rebuild.application_id)
                && self.splice_context_supported()
                && self.retained_paint_context_matches(&rebuild.layout)
        };
        if !compatible || !gap.state.adopt_prebuilt_layout(self, &gap.claims, &gap.states) {
            self.release_retained_view(&gap.claims);
            self.cancel_view_layout_states(&gap.states);
            return None;
        }
        Some((gap.layout_id, gap.state))
    }

    pub(crate) fn adopt_gap_layout_spans(
        &mut self, root: LayoutId, claims: &LayoutClaimBlocks, states: &StateAccessBlocks,
    ) -> Option<(LayoutClaimBlocks, StateAccessBlocks)> {
        let states = states.resolve(&self.prebuilt_state_relocations);
        if !claims.prepaint_blocks().is_empty()
            || !states.iter().all(|span| self.next_frame.accessed_element_states.contains(span.clone()))
        {
            return None;
        }
        let claimed = self.layout_engine.as_mut()?.adopt_claim_blocks(claims, root)?;
        let accesses = &mut self.next_frame.accessed_element_states;
        let start = accesses.len();
        for span in states.iter() {
            let target = accesses.len();
            accesses.move_to_end(span.clone());
            self.prebuilt_state_relocations.record(span.clone(), target);
        }
        Some((claimed, StateAccessBlocks::from_range(start..accesses.len())))
    }

    /// Arena-backed elements and their candidate claims never survive a frame.
    pub(super) fn discard_prebuilt_gaps(&mut self) {
        self.rendered_parent = None;
        if self.prebuilt_gaps.is_empty() {
            return;
        }
        let mut gaps = mem::take(&mut self.prebuilt_gaps);
        for (_, gap) in gaps.drain() {
            self.release_retained_view(&gap.claims);
            self.cancel_view_layout_states(&gap.states);
        }
        self.prebuilt_gaps = gaps;
    }

    pub(crate) fn abandon_view_splice(&mut self, splice: &mut ViewSplice) {
        self.release_retained_view(&splice.kept);
        self.cancel_view_layout_states(&splice.kept_states);
        self.stash_prebuilt_gaps(mem::take(&mut splice.parts));
    }

    fn stash_prebuilt_gaps(&mut self, parts: Vec<SplicePart>) {
        for part in parts {
            if let SplicePart::Dirty(_, gap) = part {
                let previous = self.prebuilt_gaps.insert(gap.key, *gap);
                debug_assert!(previous.is_none(), "splice plan contains duplicate native keys");
                if let Some(previous) = previous {
                    self.release_retained_view(&previous.claims);
                    self.cancel_view_layout_states(&previous.states);
                }
            }
        }
    }

    pub(crate) fn take_rendered_parent(
        &mut self, owner: EntityId, id: Option<&GlobalElementId>,
    ) -> Option<crate::AnyElement> {
        let (entity, path, _) = self.rendered_parent.as_ref()?;
        if owner != *entity || Some(path) != id { return None; }
        self.rendered_parent.take().map(|(_, _, element)| element)
    }

    /// Probe the real rendering callback once. A rejected candidate hands
    /// the unrequested element to the ordinary traversal under the same ID.
    fn render_column(&mut self, key: u64, rebuild: &ViewRebuild, order: &[EntityId], cx: &mut App)
        -> Option<(column::ColumnEdit, Option<crate::Background>)>
    {
        let view = rebuild.view.upgrade()?;
        let owner = view.entity_id();
        let start = cx.entities.dependency_read_index();
        let previous = cx.entities.set_render_dependency_owner(Some(owner));
        let element = self.with_gap_scope(&rebuild.application_id, &rebuild.layout.text_style, |window| {
            window.with_parent_layout_key(rebuild.parent_layout_key, |window| {
                let actual = crate::fast::layout_key::push_layout_key(window, rebuild.application_id.last());
                debug_assert_eq!(key, actual);
                let element = window.with_rendered_view(owner, |window| view.render_element(window, cx));
                crate::fast::layout_key::pop_layout_key(window);
                element
            })
        });
        let _ = cx.entities.set_render_dependency_owner(previous);
        self.rendered_parent = Some((owner, rebuild.application_id.clone(), element));
        if self.input_readers.get(&owner) != self.next_input_readers.get_mut().get(&owner)
            || !self.invalidator.preserves_view_reads(owner, cx.entities.dependency_reads_since(start), true)
        {
            return None;
        }
        let div = self.rendered_parent.as_mut()?.2.downcast_mut::<crate::Div>()?;
        let (count, width, overlay, color) = div.view_column_shape()?;
        let rows = column::reconcile_order(order, count, |index| div.column_row_owner(index))?;
        Some((column::ColumnEdit { width, overlay, rows }, color))
    }

    /// Update passive leaf views without visiting the unaffected dispatch,
    /// layout or retention records. Failed probes hand their actual requests
    /// to the ordinary traversal, including any newly interactive elements.
    pub(super) fn try_patch_views(&mut self, owners: &[EntityId], cx: &mut App) -> Option<FramePhaseMetrics> {
        let frame = &self.rendered_frame;
        let scene = frame.scene();
        if owners.is_empty() || cfg!(gpui_hot_reload) || !self.has_completed_rendered_frame
            || self.force_view_cache_refresh || self.next_frame_epoch != self.committed_epoch
            || self.scale_factor != self.committed_scale_factor || self.live_resize_active
            || self.invalidator.row_replay_revision().is_none_or(|(_, placement)| placement)
            || self.prompt.is_some() || cx.has_active_drag() || self.is_inspector_picking(cx)
            || self.focus != frame.focus || frame.window_active != self.active.get()
            || !frame.deferred_draws.is_empty() || !frame.tooltip_requests.is_empty()
            || !frame.scroll_views.is_empty() || !frame.mounted_scroll_sources.is_empty()
            || self.scene_animation_needs_commit.get() || self.animation_dirty_region.blocks_view_patch()
            || self.animation_engine.borrow().has_active_timelines()
            || !scene.animation_values.is_empty() || !scene.surfaces.is_empty()
            || !scene.backdrop_blurs.is_empty() || !scene.blurs.is_empty()
            || !scene.renderer_extensions.is_empty() || scene.paint_operations.has_deferred_scroll()
            || !frame.range_is_replayable(0..scene.len()) || !self.splice_context_supported()
            || self.debug_visualization(cx) != Default::default()
        {
            return None;
        }
        let revision = self.layout_engine.as_ref()?.patch_revision()?;
        let mut gaps = Vec::with_capacity(owners.len());
        let started = Instant::now();
        self.invalidator.set_phase(DrawPhase::Prepaint);
        let result = if let Some(mut column) = self.active_column.take() {
            let result = column.update(self, owners, &mut gaps, started, cx);
            if result.is_some() { self.active_column = Some(column); }
            result
        } else {
            self.patch_records(owners, &mut gaps, revision, started, cx)
        };
        if result.is_none() {
            self.invalidator.set_phase(DrawPhase::Prepaint);
            self.next_frame.painter.clear();
            for gap in gaps {
                self.prebuilt_gaps.insert(gap.key, *gap);
            }
        }
        result
    }

    fn patch_records(
        &mut self, owners: &[EntityId], gaps: &mut Vec<Box<PrebuiltGap>>, revision: u64,
        started: Instant, cx: &mut App,
    ) -> Option<FramePhaseMetrics> {
        let frame = &self.rendered_frame;
        let inherited = self.current_retained_paint_context();
        let text = self.text_system.text_accesses(TextAccessSource::Committed);
        let mut parent = None;
        let mut targets = Vec::with_capacity(owners.len());
        for &owner in owners {
            let index = frame.unique_view_position(owner)?;
            let slot = frame.view_retention_records.get(index)?;
            let old = slot.record.as_ref()?.resolved(frame, text)?;
            let rebuild = old.rebuild.as_ref()?;
            let before = &old.prepaint_range;
            let after = &old.paint_range;
            let mut side = after.start.clone();
            side.scene_index = after.end.scene_index;
            if !old.splice_safe || !rebuild.splice_supported
                || rebuild.view.entity_id() != owner || frame.view_record_position(slot.key) != Some(index)
                || old.layout_state_range.iter().next().is_some()
                || before.start.hitboxes_index != before.end.hitboxes_index
                || before.start.accessed_element_states_index != before.end.accessed_element_states_index
                || side != after.end
                || !same_splice_geometry(&rebuild.layout, &inherited)
                || !self.can_reuse_prepaint(before) || !self.can_reuse_paint(after)
            {
                return None;
            }
            if let Some(column) = rebuild.column.as_ref() {
                if parent.is_some() || column.rows.len() != old.descendant_count { return None; }
                parent = Some((index, slot.key, old));
                continue;
            }
            if rebuild.passive.is_none() || old.descendant_count != 0 || !old.scene_segments.is_empty() {
                return None;
            }
            targets.push((index, slot.key, old));
        }
        let mut decoration = None;
        let mut changed = None;
        if let Some((index, key, old)) = parent {
            let rebuild = old.rebuild.as_ref()?;
            let original = rebuild.column.as_deref()?;
            let (column, color) = self.render_column(key, rebuild, &original.rows, cx)?;
            if column.changed(original) {
                changed = Some((index, column, color));
            } else if let Some(color) = color {
                let end = old.paint_range.end.scene_index;
                let tail = self.rendered_frame.view_retention_records.get(index + old.descendant_count)?;
                let scene = self.rendered_frame.scene();
                let range = tail.record.as_ref()?.paint_range.scene_range(scene)?;
                if range.end + 1 != end { return None; }
                let root = self.layout_engine.as_ref()?.layout_child(old.layout_root, old.descendant_count)?;
                decoration = Some((index, range.end, self.layout_bounds(root), old.context, color));
            }
        }
        let generation = self.text_system.begin_leaf_update()?;
        targets.sort_unstable_by_key(|(index, _, _)| *index);
        for (_, key, old) in &targets {
            let nodes = PatchNodes::Committed(old.layout_claims.single_request()?);
            self.request_patch(*key, old.rebuild.clone()?, old.layout_root, &nodes, gaps, cx)?;
        }
        if !self.global_ids.get_mut().can_finish_partial_frame() { return None; }
        let layout_start = Instant::now();
        let mut engine = self.layout_engine.take()?;
        let settled = changed.is_none() && gaps.iter().all(|gap| engine.clean_root(gap.layout_id))
            && engine.settle_patch(revision, self, cx);
        self.layout_engine = Some(engine);
        let layout = layout_start.elapsed();
        if !settled {
            let index = if let Some((index, ..)) = &changed { *index } else {
                let row = gaps.first()?.rebuild.view.entity_id();
                let parent = self.rendered_frame.dispatch_tree.view_path_reversed(row).nth(1)?;
                self.rendered_frame.unique_view_position(parent)?
            };
            // A color-only parent change can share this publication with
            // child relayout, but the decoration from another column cannot.
            let overlay_color = match decoration.as_ref() {
                Some((owner, _, _, _, color)) if *owner == index => Some(*color),
                Some(_) => return None,
                None => None,
            };
            let mut column = Column::open(self, index, overlay_color)?;
            let edits = if let Some((_, next, color)) = changed {
                column.reconcile(self, next, color, gaps, cx)?
            } else { Default::default() };
            let result = column.paint(self, gaps, edits, generation, started, cx)?;
            self.active_column = Some(column);
            return Some(result);
        }
        for ((_, _, record), gap) in targets.iter().zip(gaps.iter()) {
            let body = gap.state.rebuild.as_ref()?.passive.as_ref()?;
            let context = &record.context;
            self.with_gap_scope(&record.rebuild.as_ref()?.application_id, &context.text_style, |window| {
                window.with_content_mask(Some(context.content_mask), |window| {
                    let bounds = window.layout_bounds(gap.layout_id);
                    if !window.retained_view_context_matches(record, bounds)
                        || window.view_layout_geometry(gap.layout_id) != Some(record.layout_geometry)
                    {
                        return None;
                    }
                    body.prepaint(window, cx);
                    Some(())
                })
            })?;
        }
        let prepaint = started.elapsed();
        self.invalidator.set_phase(DrawPhase::Paint);
        let paint_start = Instant::now();
        let mut edits = SmallVec::<[_; 4]>::new();
        let mut damage = SmallVec::<[_; 4]>::new();
        for ((_, _, record), gap) in targets.iter().zip(gaps.iter()) {
            let range = record.paint_range.start.scene_index..record.paint_range.end.scene_index;
            let start = self.next_frame.painter.len();
            let body = gap.state.rebuild.as_ref()?.passive.as_ref()?;
            let context = &record.context;
            self.with_gap_scope(&record.rebuild.as_ref()?.application_id, &context.text_style, |window| {
                window.with_content_mask(Some(context.content_mask), |window| body.paint(record.bounds, window, cx))
            });
            let fresh = start..self.next_frame.painter.len();
            if fresh.len() != range.len() { return None; }
            let bounds = self.rendered_frame.scene().bounds_for_range(range.clone());
            if self.next_frame.scene().bounds_for_range(fresh.clone()) != bounds { return None; }
            damage.extend(bounds);
            if !range.is_empty() { edits.push((range, fresh)); }
        }
        if let Some((_, position, bounds, context, color)) = decoration {
            let start = self.next_frame.painter.len();
            self.with_content_mask(Some(context.content_mask), |window| {
                crate::paint_background_fill(window, bounds, color, Default::default(), Default::default());
            });
            if self.next_frame.painter.len() != start + 1 { return None; }
            damage.extend(self.next_frame.scene().bounds_for_range(start..start + 1));
            edits.push((position..position + 1, start..start + 1));
            edits.sort_unstable_by_key(|(old, _)| old.start);
        }
        if !self.can_finish_view_patch() { return None; }
        let paint = paint_start.elapsed();
        let finish = Instant::now();
        let old = self.rendered_frame.published_paint();
        let result = if edits.is_empty() {
            old
        } else {
            let scene = old.scene.with_leaf_edits(self.next_frame.scene(), &edits)?;
            Arc::new(super::Paint::new(scene, old.geometry))
        };
        let text_layout = self.text_system.finish_leaf_update(generation)?;
        for ((index, _, _), gap) in targets.into_iter().zip(gaps) {
            self.rendered_frame.view_retention_records[index].record.as_mut()
                .expect("validated patch slot").rebuild = gap.state.rebuild.take();
        }
        self.finish_patch(result, damage, text_layout, FramePhaseMetrics {
            prepaint, layout, paint, ..Default::default()
        }, finish, cx)
    }

    fn request_patch(
        &mut self, key: u64, rebuild: Rc<ViewRebuild>, root: LayoutId, claims: &PatchNodes,
        gaps: &mut Vec<Box<PrebuiltGap>>, cx: &mut App,
    ) -> Option<()> {
        let view = rebuild.view.upgrade()?.into_element();
        let owner = view.owner();
        let start = cx.entities.dependency_read_index();
        let gap = self.request_gap(rebuild, view, cx);
        let valid = gap.key == key && gap.layout_id == root
            && gap.state.rebuild.as_ref().is_some_and(|r| r.passive.is_some())
            && gap.states.iter().next().is_none()
            && self.layout_engine.as_ref().unwrap().same_patch_nodes(claims, &gap.claims, root)
            && self.input_readers.get(&owner) == self.next_input_readers.get_mut().get(&owner)
            && self.invalidator.preserves_view_reads(owner, cx.entities.dependency_reads_since(start), false);
        gaps.push(gap);
        valid.then_some(())
    }

    fn can_finish_view_patch(&self) -> bool {
        !self.force_view_cache_refresh && !self.invalidator.is_dirty() && !self.draw_was_degraded
            && !self.animation_dirty_region.blocks_view_patch()
            && self.invalidator.row_replay_revision().is_some_and(|(_, placement)| !placement)
    }

    fn finish_patch(
        &mut self, result: Arc<Paint>, damage: impl IntoIterator<Item=Bounds<crate::ScaledPixels>>,
        text_layout: LineLayoutFrameMetrics, mut metrics: FramePhaseMetrics, finish: Instant, cx: &mut App,
    ) -> Option<FramePhaseMetrics> {
        self.rendered_parent = None;
        let engine = self.layout_engine.as_mut().unwrap();
        let work = engine.frame_metrics();
        engine.finish_patch();
        cx.entities.discard_frame_dependencies();
        self.global_ids.get_mut().finish_partial_frame();
        self.rendered_frame.commit_scroll_placements(Arc::clone(&result), &[]);
        self.next_frame.clear();
        self.dirty_views.clear();
        self.direct_dirty_views.clear();
        self.invalidator.set_phase(DrawPhase::None);
        // Consume hints only after the candidate geometry and immutable Paint
        // have committed. A rejected patch leaves them for ordinary traversal.
        let hints = mem::take(&mut self.animation_dirty_region);
        self.publish_retained_paint(result, damage.into_iter().chain(
            hints.rects().iter().map(|rect| rect.bounds)), finish, cx);
        self.last_generation_stats.layout = work;
        self.last_generation_stats.text_layout = text_layout;
        record_layout_frame_metrics(work);
        self.finish_debug_visualization_frame(cx);
        metrics.scene_finish = finish.elapsed();
        Some(metrics)
    }

    fn request_gap(
        &mut self, rebuild: Rc<ViewRebuild>, mut view: ViewElement, cx: &mut App,
    ) -> Box<PrebuiltGap> {
        self.splice_building = true;
        let gap_start = self.claim_log_len();
        let state_start = self.begin_view_element_states();
        let (key, (layout_id, state)) = self.with_gap_scope(&rebuild.application_id, &rebuild.layout.text_style, |window| {
            window.with_parent_layout_key(rebuild.parent_layout_key, |window| {
                let element_id = rebuild.application_id.last().expect("retained view element id");
                let key = crate::fast::layout_key::push_layout_key(window, Some(element_id));
                let result = view.request_layout(Some(&rebuild.application_id), None, window, cx);
                crate::fast::layout_key::pop_layout_key(window);
                (key, result)
            })
        });
        self.splice_building = false;
        let states = self.view_layout_state_range(state_start);
        Box::new(PrebuiltGap {
            key, rebuild, view, layout_id, state,
            claims: LayoutClaimBlocks::request(gap_start..self.claim_log_len()), states, node: None,
        })
    }

    /// Select disjoint dirty and clean subtrees, validate the partition before
    /// mutating native layout, then build them under their original paths.
    pub(crate) fn try_splice_view(
        &mut self, key: u64, owner: EntityId,
        id: Option<&GlobalElementId>, cx: &mut App,
    ) -> Option<(ViewSplice, LayoutClaimBlocks, StateAccessBlocks)> {
        if self.view_dirty_scope(owner) != Some(ViewDirtyScope::TraversalAncestor)
            || self.splice_building || self.rendered_parent.is_some() || !self.prebuilt_gaps.is_empty()
            || cfg!(gpui_hot_reload) || self.force_view_cache_refresh
            || cx.has_active_drag() || self.is_inspector_picking(cx)
            || !self.splice_context_supported()
        {
            return None;
        }
        let index = self.rendered_frame.view_record_position(key)?;
        let text = self.text_system.text_accesses(TextAccessSource::Committed);
        let anchor = self.rendered_frame.view_retention_records.get(index)?.record.as_ref()?.resolved(&self.rendered_frame, text)?;
        let rebuild = anchor.rebuild.as_ref()?;
        if !anchor.splice_safe || !rebuild.splice_supported
            || rebuild.view.entity_id() != owner || id != Some(&rebuild.application_id)
            || crate::fast::layout_key::parent_layout_key(self) != rebuild.parent_layout_key
            || !self.retained_paint_context_matches(&rebuild.layout)
            || !anchor.layout_state_range.iter().all(|span| self.rendered_frame.accessed_element_states.contains(span.clone()))
            || !self.can_reuse_prepaint(&anchor.prepaint_range)
            || !self.can_reuse_paint(&anchor.paint_range)
        {
            return None;
        }
        let indices = self.splice_subtrees(&anchor, index)?;
        let mut plan = Vec::with_capacity(indices.len());
        let mut claims = smallvec::SmallVec::<[(LayoutClaimBlocks, LayoutId); 4]>::new();
        let mut dispatch = smallvec::SmallVec::<[(Range<usize>, EntityId); 4]>::new();
        let mut prepaint = anchor.prepaint_range.start.clone();
        let mut paint = anchor.paint_range.start.clone();
        let mut open = smallvec::SmallVec::<[(usize, RetainedViewRecord); 4]>::new();
        for (gap_index, scope) in indices {
            while open.last().is_some_and(|(end, _)| *end <= gap_index) {
                let (_, old) = open.pop()?;
                if !self.splice_fragment_supported(&prepaint, &old.prepaint_range.end, &paint, &old.paint_range.end) {
                    return None;
                }
                prepaint = old.prepaint_range.end;
                paint = old.paint_range.end;
            }
            let slot = &self.rendered_frame.view_retention_records[gap_index];
            let old = slot.record.as_ref()?.resolved(&self.rendered_frame, text)?;
            let gap_rebuild = old.rebuild.as_ref()?;
            let dirty = scope == Some(ViewDirtyScope::Direct);
            let ancestor = scope == Some(ViewDirtyScope::TraversalAncestor);
            if !anchor.layout_state_range.covers(&old.layout_state_range)
                || open.iter().any(|(_, ancestor)| !ancestor.layout_state_range.covers(&old.layout_state_range))
                || (scope.is_some() && !old.splice_safe)
                || (dirty && (!same_splice_geometry(&gap_rebuild.layout, &rebuild.layout)
                    || !same_splice_geometry(&old.context, &anchor.context)
                    || open.iter().any(|(_, ancestor)| !ancestor.layout_claims.covers(&old.layout_claims))))
                || !self.rendered_frame.retained_scene_segments.contains_range(&old.scene_segments)
                || !self.splice_fragment_supported(&prepaint, &old.prepaint_range.start, &paint, &old.paint_range.start)
                || !self.can_reuse_prepaint(&old.prepaint_range)
                || !self.can_reuse_paint(&old.paint_range)
            {
                return None;
            }
            if ancestor {
                prepaint = old.prepaint_range.start.clone();
                paint = old.paint_range.start.clone();
                open.push((old.nested_span(gap_index)?.end, old.clone()));
            } else {
                prepaint = old.prepaint_range.end.clone();
                paint = old.paint_range.end.clone();
            }
            let view = if dirty {
                dispatch.push((old.prepaint_range.start.dispatch_tree_index..old.prepaint_range.end.dispatch_tree_index, gap_rebuild.view.entity_id()));
                claims.push((old.layout_claims.clone(), old.layout_root));
                Some(gap_rebuild.view.upgrade()?.into_element())
            } else {
                None
            };
            plan.push((gap_index, slot.key, old, ancestor, view));
        }
        while let Some((_, old)) = open.pop() {
            if !self.splice_fragment_supported(&prepaint, &old.prepaint_range.end, &paint, &old.paint_range.end) {
                return None;
            }
            prepaint = old.prepaint_range.end;
            paint = old.paint_range.end;
        }
        if !self.splice_fragment_supported(&prepaint, &anchor.prepaint_range.end, &paint, &anchor.paint_range.end)
            || !self.rendered_frame.dispatch_tree.can_splice_gaps(
                anchor.prepaint_range.start.dispatch_tree_index..anchor.prepaint_range.end.dispatch_tree_index,
                &dispatch,
            )
        {
            return None;
        }
        // If a dirty gap accessed a state also read outside its request span,
        // rebuilding just that gap cannot establish the retained owner's
        // state lifetime. Leave that unusual shared-state case to traversal.
        let source_states = &self.rendered_frame.accessed_element_states;
        let mut dirty_state_spans: SmallVec<[Range<usize>; 4]> = plan.iter()
            .filter(|(_, _, _, _, view)| view.is_some())
            .flat_map(|(_, _, old, _, _)| old.layout_state_range.iter().cloned())
            .collect();
        dirty_state_spans.sort_unstable_by_key(|span| span.start);
        let mut count = 0;
        for index in 0..dirty_state_spans.len() {
            let span = dirty_state_spans[index].clone();
            if count > 0 && dirty_state_spans[count - 1].end >= span.start {
                dirty_state_spans[count - 1].end = dirty_state_spans[count - 1].end.max(span.end);
            } else {
                dirty_state_spans[count] = span;
                count += 1;
            }
        }
        dirty_state_spans.truncate(count);
        let in_gaps: FxHashSet<_> = dirty_state_spans.iter()
            .flat_map(|span| source_states.keys(span.clone()))
            .collect();
        if !in_gaps.is_empty() && anchor.layout_state_range.iter().any(|span| {
            source_states.any_keys_outside(span.clone(), &dirty_state_spans, |state| in_gaps.contains(state))
        }) {
            return None;
        }
        let engine = self.layout_engine.as_mut()?;
        let start = engine.claim_log_len();
        let (kept, claim_map) = engine.try_keep_around_gaps(&anchor.layout_claims, &claims, anchor.layout_root)?;
        let Some(held) = engine.retained_layouts(&kept) else {
            engine.release_kept(&kept);
            return None;
        };
        let gap_parents: smallvec::SmallVec<[(LayoutId, Option<LayoutId>); 4]> = claims.iter()
            .map(|(_, id)| (*id, engine.layout_parent(*id)))
            .collect();
        let transient_count = engine.transient_count();
        let new_request_start = self.claim_log_len();
        let states_start = self.begin_view_element_states();
        // Fast kept_element_states excludes states accessed by rebuilt gaps.
        // Adapt the source's key set to the current frame-log representation:
        // keep the actual keys, and map contiguous surviving runs so that
        // clean nested records continue pointing into the new frame.
        let mut state_map = crate::layout::ClaimBlockMap::default();
        let target_states = &mut self.next_frame.accessed_element_states;
        for span in anchor.layout_state_range.iter() {
            // The preceding key check proved that no gap key occurs outside
            // its recorded spans. Copy contiguous stretches, as in Fast's
            // kept_keys, instead of hashing every retained state again.
            let mut cursor = span.start;
            let first = dirty_state_spans.partition_point(|gap| gap.end <= cursor);
            for gap in &dirty_state_spans[first..] {
                if gap.start >= span.end { break; }
                let end = gap.start.min(span.end);
                if cursor < end {
                    state_map.record(cursor..end, target_states.len());
                    target_states.share(source_states, cursor..end);
                }
                cursor = cursor.max(gap.end.min(span.end));
            }
            if cursor < span.end {
                state_map.record(cursor..span.end, target_states.len());
                target_states.share(source_states, cursor..span.end);
            }
        }
        state_map.sort_by_source();
        let kept_states = self.view_layout_state_range(states_start);
        // The engine's block map is the only source of retained claim relocation.
        let mut parts: Vec<SplicePart> = Vec::with_capacity(plan.len());
        let mut open = smallvec::SmallVec::<[(usize, usize); 8]>::new();
        for (gap_index, gap_key, old, ancestor, view) in plan {
            while open.last().is_some_and(|(_, end)| *end <= gap_index) {
                close_ancestor(&mut parts, open.pop().expect("open ancestor").0);
            }
            let Some(view) = view else {
                let Some(claims) = claim_map.project(&old.layout_claims, !ancestor) else {
                    self.release_retained_view(&kept);
                    self.cancel_view_layout_states(&kept_states);
                    self.stash_prebuilt_gaps(parts);
                    return None;
                };
                let Some(states) = old.layout_state_range.project(&state_map, !ancestor) else {
                    self.release_retained_view(&kept);
                    self.cancel_view_layout_states(&kept_states);
                    self.stash_prebuilt_gaps(parts);
                    return None;
                };
                if ancestor {
                    open.push((parts.len(), old.nested_span(gap_index).expect("validated ancestor span").end));
                    parts.push(SplicePart::Ancestor(AncestorPart {
                        key: gap_key, old, claims, states,
                        descendants: 0, prepaint: None, reservation: None,
                    }));
                } else {
                    parts.push(SplicePart::Clean(CleanPart {
                        key: gap_key, source_index: gap_index, old, claims, states,
                        prepaint: None, reservation: None,
                    }));
                }
                continue;
            };
            let gap_start = self.claim_log_len();
            let previous_size = self.layout_engine.as_ref().unwrap().requested_size(old.layout_root);
            let gap = self.request_gap(old.rebuild.clone().expect("validated gap"), view, cx);
            // A new size can move all following siblings. Hand the gap back
            // during layout, while the original inherited scopes are live.
            let compatible = gap.key == gap_key && gap.layout_id == old.layout_root
                && previous_size == self.layout_engine.as_ref().unwrap().requested_size(gap.layout_id)
                && !self.force_view_cache_refresh;
            let gap_claims = gap_start..self.claim_log_len();
            for (index, _) in &open {
                let SplicePart::Ancestor(ancestor) = &mut parts[*index] else { unreachable!() };
                ancestor.claims.push_request(gap_claims.clone());
                for span in gap.states.iter() {
                    ancestor.states.push(span.clone());
                }
            }
            parts.push(SplicePart::Dirty(old, gap));
            if !compatible {
                self.release_retained_view(&kept);
                self.cancel_view_layout_states(&kept_states);
                self.stash_prebuilt_gaps(parts);
                return None;
            }
        }
        while let Some((index, _)) = open.pop() { close_ancestor(&mut parts, index); }
        let engine = self.layout_engine.as_ref().expect("layout engine");
        if engine.transient_count() != transient_count
            || !engine.retained_topology_matches(&held)
            || !gap_parents.iter().all(|(id, parent)| engine.layout_parent(*id) == *parent)
        {
            self.release_retained_view(&kept);
            self.cancel_view_layout_states(&kept_states);
            self.stash_prebuilt_gaps(parts);
            return None;
        }
        let end = self.claim_log_len();
        let claims = if kept.prepaint_blocks().is_empty() {
            LayoutClaimBlocks::request(start..end)
        } else {
            let mut claims = kept.clone();
            claims.push_request(new_request_start..end);
            claims
        };
        let splice = ViewSplice { anchor, kept, kept_states, held, gap_parents, transient_count, parts };
        Some((splice, claims, self.view_layout_state_range(states_start)))
    }

    pub(crate) fn can_prepaint_view_splice(&mut self, splice: &ViewSplice, bounds: Bounds<Pixels>) -> bool {
        // Fast splice_layout_holds: compare the actual native layouts after
        // computing the enclosing root. Event closures and clipping are not
        // relocatable yet, so any change still takes ordinary traversal.
        if !self.layout_engine.as_ref().is_some_and(|engine| {
            engine.transient_count() == splice.transient_count
                && engine.layouts_unchanged(&splice.held)
                && splice.gap_parents.iter().all(|(id, parent)| engine.layout_parent(*id) == *parent)
        }) {
            return false;
        }
        if self.force_view_cache_refresh || !self.splice_context_supported()
            || !self.retained_view_context_matches(&splice.anchor, bounds)
        {
            return false;
        }
        // Retained prepaint may have consumed a gap's bounds in arbitrary
        // callbacks. Until the layer path owns those geometry dependencies,
        // use the original placement and let ordinary traversal rebuild a
        // moved slot. No second native-subtree ownership scan is needed.
        splice.parts.iter().all(|part| match part {
            SplicePart::Dirty(old, gap) => self.layout_bounds(gap.layout_id) == old.bounds
                && self.view_layout_geometry(gap.layout_id) == Some(old.layout_geometry),
            SplicePart::Clean(_) | SplicePart::Ancestor(_) => true,
        })
    }

    fn splice_fragment_supported(
        &self, prepaint: &PrepaintStateIndex, prepaint_end: &PrepaintStateIndex,
        paint: &PaintIndex, paint_end: &PaintIndex,
    ) -> bool {
        prepaint.accessed_element_states_index == prepaint_end.accessed_element_states_index
            && paint.accessed_element_states_index == paint_end.accessed_element_states_index
            && self.can_reuse_prepaint(&(prepaint.clone()..prepaint_end.clone()))
            && self.can_reuse_paint(&(paint.clone()..paint_end.clone()))
    }

    pub(crate) fn prepaint_view_splice(&mut self, splice: &mut ViewSplice, cx: &mut App) {
        let parent = self.next_frame.dispatch_tree.active_node_id().expect("view dispatch node");
        let mut relocated = smallvec::SmallVec::<[(Range<usize>, usize); 5]>::new();
        let source_hitboxes = splice.anchor.prepaint_range.start.hitboxes_index
            ..splice.anchor.prepaint_range.end.hitboxes_index;
        // The original small spans intentionally do not claim a partial layer.
        // Joining them must not turn a previously unclaimed layer into a copy.
        let unlayered = !self.rendered_frame.layer_inputs.iter().any(|layer| {
            layer.hitboxes.start < source_hitboxes.end
                && source_hitboxes.start < layer.hitboxes.end
        });
        let mut work = SplicePrepaintWork::default();
        self.prepaint_splice_parts(
            &mut splice.parts, &splice.anchor.prepaint_range, parent, &mut relocated,
            unlayered, &mut work, cx,
        );
        #[cfg(test)]
        BATCHED_LEAVES.with(|leaves| leaves.set(leaves.get() + work.batched_leaves));
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *TRACE.get_or_init(|| std::env::var_os("BMCBL_GPUI_SPLICE_WORK").is_some()) {
            eprintln!(
                "splice-work: prepaint_spans={} batched_leaves={} batches={}",
                work.spans, work.batched_leaves, work.batches,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepaint_splice_parts(
        &mut self, mut parts: &mut [SplicePart], range: &Range<PrepaintStateIndex>,
        parent: DispatchNodeId, relocated: &mut SmallVec<[(Range<usize>, usize); 5]>,
        unlayered: bool, work: &mut SplicePrepaintWork, cx: &mut App,
    ) {
        let mut cursor = range.start.clone();
        while !parts.is_empty() {
            if unlayered && parts.len() >= 2
                && parts[..2].iter().all(SplicePart::is_clean_leaf)
            {
                let count = parts.iter().take_while(|part| part.is_clean_leaf()).count();
                let end = parts[count - 1].old().prepaint_range.end.clone();
                let target = self.prepaint_index();
                if let Some(_expected) = end.rebased_from(&cursor, &target) {
                    let (leaves, rest) = parts.split_at_mut(count);
                    // Every fragment and the interleaved wrapper ranges were
                    // admitted already. These copies are affine all the way
                    // through the run, and we invoke no child between them.
                    // Preserve each row's checkpoints before publishing one
                    // hitbox/state/text/dispatch span for the entire run.
                    for part in leaves {
                        let SplicePart::Clean(clean) = part else { unreachable!() };
                        let source = &clean.old.prepaint_range;
                        let first = source.start.rebased_from(&cursor, &target).expect("validated run start");
                        let last = source.end.rebased_from(&cursor, &target).expect("validated run end");
                        clean.reservation = Some(self.reserve_spliced_clean(clean.key, &clean.old, clean.source_index));
                        clean.prepaint = Some(first..last);
                    }
                    replay_prepaint(self, cursor..end.clone(), parent, relocated);
                    // Projected text ranges keep the starting generation. If
                    // font publication races this copy, text capture rejects
                    // those old ranges instead of certifying next-frame data.
                    #[cfg(test)]
                    {
                        let actual = self.prepaint_index();
                        if actual.line_layout_index.components().0 == _expected.line_layout_index.components().0 {
                            assert!(actual == _expected, "batched replay checkpoint drifted");
                        } else {
                            assert!(actual.with_text(()) == _expected.with_text(()),
                                "non-text records drifted across a font generation");
                        }
                    }
                    work.spans += 1;
                    work.batched_leaves += count;
                    work.batches += 1;
                    cursor = end;
                    parts = rest;
                    continue;
                }
            }
            let (part, rest) = parts.split_first_mut().unwrap();
            replay_prepaint(self, cursor..part.old().prepaint_range.start.clone(), parent, relocated);
            work.spans += 1;
            parts = rest;
            match part {
                SplicePart::Clean(clean) => {
                    let start = self.prepaint_index();
                    clean.reservation = Some(self.reserve_spliced_clean(clean.key, &clean.old, clean.source_index));
                    replay_prepaint(self, clean.old.prepaint_range.clone(), parent, relocated);
                    work.spans += 1;
                    clean.prepaint = Some(start..self.prepaint_index());
                    cursor = clean.old.prepaint_range.end.clone();
                }
                SplicePart::Dirty(old, gap) => {
                    let wrapper = DispatchNodeId(old.prepaint_range.start.dispatch_tree_index - 1);
                    let node = relocate_dispatch(Some(wrapper), parent, relocated).expect("validated gap wrapper");
                    self.next_frame.dispatch_tree.set_active_node(node);
                    let rebuild = old.rebuild.as_ref().expect("validated gap");
                    self.with_gap_scope(&rebuild.application_id, &old.context.text_style, |window| {
                        let scope = crate::fast::layout_key::enter_prepaint_scope(window, gap.key);
                        gap.view.prepaint(Some(&rebuild.application_id), None, old.bounds, &mut gap.state, window, cx);
                        crate::fast::layout_key::exit_prepaint_scope(window, scope);
                    });
                    self.next_frame.dispatch_tree.set_active_node(parent);
                    gap.node = Some(node);
                    cursor = old.prepaint_range.end.clone();
                }
                SplicePart::Ancestor(ancestor) => {
                    let (children, tail) = parts.split_at_mut(ancestor.descendants);
                    parts = tail;
                    let owner = ancestor.old.rebuild.as_ref().expect("validated ancestor").view.entity_id();
                    let slot = self.reserve_view_retention(ancestor.key, owner);
                    let start = self.prepaint_index();
                    let claims_start = self.claim_log_len();
                    self.with_rendered_view(owner, |window| {
                        window.prepaint_splice_parts(
                            children, &ancestor.old.prepaint_range, parent, relocated,
                            unlayered, work, cx,
                        );
                    });
                    ancestor.claims.push_prepaint(claims_start..self.claim_log_len());
                    ancestor.prepaint = Some(start..self.prepaint_index());
                    let nested = self.finish_view_retention_scope(&slot);
                    ancestor.reservation = Some((slot, nested));
                    cursor = ancestor.old.prepaint_range.end.clone();
                }
            }
        }
        replay_prepaint(self, cursor..range.end.clone(), parent, relocated);
        work.spans += 1;
    }

    pub(crate) fn paint_view_splice(&mut self, splice: &mut ViewSplice, owner: EntityId, cx: &mut App) {
        let parent = self.next_frame.dispatch_tree.active_node_id().expect("view dispatch node");
        self.paint_splice_parts(&mut splice.parts, &splice.anchor.paint_range, parent, cx);
        self.replayed_view_owners.insert(owner);
    }

    fn paint_splice_parts(
        &mut self, mut parts: &mut [SplicePart], range: &Range<PaintIndex>,
        parent: DispatchNodeId, cx: &mut App,
    ) {
        let mut cursor = range.start.clone();
        while let Some((part, rest)) = parts.split_first_mut() {
            self.replay_validated_paint(cursor..part.old().paint_range.start.clone());
            parts = rest;
            match part {
                SplicePart::Clean(clean) => {
                    let start = self.paint_index();
                    let owner = clean.old.rebuild.as_ref().expect("validated clean subtree").view.entity_id();
                    self.replay_retained_view_paint(owner, &clean.old);
                    let paint = start..self.paint_index();
                    let (slot, nested) = clean.reservation.take().expect("prepainted clean subtree");
                    self.commit_spliced_clean(&slot, nested, &clean.old, clean.source_index, std::mem::take(&mut clean.claims),
                        clean.prepaint.take().expect("prepaint range"), paint, std::mem::take(&mut clean.states));
                    cursor = clean.old.paint_range.end.clone();
                }
                SplicePart::Dirty(old, gap) => {
                    self.next_frame.dispatch_tree.set_active_node(gap.node.expect("prepainted gap"));
                    let rebuild = old.rebuild.as_ref().expect("validated gap");
                    self.with_gap_scope(&rebuild.application_id, &old.context.text_style, |window| {
                        let previous = window.paint_layout_key.replace(gap.key);
                        window.record_debug_element_paint(old.bounds, cx);
                        gap.view.paint(Some(&rebuild.application_id), None, old.bounds, &mut gap.state, &mut (), window, cx);
                        window.paint_layout_key = previous;
                    });
                    self.next_frame.dispatch_tree.set_active_node(parent);
                    cursor = old.paint_range.end.clone();
                }
                SplicePart::Ancestor(ancestor) => {
                    let (children, tail) = parts.split_at_mut(ancestor.descendants);
                    parts = tail;
                    let owner = ancestor.old.rebuild.as_ref().expect("validated ancestor").view.entity_id();
                    let (slot, nested) = ancestor.reservation.take().expect("prepainted ancestor");
                    let scene_segments_start = self.next_frame.retained_scene_segments.len();
                    let start = self.paint_index();
                    self.with_rendered_view(owner, |window| {
                        window.paint_splice_parts(children, &ancestor.old.paint_range, parent, cx);
                        let end = window.paint_index();
                        window.commit_view_retention(&slot, RetainedViewRecord {
                            layout_root: ancestor.old.layout_root, layout_claims: std::mem::take(&mut ancestor.claims),
                            prepaint_range: ancestor.prepaint.take().expect("prepaint range"),
                            paint_range: start..end, bounds: ancestor.old.bounds,
                            layout_geometry: ancestor.old.layout_geometry,
                            context: ancestor.old.context.clone(), rebuild: ancestor.old.rebuild.clone(),
                            splice_safe: ancestor.old.splice_safe, descendant_count: nested.len(),
                            scene_segments: scene_segments_start..window.next_frame.retained_scene_segments.len(),
                            layout_state_range: std::mem::take(&mut ancestor.states),
                        }, None);
                    });
                    self.replayed_view_owners.insert(owner);
                    cursor = ancestor.old.paint_range.end.clone();
                }
            }
        }
        self.replay_validated_paint(cursor..range.end.clone());
    }
}

fn same_splice_geometry(a: &RetainedPaintContext, b: &RetainedPaintContext) -> bool {
    a.content_mask == b.content_mask && a.visual_content_mask == b.visual_content_mask
        && same_splice_geometry_except_clip(a, b)
}

fn same_splice_geometry_except_clip(a: &RetainedPaintContext, b: &RetainedPaintContext) -> bool {
    a.device_scale_factor == b.device_scale_factor
        && a.opacity == b.opacity
        && a.scale == b.scale
        && a.translation == b.translation
        && a.element_offset == b.element_offset
        && a.text_raster_scale == b.text_raster_scale
        && a.rem_size == b.rem_size
}

fn close_ancestor(parts: &mut [SplicePart], index: usize) {
    let descendants = parts.len() - index - 1;
    let SplicePart::Ancestor(ancestor) = &mut parts[index] else { unreachable!() };
    ancestor.descendants = descendants;
}

fn replay_prepaint(
    window: &mut Window, range: Range<PrepaintStateIndex>, parent: DispatchNodeId,
    relocated: &mut SmallVec<[(Range<usize>, usize); 5]>,
) {
    let source = range.start.dispatch_tree_index..range.end.dispatch_tree_index;
    let target = window.next_frame.dispatch_tree.len();
    window.replay_prepaint_segment(range, |id| relocate_dispatch(id, parent, relocated));
    push_dispatch_relocation(relocated, source, target);
}

fn push_dispatch_relocation(
    relocated: &mut SmallVec<[(Range<usize>, usize); 5]>,
    source: Range<usize>,
    target: usize,
) {
    if source.is_empty() {
        return;
    }
    if let Some((previous, previous_target)) = relocated.last_mut()
        && previous.end == source.start
        && *previous_target + previous.len() == target
    {
        // Both committed and next dispatch IDs advance one-to-one. Adjacent
        // copies with the same offset give exactly one affine translation.
        previous.end = source.end;
    } else {
        relocated.push((source, target));
    }
}

fn relocate_dispatch(
    id: Option<DispatchNodeId>, anchor: DispatchNodeId, segments: &[(Range<usize>, usize)],
) -> Option<DispatchNodeId> {
    Some(id.and_then(|id| {
        let index = segments.partition_point(|(source, _)| source.end <= id.0);
        let (source, target) = segments.get(index)?;
        source.contains(&id.0).then(|| DispatchNodeId(target + id.0 - source.start))
    }).unwrap_or(anchor))
}

#[cfg(test)]
mod dispatch_relocation_tests {
    use super::*;

    #[test]
    fn coalesces_only_identical_adjacent_dispatch_mapping() {
        let mut spans = SmallVec::new();
        push_dispatch_relocation(&mut spans, 2..4, 12);
        push_dispatch_relocation(&mut spans, 4..4, 99);
        push_dispatch_relocation(&mut spans, 4..6, 14);
        push_dispatch_relocation(&mut spans, 6..8, 18);
        push_dispatch_relocation(&mut spans, 9..11, 20);
        assert_eq!(spans.as_slice(), &[(2..6, 12), (6..8, 18), (9..11, 20)]);
        let anchor = DispatchNodeId(99);
        let actual: Vec<_> = (0..12)
            .map(|id| relocate_dispatch(Some(DispatchNodeId(id)), anchor, &spans).unwrap().0)
            .collect();
        assert_eq!(actual, [99, 99, 12, 13, 14, 15, 18, 19, 99, 20, 21, 99]);
    }
}

#[cfg(test)]
thread_local! {
    static BATCHED_LEAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_batched_leaves() -> usize {
    BATCHED_LEAVES.with(|leaves| leaves.replace(0))
}
