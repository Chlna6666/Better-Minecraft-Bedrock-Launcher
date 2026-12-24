//! A pure column under its own fixed clip has no sibling input, state, or
//! parent sizing effects. Keep native row layouts at their last measured
//! origin. Only a row that changes size needs a new native layout.
use super::*;

struct Row {
    key: u64,
    root: LayoutId,
    claims: PatchNodes,
    rebuild: Rc<ViewRebuild>,
    height: Pixels,
    ink: Range<Pixels>,
    width: Pixels,
    slack: Option<Pixels>,
    visible: Option<usize>,
}

impl Row {
    fn layout(&mut self, width: Pixels, grayscale: bool, window: &mut Window, cx: &mut App) -> Option<Pixels> {
        let mut engine = window.layout_engine.take()?;
        let height = engine.layout_column_row(self.root, width, window, cx);
        self.slack = engine.trailing_space_start(self.root);
        window.layout_engine = Some(engine);
        self.height = height?;
        self.width = width;
        self.visible = None;
        let body = self.rebuild.passive.as_ref()?;
        let bounds = window.layout_bounds(self.root);
        body.prepaint(window, cx);
        let (ink, earliest) = body.ink(bounds, window, grayscale)?;
        self.ink = ink;
        Some(earliest)
    }
}

struct Placement {
    owner: EntityId,
    bounds: Bounds<Pixels>,
    source: Option<usize>,
    ops: Range<usize>,
}

pub(in crate::window) struct Column {
    visible: Vec<Placement>,
    scratch: Vec<Placement>,
    key: u64,
    parent: Rc<ViewRebuild>,
    order: Vec<EntityId>,
    rows: FxHashMap<EntityId, Row>,
    bounds: Bounds<Pixels>,
    available_width: Pixels,
    width: Pixels,
    minimum_width: Option<Pixels>,
    overlay: Option<Background>,
    context: Rc<RetainedPaintContext>,
    scene: Range<usize>,
    top: Pixels,
    grayscale: bool,
}

#[derive(Default)]
pub(super) struct RowEdits {
    // An unchanged order needs neither a replacement allocation nor a second pass.
    order: Option<Vec<EntityId>>,
    removed: FxHashSet<EntityId>,
    added: Vec<(usize, EntityId)>,
    #[cfg(test)]
    provisional_edits: usize,
}

pub(super) struct ColumnEdit {
    pub(super) width: Option<crate::Length>,
    pub(super) overlay: Option<crate::AbsoluteLength>,
    pub(super) rows: RowEdits,
}

impl ColumnEdit {
    pub(super) fn changed(&self, old: &crate::ViewColumn) -> bool {
        self.rows.order.is_some() || self.width != old.width || self.overlay != old.overlay
    }
}

/// Check a prospective child order and build its membership delta in one
/// pass. Do not materialize a duplicate list just to compare it. On a real
/// mutation, copy the already proved equal prefix and append new identities.
pub(super) fn reconcile_order(
    old: &[EntityId],
    len: usize,
    mut at: impl FnMut(usize) -> Option<EntityId>,
) -> Option<RowEdits> {
    let mut prefix = 0;
    let shared = old.len().min(len);
    let mut current = None;
    while prefix < shared {
        let owner = at(prefix)?;
        if old[prefix] != owner {
            current = Some(owner);
            break;
        }
        prefix += 1;
    }
    if prefix == old.len() && prefix == len {
        return Some(RowEdits::default());
    }
    let mut result = RowEdits::default();
    let mut order = Vec::with_capacity(len);
    order.extend_from_slice(&old[..prefix]);
    let (mut a, mut b) = (prefix, prefix);
    let mut lookahead = None;
    while a < old.len() && b < len {
        let owner = match current { Some(owner) => owner, None => at(b)? };
        if old[a] == owner {
            a += 1;
        } else {
            let left = old.len() - a;
            let right = len - b;
            // A delete and insert far apart can keep total length unchanged.
            // Recognize their shifted run at the first matching neighbor.
            if old.get(a + 1) == Some(&owner) || (left > right && old[a + left - right] == owner) {
                result.removed.insert(old[a]);
                a += 1;
                current = Some(owner);
                continue;
            }
            if right > 1 && lookahead.is_none() {
                lookahead = Some(at(b + 1)?);
            }
            let inserted = lookahead == Some(old[a])
                || (right > left + 1 && at(b + right - left)? == old[a]);
            if !inserted {
                result.removed.insert(old[a]);
                a += 1;
            }
            result.added.push((b, owner));
        }
        order.push(owner);
        current = lookahead.take();
        b += 1;
    }
    result.removed.extend(old[a..].iter().copied());
    for i in b..len {
        let owner = if i == b { match current { Some(owner) => owner, None => at(i)? } } else { at(i)? };
        order.push(owner);
        result.added.push((i, owner));
    }
    #[cfg(test)]
    { result.provisional_edits = result.removed.len() + result.added.len(); }
    result.added.retain(|(_, owner)| !result.removed.remove(owner));
    result.order = Some(order);
    Some(result)
}

#[derive(Default)]
pub(super) struct Membership {
    retired: Vec<(EntityId, u64, LayoutId, PatchNodes)>,
    reads: Vec<super::super::lifecycle::BoundaryRowReads>,
    entities: Vec<EntityId>,
}

impl Membership {
    fn commit(self, window: &mut Window, cx: &mut App) {
        if self.reads.is_empty() { return; }
        for (owner, key, root, claims) in self.retired {
            window.layout_engine.as_mut().expect("column layout").retire_column_row(root, claims);
            release_previous_rebuild(&mut window.rendered_frame, owner, key);
        }
        let retired = window.invalidator.commit_boundary_row_reads_batch(self.reads);
        cx.unregister_boundary_entities(window.handle, &retired);
        cx.register_boundary_entities(window.handle, window.invalidator.clone(), &self.entities);
    }
}

/// The native column owns the live rebuild after publication. Keep the
/// original dispatch/placement identities, not the obsolete passive text
/// and background payload. Leaving the column always rebuilds generic records.
fn release_previous_rebuild(frame: &mut Frame, owner: EntityId, key: u64) {
    let Some(&id) = frame.view_retentions.get(&key) else { return; };
    let Some((_, slot)) = frame.view_retention_records.resolve(id) else { return; };
    if slot.key == key && slot.owner == owner
        && slot.record.as_ref().is_some_and(|record| record.rebuild.is_some())
        && let Some(record) = frame.view_retention_records.get_mut_by_identity(id)
            .and_then(|slot| slot.record.as_mut())
    {
        record.rebuild = None;
    }
}

impl Column {
    pub(super) fn open(
        window: &mut Window, index: usize, overlay_color: Option<Background>,
    ) -> Option<Box<Self>> {
        let frame = &window.rendered_frame;
        let slot = frame.view_retention_records.get(index)?;
        let text = window.text_system.text_accesses(TextAccessSource::Committed);
        let old = slot.record.as_ref()?.resolved(frame, text)?;
        let parent = old.rebuild.as_ref()?;
        let column = parent.column.as_deref()?;
        let context = &old.context;
        let before = &old.prepaint_range;
        let after = &old.paint_range;
        let mut side = after.start.clone();
        side.scene_index = after.end.scene_index;
        if !frame.isolated_columns.contains(&old.layout_root) || !old.splice_safe
            || !parent.splice_supported || !same_splice_geometry(&parent.layout, &window.current_retained_paint_context())
            || !same_splice_geometry_except_clip(context, &parent.layout)
            || parent.layout.text_style != context.text_style
            || context.device_scale_factor != 1. || context.text_raster_scale != 1.
            || context.visual_content_mask != context.content_mask
            || context.content_mask.bounds.top() != old.bounds.top()
            || context.content_mask.bounds.left() != old.bounds.left()
            || context.opacity != 1. || context.text_style.line_clamp.is_some()
            || context.text_style.text_overflow.is_some() || old.descendant_count != column.rows.len()
            || old.layout_state_range.iter().next().is_some()
            || before.start.hitboxes_index != before.end.hitboxes_index
            || before.start.accessed_element_states_index != before.end.accessed_element_states_index
            || side != after.end || !window.can_reuse_prepaint(before) || !window.can_reuse_paint(after)
        {
            return None;
        }
        let available_width = window.layout_engine.as_mut()?.column_width(old.layout_root)?;
        if context.content_mask.bounds.size.width != available_width { return None; }
        let width = Self::width(column.width, available_width, context.rem_size)?;
        if width.round() != old.bounds.size.width { return None; }
        let engine = window.layout_engine.as_ref()?;
        let grayscale = window.static_text_grayscale();
        let mut minimum_width = Some(Pixels::ZERO);
        let mut rows = FxHashMap::default();
        rows.reserve(column.rows.len());
        let mut visible = Vec::new();
        let mut cursor = after.start.scene_index;
        let mut y = old.bounds.top();
        let mut top = Pixels::ZERO;
        for (i, &owner) in column.rows.iter().enumerate() {
            let position = index + 1 + i;
            let slot = frame.view_retention_records.get(position)?;
            let row = slot.record.as_ref()?;
            let rebuild = row.rebuild.as_ref()?;
            if frame.unique_view_position(owner) != Some(position)
                || !row.splice_safe || !rebuild.splice_supported || row.descendant_count != 0
                || row.context != old.context || rebuild.layout != parent.layout
                || row.bounds.top() != y || row.bounds.left() != old.bounds.left()
                || row.bounds.size.width != old.bounds.size.width
                || engine.layout_parent(row.layout_root) != Some(old.layout_root)
                || engine.column_height(row.layout_root).is_none()
            {
                return None;
            }
            let slack = engine.trailing_space_start(row.layout_root);
            let (ink, earliest) = rebuild.passive.as_ref()?.ink(row.bounds, window, grayscale)?;
            top = top.min(ink.start);
            if engine.centered_text_row(row.layout_root) {
                top = top.min(earliest);
            } else {
                minimum_width = minimum_width.zip(slack).map(|(old, used)| old.max(used));
            }
            let source = if y + ink.start < context.content_mask.bounds.bottom() {
                let ops = row.paint_range.scene_range(frame.scene())?;
                if ops.start != cursor { return None; }
                cursor = ops.end;
                visible.push(Placement { owner, bounds: row.bounds, source: None, ops });
                Some(visible.len() - 1)
            } else { None };
            y += row.bounds.size.height;
            rows.insert(owner, Row {
                key: slot.key, root: row.layout_root, claims: PatchNodes::Committed(row.layout_claims.single_request()?),
                rebuild: rebuild.clone(), height: row.bounds.size.height, ink, width, slack, visible: source,
            });
        }
        let overlay = if column.overlay.is_some() {
            use crate::scene::{PaintOperationRef, PrimitiveRef};
            let PaintOperationRef::Primitive(PrimitiveRef::Quad(fill)) = frame.scene().paint_operations.view(cursor)?
                else { return None; };
            cursor += 1;
            Some(overlay_color.unwrap_or(fill.background))
        } else { None };
        if y != old.bounds.bottom() || cursor != after.end.scene_index { return None; }
        Some(Box::new(Self {
            visible, scratch: Vec::new(),
            key: slot.key, parent: parent.clone(), order: column.rows.clone(), rows,
            bounds: old.bounds, context: old.context, available_width, width, minimum_width, overlay,
            scene: after.start.scene_index..after.end.scene_index, top, grayscale,
        }))
    }

    fn width(spec: Option<crate::Length>, available: Pixels, rem: Pixels) -> Option<Pixels> {
        let width = match spec {
            None | Some(crate::Length::Auto) => available,
            Some(crate::Length::Definite(length)) => length.to_pixels(available.into(), rem),
        };
        (width > Pixels::ZERO && width <= available).then_some(width)
    }

    pub(in crate::window) fn parent_of(&self, child: EntityId) -> Option<EntityId> {
        self.rows.contains_key(&child).then(|| self.parent.view.entity_id())
    }

    pub(super) fn reconcile(
        &mut self, window: &mut Window, next: ColumnEdit, color: Option<Background>,
        gaps: &mut Vec<Box<PrebuiltGap>>, cx: &mut App,
    ) -> Option<Membership> {
        let original = self.parent.column.as_ref()?;
        if next.overlay != original.overlay { return None; }
        let width = Self::width(next.width, self.available_width, self.context.rem_size)?;
        if width != self.width {
            if self.minimum_width.is_none_or(|minimum| width <= minimum) {
                return None;
            }
            self.width = width;
            self.bounds.size.width = width.round();
        }
        self.overlay = color;
        let mut changes = Membership::default();
        let RowEdits { order, removed, added, .. } = next.rows;
        if !removed.is_empty() || !added.is_empty() {
            let template = &self.rows.get(self.order.first()?)?.rebuild;
            let parent_key = template.parent_layout_key;
            if template.application_id.split_last()?.1 != &self.parent.application_id[..] {
                return None;
            }
            let first = window.rendered_frame.unique_view_position(self.parent.view.entity_id())? + 1;
            let original_slots = first..first + original.rows.len();
            for (i, owner) in added {
                if self.rows.contains_key(&owner) || owner == self.parent.view.entity_id()
                    || window.rendered_frame.dispatch_tree.has_view_route(owner)
                        && !window.rendered_frame.unique_view_position(owner).is_some_and(|p| original_slots.contains(&p)) { return None; }
                let view = window.rendered_parent.as_mut()?.2.downcast_mut::<crate::Div>()?.column_view(i)?;
                let mut path = ElementIdStack::from_prefix(self.parent.application_id.clone());
                path.push(ElementId::View(owner));
                let rebuild = Rc::new(ViewRebuild {
                    application_id: path.global_id(), parent_layout_key: parent_key,
                    view: view.downgrade(), layout: self.parent.layout.clone(), splice_supported: true,
                    passive: None, column: None,
                });
                let before = window.layout_engine.as_ref()?.persistent_count();
                let start = cx.entities.dependency_read_index();
                // A reinserted identity may have changed while it was detached.
                window.direct_dirty_views.insert(owner);
                let gap = window.request_gap(rebuild, view.into_element(), cx);
                gaps.push(gap);
                let gap = gaps.last()?;
                let rebuild = gap.state.rebuild.clone()?;
                if rebuild.passive.is_none() || !rebuild.splice_supported
                    || gap.states.iter().next().is_some()
                    || window.next_input_readers.get_mut().contains_key(&owner) { return None; }
                let claims = window.layout_engine.as_ref()?.inserted_row(before, &gap.claims, gap.layout_id)?;
                let reads = cx.entities.dependency_reads_since(start);
                let own = crate::OwnerOwnReads { entities: reads.entities.clone(), globals: reads.globals.clone() };
                changes.entities.extend_from_slice(&reads.entities);
                changes.reads.push(window.invalidator.prepare_boundary_captured_owner(
                    owner, &[owner], Some((reads, own)))?);
                self.rows.insert(owner, Row {
                    key: gap.key, root: gap.layout_id, claims, rebuild,
                    height: Pixels::ZERO, ink: Pixels::ZERO..Pixels::ZERO, width, slack: None, visible: None,
                });
            }
            for owner in removed {
                let row = self.rows.remove(&owner)?;
                self.bounds.size.height -= row.height;
                changes.retired.push((owner, row.key, row.root, row.claims));
                changes.reads.push(window.invalidator.prepare_boundary_captured_owner(owner, &[owner], None)?);
            }
        }
        if let Some(order) = order { self.order = order; }
        Some(changes)
    }

    pub(super) fn update(
        &mut self, window: &mut Window, owners: &[EntityId], gaps: &mut Vec<Box<PrebuiltGap>>,
        started: Instant, cx: &mut App,
    ) -> Option<FramePhaseMetrics> {
        if !same_splice_geometry(&self.parent.layout, &window.current_retained_paint_context())
            || window.static_text_grayscale() != self.grayscale { return None; }
        let parent = self.parent.view.entity_id();
        let generation = window.text_system.begin_leaf_update()?;
        let edits = if owners.contains(&parent) {
            let (next, color) = window.render_column(self.key, &self.parent, &self.order, cx)?;
            self.reconcile(window, next, color, gaps, cx)?
        } else { Membership::default() };
        for &owner in owners {
            if owner == parent { continue; }
            let row = self.rows.get(&owner)?;
            window.request_patch(row.key, row.rebuild.clone(), row.root, &row.claims, gaps, cx)?;
        }
        self.paint(window, gaps, edits, generation, started, cx)
    }

    pub(super) fn paint(
        &mut self, window: &mut Window, gaps: &[Box<PrebuiltGap>], membership: Membership, generation: u64,
        started: Instant, cx: &mut App,
    ) -> Option<FramePhaseMetrics> {
        if !window.global_ids.get_mut().can_finish_partial_frame() { return None; }
        let layout_start = Instant::now();
        let width = self.bounds.size.width;
        for gap in gaps {
            let row = self.rows.get_mut(&gap.view.owner())?;
            row.rebuild = gap.state.rebuild.clone()?;
            let height = row.height;
            let earliest = row.layout(self.width, self.grayscale, window, cx)?;
            self.bounds.size.height += row.height - height;
            self.top = self.top.min(row.ink.start);
            if window.layout_engine.as_ref()?.centered_text_row(row.root) {
                self.top = self.top.min(earliest);
            } else {
                self.minimum_width = self.minimum_width.zip(row.slack).map(|(old, used)| old.max(used));
            }
        }
        let mask = self.context.content_mask;
        let mut next = mem::take(&mut self.scratch);
        next.clear();
        let mut origin = self.bounds.origin;
        for &owner in &self.order {
            if origin.y + self.top >= mask.bounds.bottom() { break; }
            let row = self.rows.get_mut(&owner)?;
            // A fixed-height row below the greatest possible ink overhang
            // cannot contribute pixels at any width. Settle a stale row when
            // it can cross the clip, including after an insertion or a move.
            if row.width != self.width && row.slack.is_none_or(|used| self.width <= used) {
                let height = row.height;
                row.layout(self.width, self.grayscale, window, cx)?;
                if row.height != height || row.ink.start < self.top { return None; }
            }
            if origin.y + row.ink.start >= mask.bounds.bottom() {
                origin.y += row.height;
                continue;
            }
            let bounds = Bounds::new(origin, size(width, row.height));
            let complete = |top| top + row.ink.start >= mask.bounds.top() && top + row.ink.end <= mask.bounds.bottom();
            let source = row.visible.filter(|&index| self.visible.get(index).is_some_and(|old| {
                old.owner == owner && (old.bounds.top() == bounds.top()
                    || (complete(old.bounds.top()) && complete(bounds.top())))
            }));
            if source.is_none() {
                let body = row.rebuild.passive.as_deref()?;
                let delta = origin - window.layout_bounds(row.root).origin;
                window.with_element_offset(delta, |window| body.prepaint(window, cx));
            }
            row.visible = Some(next.len());
            next.push(Placement { owner, bounds, source, ops: 0..0 });
            origin.y += row.height;
        }
        let layout = layout_start.elapsed();
        let prepaint = started.elapsed();
        window.invalidator.set_phase(DrawPhase::Paint);
        let paint_start = Instant::now();
        let previous = window.rendered_frame.published_paint();
        let equal = self.overlay.is_none() && next.len() == self.visible.len()
            && next.iter().zip(&self.visible).all(|(a, b)| a.bounds == b.bounds);
        let mut edits = SmallVec::<[_; 8]>::new();
        let mut candidate = None;
        let mut scene_end = self.scene.end;
        window.with_content_mask(Some(mask), |window| {
            window.with_gap_scope(&self.parent.application_id, &self.context.text_style, |window| {
                if equal {
                    for (i, item) in next.iter_mut().enumerate() {
                        item.ops = self.visible[i].ops.clone();
                        if item.source == Some(i) { continue; }
                        let start = window.next_frame.painter.len();
                        self.draw_row(item, window, &previous, cx)?;
                        edits.push((item.ops.clone(), start..window.next_frame.painter.len()));
                    }
                    candidate = previous.scene.with_leaf_edits(window.next_frame.scene(), &edits);
                    if candidate.is_some() { return Some(()); }
                    window.next_frame.painter.clear();
                }
                window.replay_validated_scene(0..self.scene.start);
                for item in &mut next {
                    let start = window.next_frame.painter.len();
                    self.draw_row(item, window, &previous, cx)?;
                    item.ops = start..window.next_frame.painter.len();
                }
                if let Some(color) = self.overlay {
                    let mut bounds = self.bounds;
                    bounds.size.width = self.parent.column.as_ref()?.overlay?.to_pixels(window.rem_size()).round();
                    crate::paint_background_fill(window, bounds, color, Default::default(), Default::default());
                }
                let end = window.next_frame.painter.len();
                window.replay_validated_scene(self.scene.end..previous.scene.len());
                scene_end = end;
                Some(())
            })
        })?;
        if !window.can_finish_view_patch() { return None; }
        let paint = paint_start.elapsed();
        let finish = Instant::now();
        let text = window.text_system.finish_leaf_update(generation)?;
        let scene = candidate.unwrap_or_else(|| {
            window.next_frame.painter.finish_against_with_storage(&previous.scene);
            mem::swap(&mut window.rendered_frame.painter, &mut window.next_frame.painter);
            window.rendered_frame.painter.take_scene()
        });
        let result = Arc::new(Paint::new(scene, previous.geometry));
        membership.commit(window, cx);
        for gap in gaps {
            release_previous_rebuild(&mut window.rendered_frame, gap.view.owner(), gap.key);
        }
        self.scene.end = scene_end;
        self.scratch = mem::replace(&mut self.visible, next);
        window.finish_patch(result, [mask.bounds.scale(window.scale_factor)], text,
            FramePhaseMetrics { prepaint, layout, paint, ..Default::default() }, finish, cx)
    }

    fn draw_row(&self, item: &Placement, window: &mut Window, previous: &Paint, cx: &mut App) -> Option<()> {
        use crate::scene::{PaintOperationRef as Op, PrimitiveRef as Draw};
        let Some(index) = item.source else {
            self.rows[&item.owner].rebuild.passive.as_ref()?.paint(item.bounds, window, cx);
            return Some(());
        };
        let source = &self.visible[index];
        let mut ops = source.ops.clone();
        if source.bounds.size.width != item.bounds.size.width {
            let body = self.rows[&item.owner].rebuild.passive.as_ref()?;
            if body.paint_fill(item.bounds, window) {
                if !matches!(previous.scene.paint_operations.view(ops.start), Some(Op::Primitive(Draw::Quad(_)))) {
                    return None;
                }
                ops.start += 1;
            }
        }
        if source.bounds.origin == item.bounds.origin {
            window.replay_validated_scene(ops);
            return Some(());
        }
        // Both ink intervals fit inside the same fixed clip. Translate the
        // primitive only. The clip (including rounded corners) stays put.
        let delta = (item.bounds.origin - source.bounds.origin).scale(1.);
        let painter = &mut window.next_frame.painter;
        for op in previous.scene.paint_operations.get_range(ops)?.views() {
            match op {
                Op::StartLayer(bounds) => painter.push_layer(Bounds::new(bounds.origin + delta, bounds.size)),
                Op::EndLayer => painter.pop_layer(),
                Op::Primitive(draw @ (Draw::Quad(_) | Draw::MonochromeSprite(_) | Draw::PolychromeSprite(_))) =>
                    painter.insert_primitive(super::super::scroll_paint::move_primitive(draw, delta, |mask| mask)),
                _ => return None,
            }
        }
        Some(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_independent_of_moves_and_shifted_runs() {
        let ids = |ids: &[u64]| ids.iter().copied().map(EntityId::from).collect::<Vec<_>>();
        let old = ids(&[1, 2, 3, 4, 5]);
        for (next, gone, new) in [
            (old.clone(), ids(&[]), ids(&[])),
            (ids(&[4, 2, 1, 3, 5]), ids(&[]), ids(&[])),
            (ids(&[1, 2, 6, 4, 5]), ids(&[3]), ids(&[6])),
            (ids(&[1, 3, 5]), ids(&[2, 4]), ids(&[])),
            (ids(&[6, 1, 2, 7, 3, 4, 5]), ids(&[]), ids(&[6, 7])),
            (ids(&[1, 3, 3, 4, 5]), ids(&[2]), ids(&[3])),
        ] {
            let RowEdits { order, removed, added, .. } = reconcile_order(&old, next.len(), |i| next.get(i).copied()).unwrap();
            assert_eq!(order.as_deref().unwrap_or(&old), &next);
            assert_eq!(removed, gone.into_iter().collect());
            assert_eq!(added.iter().map(|&(i, id)| { assert_eq!(next[i], id); id }).collect::<Vec<_>>(), new);
        }
    }

    #[test]
    fn stable_order_has_one_identity_pass_without_a_new_order() {
        let ids = (1..=4096).map(EntityId::from).collect::<Vec<_>>();
        let mut reads = 0;
        let unchanged = reconcile_order(&ids, ids.len(), |i| {
            reads += 1;
            ids.get(i).copied()
        }).unwrap();
        assert!(unchanged.order.is_none());
        assert!(unchanged.added.is_empty() && unchanged.removed.is_empty());
        assert_eq!(reads, ids.len());

        let mut mixed = ids.clone();
        mixed.rotate_left(1);
        mixed[13] = EntityId::from(7_001);
        mixed.remove(101);
        mixed.insert(1_333, EntityId::from(7_002));
        mixed.swap(23, 3_322);
        let mut reads = 0;
        let edits = reconcile_order(&ids, mixed.len(), |i| {
            reads += 1;
            mixed.get(i).copied()
        }).unwrap();
        assert_eq!(edits.order.as_ref(), Some(&mixed));
        assert_eq!(reads, mixed.len(), "the next identity should be read only once");
        assert!(edits.removed.contains(&ids[14]) && edits.removed.contains(&ids[102]));
        assert_eq!(edits.removed.len(), 2);
        assert_eq!(edits.provisional_edits, 10, "falsely invalidated a stable run");
        assert_eq!(edits.added, vec![(13, EntityId::from(7_001)), (1_333, EntityId::from(7_002))]);
        assert!(reconcile_order(&ids, ids.len(), |i| (i != 47).then(|| ids[i])).is_none());
    }
}
