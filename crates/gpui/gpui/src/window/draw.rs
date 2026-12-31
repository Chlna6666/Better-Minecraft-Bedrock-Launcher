use super::*;
use crate::div;

fn record_draw_phase_metrics(metrics: FramePhaseMetrics) {
    crate::diagnostics::performance_metrics::publish_layout_work();
    record_first_frame_build_time(metrics.build);
    record_first_frame_layout_time(metrics.layout);
    record_first_frame_prepaint_time(metrics.prepaint);
    record_first_frame_paint_time(metrics.paint);
    record_first_frame_scene_finish_time(metrics.scene_finish);
    record_frame_phase_metrics(metrics);
}

pub(super) fn deadline_remaining_micros(deadline: Option<Instant>) -> Option<i64> {
    let deadline = deadline?;
    let now = Instant::now();
    let remaining = if deadline >= now {
        deadline
            .duration_since(now)
            .as_micros()
            .min(i64::MAX as u128) as i64
    } else {
        -(now
            .duration_since(deadline)
            .as_micros()
            .min(i64::MAX as u128) as i64)
    };
    Some(remaining)
}

/// When a view gains or loses retained paint fragments, keep visually identical
/// prefix/suffix fragments out of the damage set. Retained View bounds are often
/// the entire page even when the inserted fragment is a small popup.
fn for_each_changed_fragment_count_bounds(
    previous_scene: &Scene,
    previous_segments: &[&RetainedSceneSegment],
    current_scene: &Scene,
    current_segments: &[&RetainedSceneSegment],
    mut visit: impl FnMut(Bounds<ScaledPixels>),
) {
    fn unchanged(
        previous_scene: &Scene,
        previous: &RetainedSceneSegment,
        current_scene: &Scene,
        current: &RetainedSceneSegment,
    ) -> bool {
        if previous.bounds != current.bounds {
            return false;
        }
        let (Some(current_range), Some(previous_range)) =
            (current.scene_range(current_scene), previous.scene_range(previous_scene))
        else { return false; };
        let mut changed = false;
        crate::paint::for_each_changed_bounds(
            current_scene,
            current_range,
            previous_scene,
            previous_range,
            |_| changed = true,
        ) && !changed
    }

    let common = previous_segments.len().min(current_segments.len());
    let mut prefix = 0;
    while prefix < common
        && unchanged(
            previous_scene,
            previous_segments[prefix],
            current_scene,
            current_segments[prefix],
        )
    {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < common - prefix
        && unchanged(
            previous_scene,
            previous_segments[previous_segments.len() - suffix - 1],
            current_scene,
            current_segments[current_segments.len() - suffix - 1],
        )
    {
        suffix += 1;
    }

    // Use actual painter bounds, not the enclosing View/layout rectangle.
    // Scene::bounds_for_range includes isolated blur groups and filter margins;
    // empty paint fragments do not contribute pixel damage.
    for fragment in &previous_segments[prefix..previous_segments.len() - suffix] {
        match fragment.scene_range(previous_scene) {
            Some(range) => {
                if let Some(bounds) = previous_scene.bounds_for_range(range) { visit(bounds); }
            }
            None => visit(fragment.bounds),
        }
    }
    for fragment in &current_segments[prefix..current_segments.len() - suffix] {
        match fragment.scene_range(current_scene) {
            Some(range) => {
                if let Some(bounds) = current_scene.bounds_for_range(range) { visit(bounds); }
            }
            None => visit(fragment.bounds),
        }
    }
}

/// Opaque differential oracle for native stress tools. Kept out of timed sampling.
#[doc(hidden)]
#[derive(Default)]
pub struct RetainedSceneOracle {
    previous: Option<Arc<frame::Paint>>,
}

impl RetainedSceneOracle {
    /// Compare the committed retained scene with an extra complete draw of the same model state.
    /// Call outside the root view's update and never during a performance sample.
    pub fn verify(&mut self, window: &mut Window, cx: &mut App) -> anyhow::Result<bool> {
        fn mismatch(observed: &Scene, expected: &Scene) -> Option<usize> {
            use crate::scene::{PaintOperationRef::Primitive, PrimitiveRef};
            observed.paint_operations.views().zip(expected.paint_operations.views())
                .position(|(a, b)| match (a, b) {
                    // IDs and cache generations are storage identities which differ on
                    // freshly tessellated paths. Compare all drawn path data instead.
                    (Primitive(PrimitiveRef::Path(a)), Primitive(PrimitiveRef::Path(b))) => {
                        a.bounds != b.bounds || a.content_mask != b.content_mask
                            || a.vertices != b.vertices || a.color != b.color
                            || a.animation_id.and_then(|id| observed.animation_value(id))
                                != b.animation_id.and_then(|id| expected.animation_value(id))
                    }
                    _ => !crate::paint::paint_operations_match(observed, a, expected, b),
                })
                .or_else(|| (observed.len() != expected.len()).then(|| observed.len().min(expected.len())))
        }

        anyhow::ensure!(!window.draw_was_degraded(), "oracle observed an incomplete progressive draw");
        let observed = window.rendered_frame.published_paint();
        window.refresh();
        window.force_full_redraw.set(true);
        window.with_critical_draw(|window| window.draw(cx).clear());
        anyhow::ensure!(!window.draw_was_degraded(), "oracle full draw did not commit");
        let reference = window.rendered_frame.scene();
        if let Some(at) = mismatch(&observed.scene, reference) {
            anyhow::bail!("retained scene differs from full rebuild at item {at}: {} vs {} operations",
                observed.scene.len(), reference.len());
        }
        let changed = self.previous.as_ref().is_some_and(|previous| mismatch(&observed.scene, &previous.scene).is_some());
        self.previous = Some(observed);
        Ok(changed)
    }
}

impl Window {
    pub(super) fn publish_retained_paint(
        &mut self, paint: Arc<super::Paint>,
        damage: impl IntoIterator<Item = Bounds<crate::ScaledPixels>>,
        started: Instant, cx: &mut App,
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
        self.last_generation_stats = super::state::FrameGenerationStats::default();
        self.last_generation_stats.scene = self.rendered_frame.scene().frame_metrics();
        self.last_generation_stats.frame_retained_capacity = self.rendered_frame.retained_capacity();
        self.last_generation_stats.scene_finish_elapsed = started.elapsed();
        self.last_generation_stats.finalize_elapsed = started.elapsed();
        super::record_dirty_region_metrics(self.render_dirty_region.rect_count(), self.render_dirty_region.area() as usize);
        super::record_scene_frame_metrics(self.last_generation_stats.scene);
        super::record_frame_retained_capacity(self.last_generation_stats.frame_retained_capacity);
        self.reset_cursor_style(cx);
    }

    /// Produces a new frame and assigns it to `rendered_frame`. To actually show
    /// the contents of the new [`Scene`], use [`Self::present`].
    #[profiling::function]
    pub fn draw(&mut self, cx: &mut App) -> ArenaClearNeeded {
        let _element_arena_scope = ElementArenaScope::enter();
        #[cfg(feature = "bench-support")]
        let _retention_miss_scope = crate::diagnostics::retention_miss::FrameScope::begin();
        let frame_started_at = Instant::now();
        let client_frame_changed = self.sync_managed_client_frame();
        // Starting, replacing or consuming a drag changes hover/can-drop semantics. Rebuild
        // once at the transition, including drops handled entirely inside an element.
        let drag_changed = match (&self.committed_drag, &cx.active_drag) {
            (None, None) => false,
            (Some(previous), Some(current)) => !previous.matches(current),
            _ => true,
        };
        self.force_view_cache_refresh |= drag_changed;
        if !client_frame_changed && self.active_column.is_none() && self.try_commit_scroll_placement(cx) {
            let metrics = FramePhaseMetrics {
                build: frame_started_at.elapsed(),
                scene_finish: self.last_generation_stats.scene_finish_elapsed,
                ..FramePhaseMetrics::default()
            };
            #[cfg(feature = "bench-support")]
            self.trace_frame_tail("placement", metrics);
            record_draw_phase_metrics(metrics);
            return ArenaClearNeeded::new();
        }
        // The geometry this frame is laid out with is fixed for its whole
        // lifetime; a native resize arriving later is a new generation.
        self.next_frame_epoch = self.viewport_epoch;
        let previous_scene_was_empty = self.rendered_frame.scene().len() == 0;
        let debug_force_full_redraw = self.begin_debug_visualization_frame(cx);
        let mut force_full_redraw = self.force_full_redraw.get() || debug_force_full_redraw;
        let had_column = self.active_column.is_some();
        let (restored_input_handler_index, directly_dirty_views) = self.begin_draw_cycle(cx);
        let mut phase_metrics = {
            // One recording scope covers all phases, including state reads
            // in measurement, prepaint and paint outside View::render.
            let _state_reads = cx.entities.begin_state_reads();
            if !force_full_redraw && restored_input_handler_index.is_none()
                && let Some(mut metrics) = self.try_patch_views(&directly_dirty_views, cx)
            {
                metrics.build = frame_started_at.elapsed();
                self.record_debug_frame_time(metrics.build, cx);
                #[cfg(feature = "bench-support")]
                self.trace_frame_tail("patch", metrics);
                record_draw_phase_metrics(metrics);
                return ArenaClearNeeded::new();
            }
            if had_column {
                // Generic records carry the original placement. A change outside
                // the isolated column must rebuild those records before reuse.
                self.active_column = None;
                self.force_view_cache_refresh = true;
                force_full_redraw = true;
            }
            self.draw_roots(cx)
        };
        self.next_frame.window_active = self.active.get();

        if self.draw_was_degraded && self.has_completed_rendered_frame {
            let result = {
                cx.entities.discard_frame_dependencies();
                self.finish_degraded_draw(restored_input_handler_index)
            };
            phase_metrics.build = frame_started_at.elapsed();
            self.global_ids.get_mut().abort_frame();
            #[cfg(feature = "bench-support")]
            self.trace_frame_tail("degraded", phase_metrics);
            record_draw_phase_metrics(phase_metrics);
            return result;
        }

        // Register requested input handler with the platform window.
        if let Some(input_handler) = self
            .next_frame
            .input_handlers
            .take_last()
        {
            self.platform_window.set_input_handler(input_handler);
        }

        phase_metrics.scene_finish = self.finish_completed_draw(
            previous_scene_was_empty,
            force_full_redraw,
            &directly_dirty_views,
            cx,
        );
        if drag_changed {
            self.committed_drag = cx.active_drag.as_ref().map(state::DragFrameContext::from_drag);
        }
        self.publish_ime_geometry(cx);
        self.global_ids.get_mut().finish_frame();
        phase_metrics.build = frame_started_at.elapsed();
        self.record_debug_frame_time(phase_metrics.build, cx);
        #[cfg(feature = "bench-support")]
        self.trace_frame_tail("completed", phase_metrics);
        record_draw_phase_metrics(phase_metrics);
        ArenaClearNeeded::new()
    }

    // Diagnostic builds only. Reuse the timestamps already collected by
    // draw; do not add per-element clocks, allocation tracking or a history
    // buffer to the normal build. Layout is included in prepaint, and scene
    // finish is included in completed-frame finalization.
    #[cfg(feature = "bench-support")]
    fn trace_frame_tail(&self, path: &'static str, metrics: FramePhaseMetrics) {
        if metrics.build < Duration::from_millis(1)
            || !log::log_enabled!(target: "gpui::frame_tail", log::Level::Trace)
        {
            return;
        }
        if path != "completed" {
            log::trace!(
                target: "gpui::frame_tail",
                "path={} window={} epoch={} total_us={} layout_us={} prepaint_us={} paint_us={} scene_finish_us={} retention_misses={:?}",
                path, self.handle.window_id().as_u64(), self.committed_epoch,
                metrics.build.as_micros(), metrics.layout.as_micros(),
                metrics.prepaint.as_micros(), metrics.paint.as_micros(),
                metrics.scene_finish.as_micros(),
                crate::diagnostics::retention_miss::snapshot(),
            );
            return;
        }
        let stats = &self.last_generation_stats;
        let dirty = self.dirty_frame_diagnostics.borrow();
        log::trace!(
            target: "gpui::frame_tail",
            "path={} window={} epoch={} total_us={} layout_us={} root_layout_us={} prepaint_us={} paint_us={} scene_finish_us={} finalize_us={} direct_views={} ancestor_views={} rendered_views={} layout_nodes={} measured_nodes={} layout_roots={} text_misses={} measured_rows={} primitives={} replayed_primitives={} rebuilt_segments={} reused_segments={} frame_capacity={} full_damage={} retention_misses={:?}",
            path, self.handle.window_id().as_u64(), self.committed_epoch,
            metrics.build.as_micros(), metrics.layout.as_micros(),
            stats.prepaint_breakdown.root_layout.as_micros(),
            metrics.prepaint.as_micros(), metrics.paint.as_micros(),
            metrics.scene_finish.as_micros(), stats.finalize_elapsed.as_micros(),
            dirty.direct_dirty_views, dirty.traversal_ancestor_views,
            dirty.rendered_views, stats.layout.nodes, stats.layout.measured_nodes,
            stats.layout.roots, stats.text_layout.misses, stats.list_measured_items,
            stats.scene.primitives, stats.scene.replayed_primitives,
            stats.scene.segment_rebuild_count, stats.scene.segment_reuse_count,
            stats.frame_retained_capacity, self.render_dirty_region.is_full(),
            crate::diagnostics::retention_miss::snapshot(),
        );
    }

    fn begin_draw_cycle(&mut self, cx: &mut App) -> (Option<usize>, SmallVec<[EntityId; 8]>) {
        self.next_frame.painter.scene.paint_operations
            .reclaim_primitives(mem::take(&mut self.rendered_frame.spare_primitives));
        self.element_states.begin_frame();
        if self.rendered_frame.accessed_element_states.len() == 0 {
            self.element_states.authenticate_empty();
        }
        if self.element_states.has_access_refs() {
            self.next_frame.accessed_element_states.begin_replay(&self.rendered_frame.accessed_element_states);
        }
        let was_dirty = self.invalidator.is_dirty();
        let frame_budget = self.frame_throttle.frame_budget();
        self.dirty_frame_scheduled = false;
        self.draw_deadline = Some(Instant::now() + frame_budget);
        self.draw_was_degraded = false;
        self.last_generation_stats.prepaint_breakdown = state::PrepaintWorkBreakdown::default();
        self.last_generation_stats
            .deadline_remaining_at_prepaint_start_us = None;
        self.last_generation_stats
            .deadline_remaining_at_layout_start_us = None;
        self.last_generation_stats
            .deadline_remaining_at_paint_start_us = None;
        record_layout_recompute(self.handle.window_id().as_u64());
        if let Some(started_at) = self.invalidator.take_dirty_to_present_start() {
            self.active_dirty_to_present_started_at = Some(
                self.active_dirty_to_present_started_at
                    .map_or(started_at, |active| active.min(started_at)),
            );
        }
        self.fast_layout.end_frame();
        self.paint_layout_key = None;
        let directly_dirty_views = self.invalidate_entities();
        self.pending_list_measured_items = 0;
        cx.entities.begin_frame_dependencies();
        self.replayed_view_owners.clear();
        self.input_dependency_owner = None;
        self.next_input_readers.get_mut().clear();
        debug_assert!(self.rendered_entity_stack.is_empty());
        debug_assert!(self.view_bounds_stack.is_empty());
        // Defensive: an unwound draw could leave stale frames behind.
        self.view_bounds_stack.clear();
        self.invalidator.set_dirty(false);
        self.next_frame.scroll_rows.enabled = self.invalidator.row_replay_revision().is_some();
        // Unknown window changes may invalidate inherited context even when
        // another view-scoped notification was queued in the same frame.
        if was_dirty && !self.invalidator.active_view_scoped() {
            self.force_view_cache_refresh = true;
        }
        // Establish abort eligibility exactly once before Prepaint/Paint.
        // Time passing may clear the recent-input guard, but it must NEVER
        // retroactively make an already-running frame abortable.
        self.frame_can_degrade =
            !self.live_resize_active && self.progressive_degradation_conditions();
        self.requested_autoscroll = None;
        (self.restore_previous_input_handler(), directly_dirty_views)
    }

    fn restore_previous_input_handler(&mut self) -> Option<usize> {
        let Some(input_handler) = self.platform_window.take_input_handler() else {
            return None;
        };

        Some(self.rendered_frame.input_handlers.restore(input_handler))
    }

    fn finish_degraded_draw(
        &mut self,
        restored_input_handler_index: Option<usize>,
    ) -> ArenaClearNeeded {
        self.degraded_draw_count = self.degraded_draw_count.saturating_add(1);
        self.element_states.abandon_frame();
        self.restore_input_handler_after_degraded_draw(restored_input_handler_index);
        self.finish_layout_and_text_frame(false);
        let frame_retained_capacity =
            self.next_frame.retained_capacity() + self.element_states.capacity();
        let scene_metrics = self.next_frame.scene().frame_metrics();
        self.last_generation_stats.scene = scene_metrics;
        self.last_generation_stats.frame_retained_capacity = frame_retained_capacity;
        self.last_generation_stats.list_measured_items = self.pending_list_measured_items;
        record_frame_retained_capacity(frame_retained_capacity);
        record_scene_frame_metrics(scene_metrics);
        self.rendered_frame
            .rollback_replayed_input_handlers(&mut self.next_frame);
        self.next_frame.clear();
        // Prepaint may already have computed a hit test against the rejected
        // frame. Event dispatch must see only the still-committed geometry.
        self.mouse_hit_test = self.pointer_hit_test(&self.rendered_frame, self.mouse_position);
        self.invalidator.set_dirty(true);
        self.refreshing = false;
        self.invalidator.set_phase(DrawPhase::None);
        // Layout claims were discarded by the abort; rebuild from native nodes.
        self.force_view_cache_refresh = true;
        self.recovering_degraded_draw = true;
        self.frame_can_degrade = false;
        self.draw_deadline = None;
        ArenaClearNeeded::new()
    }

    fn finish_completed_draw(
        &mut self,
        previous_scene_was_empty: bool,
        force_full_redraw: bool,
        directly_dirty_views: &[EntityId],
        cx: &mut App,
    ) -> Duration {
        let finalize_started_at = Instant::now();
        self.finish_layout_and_text_frame(true);
        let scene_finish_started_at = Instant::now();
        self.next_frame.finish(&mut self.rendered_frame);
        self.publish_row_membership_coverage();
        let accesses = &mut self.next_frame.accessed_element_states;
        let previous_accesses = &self.rendered_frame.accessed_element_states;
        let delta = accesses.finish_sparse_replay_delta(previous_accesses);
        let retired_replay_states = if self.element_states.is_bootstrapping() {
            let initial_len = delta.as_ref().filter(|delta| delta.initial_unedited).map(|_| accesses.len());
            self.element_states.finish_initial_accesses(initial_len)
        } else {
            delta.and_then(|delta|
                self.element_states.finish_replayed_delta(
                    delta.removed.into_iter().flat_map(|range| previous_accesses.keys(range)),
                    delta.inserted.into_iter().flat_map(|range| previous_accesses.keys(range))
                        .chain(delta.fresh.into_iter().flat_map(|range| accesses.keys(range))),
                ))
        };
        if retired_replay_states.is_none() {
            self.element_states.finish_frame(accesses.keys(0..accesses.len()));
        }
        let scene_finish_time = scene_finish_started_at.elapsed();
        let scene_animation_values = self
            .animation_engine
            .borrow()
            .scene_values(self.animation_time());
        let accumulate_unpresented_damage = self.needs_present.get();
        let mut backdrop_blur_damage = crate::paint::compute_backdrop_blur_damage(
            self.next_frame.scene(),
            self.rendered_frame.scene(),
            &scene_animation_values,
            self.presentation_state
                .animation_values_snapshot(self.rendered_frame.scene()),
        );
        if accumulate_unpresented_damage {
            backdrop_blur_damage.merge_from(&self.backdrop_blur_damage);
        }
        self.backdrop_blur_damage = backdrop_blur_damage;
        self.prepare_render_plan_for_next_frame(
            previous_scene_was_empty || force_full_redraw || self.draw_was_degraded,
            directly_dirty_views,
            accumulate_unpresented_damage,
        );
        let committed_layout_extent = (
            (self.viewport_size.width.0 * self.scale_factor)
                .round()
                .max(0.0) as u32,
            (self.viewport_size.height.0 * self.scale_factor)
                .round()
                .max(0.0) as u32,
        );
        let paint = self.next_frame.publish(
            PaintGeometry {
                layout_extent: Some(committed_layout_extent),
                layout_epoch: self.next_frame_epoch,
                scale_factor: self.scale_factor,
            },
            Some(&self.rendered_frame),
            self.platform_window.background_appearance() == crate::WindowBackgroundAppearance::Opaque,
        );
        self.presentation_state
            .publish_pending(paint, scene_animation_values);
        let scene_metrics = self.next_frame.scene().frame_metrics();
        self.last_generation_stats.scene = scene_metrics;
        self.last_generation_stats.list_measured_items = self.pending_list_measured_items;
        record_scene_frame_metrics(scene_metrics);

        self.invalidator.set_phase(DrawPhase::Focus);
        let previous_focus_path = self.rendered_frame.focus_path();
        let previous_window_active = self.rendered_frame.window_active;
        // Hitboxes, hit-test geometry and the scene become committed together:
        // pointer input must be interpreted in this generation, not in the
        // newest native one, or a fast edge drag tests live coordinates against
        // the previous layout.
        self.committed_epoch = self.next_frame_epoch;
        self.committed_scale_factor = self.scale_factor;
        self.platform_window.set_committed_geometry(
            self.committed_epoch,
            self.viewport_size,
            self.scale_factor,
        );
        mem::swap(&mut self.rendered_frame, &mut self.next_frame);
        self.commit_passive_tooltip_binding();
        self.mounted_scroll_routing.get_mut().commit_source_storage(
            &mut self.rendered_frame.mounted_scroll_sources,
            &mut self.rendered_frame.mounted_scroll_registration,
            &mut self.next_frame.mounted_scroll_sources,
        );
        // Source ownership may have been deferred until publication.
        // Measure the actual committed storage, not the sparse build Vec.
        let frame_retained_capacity =
            self.rendered_frame.retained_capacity() + self.element_states.capacity();
        self.last_generation_stats.frame_retained_capacity = frame_retained_capacity;
        record_frame_retained_capacity(frame_retained_capacity);
        self.rendered_frame.scroll_rows.inherit_notification_routing(
            &mut self.next_frame.scroll_rows,
            self.invalidator.row_notification_epoch(),
        );
        #[cfg(target_os = "windows")]
        if force_full_redraw && crate::diagnostics::gpu_owner::resize_trace_enabled() {
            // Resizing a swapchain is not proof that the new Scene covers that extent.
            // A missing root cache invalidation can replay quads clipped to the old
            // viewport. Record the committed CPU Scene bounds, without a GPU readback.
            // Quads and sprites are measured separately because image content and its clip can
            // retain stale bounds even when the chrome quads track the new viewport.
            let scene = self.rendered_frame.scene();
            let (quad_right, quad_bottom) =
                scene
                    .quads
                    .iter()
                    .fold((0.0_f32, 0.0_f32), |(right, bottom), quad| {
                        (
                            right.max(quad.bounds.right().0),
                            bottom.max(quad.bounds.bottom().0),
                        )
                    });
            let (poly_right, poly_bottom, poly_clip_right, poly_clip_bottom) =
                scene.polychrome_sprites.iter().fold(
                    (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32),
                    |(right, bottom, clip_right, clip_bottom), sprite| {
                        (
                            right.max(sprite.bounds.right().0),
                            bottom.max(sprite.bounds.bottom().0),
                            clip_right.max(sprite.content_mask.bounds.right().0),
                            clip_bottom.max(sprite.content_mask.bounds.bottom().0),
                        )
                    },
                );
            let (mono_right, mono_bottom, mono_clip_right, mono_clip_bottom) =
                scene.monochrome_sprites.iter().fold(
                    (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32),
                    |(right, bottom, clip_right, clip_bottom), sprite| {
                        (
                            right.max(sprite.bounds.right().0),
                            bottom.max(sprite.bounds.bottom().0),
                            clip_right.max(sprite.content_mask.bounds.right().0),
                            clip_bottom.max(sprite.content_mask.bounds.bottom().0),
                        )
                    },
                );
            log::info!(
                target: "gpui_resize_trace",
                "gpui_resize stage=scene window_id={} physical_px={}x{} scene_primitives={} quads={} quad_right_px={:.1} quad_bottom_px={:.1} poly_sprites={} poly_right_px={:.1} poly_bottom_px={:.1} poly_clip_right_px={:.1} poly_clip_bottom_px={:.1} mono_sprites={} mono_right_px={:.1} mono_bottom_px={:.1} mono_clip_right_px={:.1} mono_clip_bottom_px={:.1} force_full_redraw=true epoch={}",
                self.handle.window_id().as_u64(),
                (self.viewport_size.width.0 * self.scale_factor).round() as u32,
                (self.viewport_size.height.0 * self.scale_factor).round() as u32,
                self.rendered_frame.scene().len(),
                scene.quads.len(),
                quad_right,
                quad_bottom,
                scene.polychrome_sprites.len(),
                poly_right,
                poly_bottom,
                poly_clip_right,
                poly_clip_bottom,
                scene.monochrome_sprites.len(),
                mono_right,
                mono_bottom,
                mono_clip_right,
                mono_clip_bottom,
                self.next_frame_epoch,
            );
        }
        // Keep UI generations plus active/pending presentation snapshots live before the previous
        // frame becomes scratch. A still-active older publication keeps its payload while this frame starts a new builder.
        self.prune_static_image_atlas_residency();
        self.next_frame.clear_for_reuse(&self.rendered_frame);
        log::trace!(
            target: "gpui::memory",
            "retained metadata window={} committed_inline_bytes={} scratch_inline_bytes={} records={} record_inline_bytes={}",
            self.handle.window_id().as_u64(),
            self.rendered_frame.retained_metadata_inline_bytes(),
            self.next_frame.retained_metadata_inline_bytes(),
            self.rendered_frame.view_retention_records.len(),
            std::mem::size_of::<super::view_retention::StoredViewRecord>(),
        );
        self.viewport_dependent_views
            .borrow_mut()
            .retain(|view_id| {
                !self
                    .rendered_frame
                    .dispatch_tree
                    .view_path_reversed(*view_id)
                    .next()
                    .is_none()
            });
        if self
            .animation_engine
            .borrow_mut()
            .retain_scene_animation_cache(self.rendered_frame.scene())
        {
            self.scene_animation_needs_commit.set(true);
        }
        let current_focus_path = self.rendered_frame.focus_path();
        let current_window_active = self.rendered_frame.window_active;

        self.emit_focus_change_events(
            previous_focus_path,
            previous_window_active,
            current_focus_path,
            current_window_active,
            cx,
        );

        debug_assert!(self.rendered_entity_stack.is_empty());
        self.record_entities_accessed(cx);
        self.commit_input_reads();
        self.checked_scroll_generation = None;

        self.reset_cursor_style(cx);
        self.refreshing = false;
        self.invalidator.set_phase(DrawPhase::None);
        self.force_full_redraw.set(false);
        self.force_view_cache_refresh = false;
        self.recovering_degraded_draw = false;
        self.frame_can_degrade = false;
        self.has_completed_rendered_frame = true;
        // A layout RAF may notify and rebuild a view after its sampled value has already
        // converged. Retain the newly built CPU scene, but do not encode, upload, or present an
        // identical framebuffer. Platform exposure and explicit presentation requests still use
        // the presentation-only path without coming through this flag.
        // A new animation generation is a compositor update even if the retained primitives
        // have identical pixels. Hand it off here before native presentation resumes the old packet.
        self.needs_present
            .set(self.scene_animation_needs_commit.get() || !self.render_dirty_region.is_empty());
        if self.draw_was_degraded {
            self.invalidator.set_dirty(true);
        } else {
            self.dirty_views.clear();
            self.direct_dirty_views.clear();
            self.animation_dirty_region = Default::default();
        }
        self.finish_debug_visualization_frame(cx);
        self.draw_deadline = None;
        self.last_generation_stats.scene_finish_elapsed = scene_finish_time;
        // Release retired state only after the complete native frame
        // and its dependency/input routing have been published.
        drop(retired_replay_states);

        self.last_generation_stats.finalize_elapsed = finalize_started_at.elapsed();

        scene_finish_time
    }

    fn finish_layout_and_text_frame(&mut self, committed: bool) {
        self.discard_prebuilt_gaps();
        self.prebuilt_state_relocations.clear();
        let mut layout_metrics = LayoutFrameMetrics::default();
        let mut layout_cache_metrics = LayoutCacheFrameMetrics::default();
        if let Some(layout_engine) = self.layout_engine.as_mut() {
            let (layout_cache_hits, layout_cache_misses) = layout_engine.layout_cache_metrics();
            layout_metrics = layout_engine.frame_metrics();
            layout_cache_metrics = LayoutCacheFrameMetrics {
                hits: layout_cache_hits,
                misses: layout_cache_misses,
            };
            record_layout_frame_metrics(layout_metrics);
            record_layout_cache_metrics(layout_cache_hits, layout_cache_misses);
            if committed {
                layout_engine.clear();
            } else {
                layout_engine.abort_frame();
            }
        }
        let text_layout_metrics = self.text_system().finish_frame();
        self.last_generation_stats.layout = layout_metrics;
        self.last_generation_stats.layout_cache = layout_cache_metrics;
        self.last_generation_stats.text_layout = text_layout_metrics;
    }

    fn emit_focus_change_events(
        &mut self,
        previous_focus_path: SmallVec<[FocusId; 8]>,
        previous_window_active: bool,
        current_focus_path: SmallVec<[FocusId; 8]>,
        current_window_active: bool,
        cx: &mut App,
    ) {
        if previous_focus_path != current_focus_path
            || previous_window_active != current_window_active
        {
            if !previous_focus_path.is_empty() && current_focus_path.is_empty() {
                self.focus_lost_listeners
                    .clone()
                    .retain(|listener| listener(self, cx));
            }

            let event = WindowFocusEvent {
                previous_focus_path: if previous_window_active {
                    previous_focus_path
                } else {
                    Default::default()
                },
                current_focus_path: if current_window_active {
                    current_focus_path
                } else {
                    Default::default()
                },
            };
            self.focus_listeners
                .clone()
                .retain(|listener| listener(&event, self, cx));
        }
    }

    fn restore_input_handler_after_degraded_draw(&mut self, restored_index: Option<usize>) {
        let restored_input_handler = restored_index
            .and_then(|index| self.rendered_frame.input_handlers.take(index))
            .or_else(|| {
                self.next_frame
                    .input_handlers
                    .take_last()
            });

        if let Some(input_handler) = restored_input_handler {
            self.platform_window.set_input_handler(input_handler);
        }
    }

    fn prepare_render_plan_for_next_frame(
        &mut self,
        force_full_redraw: bool,
        directly_dirty_views: &[EntityId],
        accumulate_unpresented_damage: bool,
    ) {
        let viewport = Bounds::new(Point::default(), self.viewport_size).scale(self.scale_factor);
        let mut dirty_region = if accumulate_unpresented_damage {
            mem::take(&mut self.render_dirty_region)
        } else {
            DirtyRegion::empty()
        };
        let accumulated_full = dirty_region.is_full();

        let scene_requires_full_redraw =
            crate::paint::requires_full_redraw_fallback(self.next_frame.scene());
        // Backdrop-filter output depends on pixels rendered before it. When a blur primitive is
        // added or removed (modal open/close is the common case), there is no current primitive on
        // one side of the transition whose spatial damage can represent all stale filtered pixels
        // from the other side. Pay for one full surface redraw on this low-frequency topology
        // transition; once the blur set is stable, ordinary source/hover damage remains spatial.
        let backdrop_blur_topology_changed = self.next_frame.scene().backdrop_blurs.len()
            != self.rendered_frame.scene().backdrop_blurs.len()
            || self.next_frame.scene().has_backdrop_blurs()
                != self.rendered_frame.scene().has_backdrop_blurs();
        // Root backdrop blurs (for example titlebar glass) have a well-defined
        // output clip in both scenes. A newly added/removed one only changes
        // pixels inside those clips. Nested element-blur captures can change
        // their composition dependencies, so they retain the full fallback.
        let local_root_blur_topology = backdrop_blur_topology_changed
            // Keep the full redraw fallback when the final backdrop disappears:
            // a transition to a blur-free scene may enable native partial present
            // before every rotating swapchain image contains initialized pixels.
            && self.next_frame.scene().has_backdrop_blurs()
            && self.next_frame.scene().blurs.is_empty()
            && self.rendered_frame.scene().blurs.is_empty();
        // Retained fragments are allowed to partition the Scene. Requiring a
        // *single* fragment to span every paint operation incorrectly forces
        // full damage on normal multi-view pages after one degraded frame.
        //
        // The committed previous Scene was never replaced by the aborted
        // generation. Diff the two completed painter streams directly; this
        // covers every visual operation regardless of the ownership partition.
        // A failed paint-range proof remains a conservative full redraw.
        // A pending full-viewport packet already covers every visible pixel.
        // A different extent must still follow the normal damage path.
        let pending_full_viewport = accumulated_full
            && dirty_region.union_bounds() == Some(viewport);
        let full_redraw_required = force_full_redraw
            || scene_requires_full_redraw
            || (backdrop_blur_topology_changed && !local_root_blur_topology)
            || pending_full_viewport;
        let mut recovery_scene_damage = DirtyRegion::empty();
        let recovery_diff_failed = self.recovering_degraded_draw
            && !full_redraw_required
            && !crate::paint::for_each_changed_bounds(
                self.next_frame.scene(),
                0..self.next_frame.scene().len(),
                self.rendered_frame.scene(),
                0..self.rendered_frame.scene().len(),
                |bounds| recovery_scene_damage.push(bounds),
            );
        let requires_full_redraw = full_redraw_required || recovery_diff_failed;
        let mut spatial_area = dirty_region.area();
        let mut empty_damage_fallback = false;

        if requires_full_redraw {
            if scene_requires_full_redraw {
                crate::diagnostics::performance_metrics::record_full_redraw_fallback();
            }
            dirty_region.mark_full(viewport);
        } else {
            if local_root_blur_topology {
                // Preserve the union of OLD and NEW output clips. Removal needs
                // the old pixels restored; addition needs the new pixels filled.
                // The Gaussian source halo remains the filter cache's separate
                // responsibility via backdrop_blur_damage.
                for blur in self
                    .rendered_frame
                    .scene()
                    .backdrop_blurs
                    .iter()
                    .chain(&self.next_frame.scene().backdrop_blurs)
                {
                    dirty_region.push(blur.bounds.intersect(&blur.content_mask.bounds));
                }
            }
            // `dirty_views` contains the ancestor path needed to reach dirty descendants during
            // retained reconciliation. That is a traversal/cache semantic, not a pixel-damage
            // semantic: treating every ancestor RetainedSceneSegment as changed makes a dirty root
            // segment turn a local child update into a full-window redraw. Compute damage from the
            // directly invalidated views instead and separately account for layout-induced moves.
            if self.recovering_degraded_draw {
                // One ordered painter diff already includes every changed
                // view/fragment and moved bound. Avoid repeating per-View
                // operation comparisons over the same freshly rebuilt Scene.
                for rect in recovery_scene_damage.rects() {
                    dirty_region.push(rect.bounds);
                }
            } else {
                self.add_direct_view_damage(&mut dirty_region, directly_dirty_views);
            }
            // Tooltip overlays can vanish during a replay-only draw with no dirty
            // app views. Damage their actual old/new pixels, including the shadow,
            // or a partial presenter can keep the old bubble in its framebuffer.
            if self.rendered_frame.painted_tooltip != self.next_frame.painted_tooltip {
                for (_, bounds) in [self.rendered_frame.painted_tooltip, self.next_frame.painted_tooltip]
                    .into_iter()
                    .flatten()
                {
                    dirty_region.push(bounds);
                }
            }
            for rect in self.animation_dirty_region.rects() {
                dirty_region.push(rect.bounds);
            }

            for bounds in crate::paint::backdrop_blur_output_damage(
                self.next_frame.scene(),
                &self.backdrop_blur_damage,
            ) {
                dirty_region.push(bounds);
            }

            spatial_area = dirty_region.area();
            if dirty_region.is_empty() && self.next_frame.retained_scene_segments.is_empty() {
                empty_damage_fallback = true;
                dirty_region.mark_full(viewport);
            } else if !dirty_region.is_empty() {
                dirty_region.coalesce_if_large(viewport, DIRTY_REGION_FULL_REDRAW_RATIO);
            }
        }

        log::trace!(target: "gpui::diagnostics",
            "GPUI damage decision: window_id={} scene_revision={} full={} forced={} scene_fallback={} blur_topology={} local_blur_topology={} recovery={} accumulated_full={} empty_fallback={} spatial_area={} direct_views={:?}",
            self.handle.window_id().as_u64(), self.next_frame.scene().revision,
            dirty_region.is_full(), force_full_redraw, scene_requires_full_redraw,
            backdrop_blur_topology_changed, local_root_blur_topology,
            recovery_diff_failed, accumulated_full, empty_damage_fallback,
            spatial_area, directly_dirty_views);

        if self.recovering_degraded_draw && dirty_region.is_full() {
            self.recovery_full_redraw_count = self.recovery_full_redraw_count.saturating_add(1);
        }
        self.render_present_mode = if dirty_region.is_full()
            || (dirty_region.is_empty() && self.next_frame.retained_scene_segments.is_empty())
        {
            PartialPresentMode::FullRedraw
        } else {
            PartialPresentMode::Partial
        };
        record_dirty_region_metrics(dirty_region.rect_count(), dirty_region.area() as usize);
        self.render_dirty_region = dirty_region;
        self.idle_render_frames = 0;
        self.render_trim_policy = RetainedResourceTrimPolicy::None;
    }

    fn add_direct_view_damage(
        &self,
        dirty_region: &mut DirtyRegion,
        directly_dirty_views: &[EntityId],
    ) {
        if directly_dirty_views.is_empty() {
            return;
        }

        let previous_entities = &self.rendered_frame.retained_scene_index;
        let current_entities = &self.next_frame.retained_scene_index;

        // Only directly invalidated views need operation comparisons here.
        // Degraded recovery uses a single whole-Scene ordered diff above.
        let mut diff_entity = |entity_id: &EntityId| {
            let previous = previous_entities.get(entity_id);
            let current = current_entities.get(entity_id);
            let diffed = previous.zip(current).is_some_and(|(previous, current)| {
                if previous.len() != current.len() {
                    // The fragment-count change is handled by the ordered painter diff
                    // below. Falling back to Entry::bounds here damages the entire
                    // containing View (often the full window).
                    return true;
                }
                // A View may own more than one independently retained scene
                // fragment (e.g. a page body plus stable chrome). The old
                // single-fragment requirement incorrectly marked the ENTIRE
                // View dirty when just one fragment changed. Compare each
                // paired fragment's painter operations and invalidate only
                // the old/new pixels produced by that fragment.
                //
                // If any fragment cannot be compared, the caller retains the
                // conservative old+new View bounds fallback below.
                previous
                    .segments(&self.rendered_frame.retained_scene_segments)
                    .zip(current.segments(&self.next_frame.retained_scene_segments))
                    .all(|(previous_segment, current_segment)| {
                        let (Some(current_range), Some(previous_range)) = (
                            current_segment.scene_range(self.next_frame.scene()),
                            previous_segment.scene_range(self.rendered_frame.scene()),
                        ) else { return false; };
                        crate::paint::for_each_changed_bounds(
                            self.next_frame.scene(),
                            current_range,
                            self.rendered_frame.scene(),
                            previous_range,
                            |bounds| dirty_region.push(bounds),
                        )
                    })
            });
            if !diffed {
                if let Some(previous) = previous {
                    dirty_region.push(previous.bounds(&self.rendered_frame.retained_scene_segments));
                }
                if let Some(current) = current {
                    dirty_region.push(current.bounds(&self.next_frame.retained_scene_segments));
                }
            }
        };
        // A layout-driven spring may live inside a full-page view even
        // though only a small button changed. Compare the directly notified
        // view rather than damaging its entire containing region.
        for entity_id in directly_dirty_views {
            diff_entity(entity_id);
        }

        // Layout changes can move siblings even though those siblings were not directly notified.
        // Compare retained bounds across frames and damage only entities whose visual extent moved,
        // appeared, or disappeared. Stable ancestors such as MainWindow therefore remain clean.
        for (entity_id, current) in current_entities {
            match previous_entities.get(entity_id) {
                Some(previous) if previous.len() != current.len() => {
                    let old = previous
                        .segments(&self.rendered_frame.retained_scene_segments)
                        .collect::<SmallVec<[_; 4]>>();
                    let new = current
                        .segments(&self.next_frame.retained_scene_segments)
                        .collect::<SmallVec<[_; 4]>>();
                    for_each_changed_fragment_count_bounds(
                        self.rendered_frame.scene(),
                        &old,
                        self.next_frame.scene(),
                        &new,
                        |bounds| dirty_region.push(bounds),
                    );
                }
                Some(previous) => {
                    // A single moving fragment must not damage the other fragments
                    // of the same View, which may include an entire static background.
                    for (old, new) in previous
                        .segments(&self.rendered_frame.retained_scene_segments)
                        .zip(current.segments(&self.next_frame.retained_scene_segments))
                    {
                        if old.bounds != new.bounds {
                            dirty_region.push(old.bounds);
                            dirty_region.push(new.bounds);
                        }
                    }
                }
                None => {
                    for segment in current.segments(&self.next_frame.retained_scene_segments) {
                        dirty_region.push(segment.bounds);
                    }
                }
            }
        }
        for (entity_id, previous) in previous_entities {
            if !current_entities.contains_key(entity_id) {
                for segment in previous.segments(&self.rendered_frame.retained_scene_segments) {
                    dirty_region.push(segment.bounds);
                }
            }
        }
    }

    fn presentation_packet(&self) -> PresentationPacket {
        let paint = self
            .presentation_state
            .active_paint()
            .unwrap_or_else(|| self.rendered_frame.published_paint());
        // UI-owned platforms already supply the sampled values below. Sending their
        // timelines too repeats sampling and damage analysis on the renderer.
        let timelines = if self.platform_window.owns_scene_animations() {
            self.animation_engine.borrow().presentation_timelines()
        } else {
            Default::default()
        };
        let mut packet = PresentationPacket::new(
            paint,
            self.presentation_state
                .active_engine_animation_values()
                .iter()
                .copied(),
            timelines,
            self.animation_time(),
            self.render_dirty_region.clone(),
            self.backdrop_blur_damage.clone(),
            self.render_present_mode,
        );
        packet.window_id = self.handle.window_id().as_u64();
        if !self.presentation_state.has_pending_scene() {
            packet.dirty_started_at = self.active_dirty_to_present_started_at;
        }
        packet.set_frame_interval(self.frame_clock.interval());
        packet
    }

    fn record_entities_accessed(&mut self, cx: &mut App) {
        let mut entities = mem::take(&mut cx.entities.frame_entity_scratch);
        let (log, live_entities) = cx.entities.finish_frame_dependencies();
        self.invalidator.commit_frame_dependencies(
            log,
            &mut entities,
            &self.replayed_view_owners,
            |entity| live_entities.contains_key(entity),
            |owner| self.rendered_frame.dispatch_tree.has_view_route(owner),
        );
        let handle = self.handle;
        cx.record_entities_accessed(
            handle,
            // Try moving window invalidator into the Window
            self.invalidator.clone(),
            &entities,
        );
        cx.entities.frame_entity_scratch = entities;
    }

    fn invalidate_entities(&mut self) -> SmallVec<[EntityId; 8]> {
        let mut views = self.invalidator.take_views();
        for entity in views.drain() {
            self.mark_view_dirty(entity);
        }
        self.invalidator.replace_views(views);
        self.direct_dirty_views.iter().copied().collect()
    }

    /// Acknowledge a drawn frame in element tests using the real presentation path.
    #[cfg(test)]
    pub(crate) fn test_present(&mut self) -> PlatformFrameResult {
        self.present()
    }

    #[profiling::function]
    pub(super) fn present(&mut self) -> PlatformFrameResult {
        #[cfg(feature = "profiler")]
        let _profile = crate::diagnostics::foreground_profiler::ForegroundWorkSpan::submit(
            self.handle.window_id().as_u64(),
        );
        self.presentation_state.activate_pending();
        let result = self.platform_window.draw(self.presentation_packet());
        if result == PlatformFrameResult::Submitted {
            crate::diagnostics::performance_metrics::window::record_synchronous_present(
                self.handle.window_id().as_u64(),
            );
        }
        if result.is_accepted() {
            self.needs_present.set(false);
            self.scene_animation_needs_commit.set(false);
        }
        profiling::finish_frame!();
        result
    }

    pub(super) fn present_framebuffer_only(&mut self) -> PlatformFrameResult {
        #[cfg(feature = "profiler")]
        let _profile = crate::diagnostics::foreground_profiler::ForegroundWorkSpan::submit(
            self.handle.window_id().as_u64(),
        );
        self.presentation_state.activate_pending();
        let result = self
            .platform_window
            .present_framebuffer_only(self.presentation_packet());
        if result == PlatformFrameResult::Submitted {
            crate::diagnostics::performance_metrics::window::record_synchronous_present(
                self.handle.window_id().as_u64(),
            );
        }
        if result.is_accepted() {
            self.needs_present.set(false);
            self.scene_animation_needs_commit.set(false);
        }
        profiling::finish_frame!();
        result
    }

    fn draw_roots(&mut self, cx: &mut App) -> FramePhaseMetrics {
        self.last_generation_stats
            .deadline_remaining_at_prepaint_start_us =
            deadline_remaining_micros(self.draw_deadline);
        let prepaint_started_at = Instant::now();
        self.invalidator.set_phase(DrawPhase::Prepaint);
        self.tooltip_bounds.take();
        self.passive_tooltip_binding = Default::default();
        super::element_work::reset();

        let _inspector_width: Pixels = rems(30.0).to_pixels(self.rem_size());
        let root_size = {
            #[cfg(any(feature = "inspector", debug_assertions))]
            {
                self.viewport_size
            }
            #[cfg(not(any(feature = "inspector", debug_assertions)))]
            {
                self.viewport_size
            }
        };

        let root_prepaint_started_at = Instant::now();
        // Render the root view as an ordinary element subtree. Unchanged children reconcile
        // through the regular element retained replay proofs; there is no separate view cache
        // boundary wrapping the whole window.
        let content_mask = self.managed_client_mask();
        let content_root = div()
            .size_full()
            .child(self.root.as_ref().unwrap().clone());
        let mut root_element = self.managed_client_root(content_root).into_any_element();
        let root_layout_elapsed = self.with_critical_draw(|window| {
            let layout_started_at = Instant::now(); // Profiling; visual sampling keeps the frame clock.
            root_element.layout_as_root(root_size.into(), window, cx);
            let layout_elapsed = layout_started_at.elapsed();
            root_element.prepaint_at(Point::default(), window, cx);
            layout_elapsed
        });
        let root_prepaint_elapsed = root_prepaint_started_at.elapsed();

        let deferred_prepaint_started_at = Instant::now();
        #[cfg(any(feature = "inspector", debug_assertions))]
        let inspector_element = if self.inspector.is_some() && self.draw_budget_exhausted() {
            self.degrade_current_draw();
            None
        } else {
            self.prepaint_inspector(_inspector_width, cx)
        };

        if !self.next_frame.deferred_draws.is_empty() && self.draw_budget_exhausted() {
            self.degrade_current_draw();
        } else {
            self.prepaint_deferred_draws(cx);
        }
        let sorted_deferred_draws = if self.draw_was_degraded() {
            SmallVec::new()
        } else {
            self.deferred_draw_traversal_order()
        };

        let deferred_prepaint_elapsed = deferred_prepaint_started_at.elapsed();
        let overlay_prepaint_started_at = Instant::now();
        let mut prompt_element = None;
        let mut active_drag_element = None;
        let mut tooltip_element = None;
        let tooltip_hits = (!self.draw_was_degraded())
            .then(|| self.reconcile_passive_tooltip_prepaint(cx))
            .flatten();
        let has_overlay_work = self.prompt.is_some()
            || cx.active_drag.is_some()
            || !self.next_frame.tooltip_requests.is_empty();
        if has_overlay_work && self.draw_budget_exhausted() {
            self.degrade_current_draw();
        } else if let Some(prompt) = self.prompt.take() {
            let mut element = prompt.view.any_view().into_any_element();
            let content = content_mask.map_or(
                Bounds::new(Point::default(), root_size), |mask| mask.bounds
            );
            self.with_content_mask(content_mask, |window| {
                element.prepaint_as_root(content.origin, content.size.into(), window, cx)
            });
            prompt_element = Some(element);
            self.prompt = Some(prompt);
        } else if let Some(active_drag) = cx.active_drag.take() {
            let mut element = active_drag.view.clone().into_any_element();
            let offset = self.mouse_position() - active_drag.cursor_offset;
            self.with_content_mask(content_mask, |window| {
                element.prepaint_as_root(offset, AvailableSpace::min_size(), window, cx)
            });
            active_drag_element = Some(element);
            cx.active_drag = Some(active_drag);
        } else {
            tooltip_element = self.with_content_mask(content_mask, |window| {
                window.prepaint_tooltip(tooltip_hits, cx)
            });
        }

        let overlay_prepaint_elapsed = overlay_prepaint_started_at.elapsed();
        let hit_test_started_at = Instant::now();
        self.mouse_hit_test = self.pointer_hit_test(&self.next_frame, self.mouse_position);
        let hit_test_elapsed = hit_test_started_at.elapsed();
        let prepaint_time = prepaint_started_at.elapsed();
        self.last_generation_stats.prepaint_breakdown = state::PrepaintWorkBreakdown {
            root: root_prepaint_elapsed,
            root_layout: root_layout_elapsed,
            deferred: deferred_prepaint_elapsed,
            overlay: overlay_prepaint_elapsed,
            hit_test: hit_test_elapsed,
        };
        // Detailed Trace is opt-in. No per-element scans, allocations or
        // synchronous logging are added to the normal 1ms hot path.
        // Match the actual event target when testing the Trace filter.
        // The module's own log level can be lower even when
        // gpui::diagnostics=trace is explicitly enabled, which previously
        // suppressed every per-frame Prepaint sample.
        if log::log_enabled!(target: "gpui::diagnostics", log::Level::Trace) {
            log::trace!(
                target: "gpui::diagnostics",
                "gpui prepaint work window={} root_us={} root_layout_us={} root_non_layout_us={} deferred_us={} overlay_us={} hit_test_us={} other_us={} total_us={}",
                self.handle.window_id().as_u64(),
                root_prepaint_elapsed.as_micros(),
                root_layout_elapsed.as_micros(),
                root_prepaint_elapsed.saturating_sub(root_layout_elapsed).as_micros(),
                deferred_prepaint_elapsed.as_micros(),
                overlay_prepaint_elapsed.as_micros(),
                hit_test_elapsed.as_micros(),
                self.last_generation_stats
                    .prepaint_breakdown
                    .other(prepaint_time)
                    .as_micros(),
                prepaint_time.as_micros(),
            );
        }

        let paint_started_at = Instant::now();
        self.last_generation_stats
            .deadline_remaining_at_paint_start_us = deadline_remaining_micros(self.draw_deadline);
        self.invalidator.set_phase(DrawPhase::Paint);
        self.with_critical_draw(|window| root_element.paint(window, cx));

        #[cfg(any(feature = "inspector", debug_assertions))]
        if inspector_element.is_some() && self.draw_budget_exhausted() {
            self.degrade_current_draw();
        } else {
            self.paint_inspector(inspector_element, cx);
        }

        if !sorted_deferred_draws.is_empty() && self.draw_budget_exhausted() {
            self.degrade_current_draw();
        } else {
            self.paint_deferred_draws(&sorted_deferred_draws, cx);
        }

        let has_overlay_element =
            prompt_element.is_some() || active_drag_element.is_some() || tooltip_element.is_some();
        if has_overlay_element && self.draw_budget_exhausted() {
            self.degrade_current_draw();
        } else if let Some(mut prompt_element) = prompt_element {
            self.with_content_mask(content_mask, |window| prompt_element.paint(window, cx));
        } else if let Some(mut drag_element) = active_drag_element {
            self.with_content_mask(content_mask, |window| drag_element.paint(window, cx));
        } else if let Some(mut tooltip_element) = tooltip_element {
            let start = self.next_frame.scene().len();
            self.with_content_mask(content_mask, |window| tooltip_element.paint(window, cx));
            let scene = self.next_frame.scene();
            let bounds = scene.bounds_for_range(start..scene.len());
            self.next_frame.painted_tooltip = self.tooltip_bounds.as_ref()
                .zip(bounds)
                .map(|(tooltip, bounds)| (tooltip.view, bounds));
        }

        #[cfg(any(feature = "inspector", debug_assertions))]
        self.paint_inspector_hitbox(cx);

        self.paint_debug_surface_update_flash(cx);
        self.paint_debug_frame_time_overlay(cx);
        self.last_generation_stats.prepaint_elapsed = prepaint_time;
        self.last_generation_stats.paint_elapsed = paint_started_at.elapsed();
        if super::element_work::enabled() {
            let element_work = super::element_work::take();
            self.last_generation_stats.element_prepaint = format!(
                "elements={} self_total_us={} top={:?} view_render={:?} root_layout={:?}",
                element_work.prepaint_elements,
                element_work
                    .prepaint
                    .iter()
                    .map(|(_, elapsed)| elapsed.as_micros())
                    .sum::<u128>(),
                element_work.prepaint,
                element_work.render,
                element_work.layout,
            );
            self.last_generation_stats.element_paint = format!(
                "elements={} self_total_us={} top={:?} range_replay={:?}",
                element_work.paint_elements,
                element_work
                    .paint
                    .iter()
                    .map(|(_, elapsed)| elapsed.as_micros())
                    .sum::<u128>(),
                element_work.paint,
                element_work.replay,
            );
            // The probe is opt-in, so printing it costs nothing otherwise. It runs
            // on optimized binaries too: a diagnosis has to see the real build,
            // and the numbers are only comparable between probe runs.
            eprintln!(
                "element-work: prepaint={} paint={}",
                self.last_generation_stats.element_prepaint,
                self.last_generation_stats.element_paint,
            );
        } else {
            // Avoid per-frame heap allocations and sorting when the invasive
            // element-level profiler has not been explicitly requested.
            self.last_generation_stats.element_prepaint.clear();
            self.last_generation_stats.element_paint.clear();
        }
        FramePhaseMetrics {
            layout: self
                .layout_engine
                .as_ref()
                .map_or(Duration::ZERO, TaffyLayoutEngine::frame_layout_time),
            prepaint: prepaint_time,
            paint: paint_started_at.elapsed(),
            ..FramePhaseMetrics::default()
        }
    }

    fn prepaint_tooltip(&mut self, mut source_hits: Option<HitTest>, cx: &mut App) -> Option<AnyElement> {
        // Inspect the current frame's source hitboxes, not the bounds retained
        // by the paint that armed the timer. Clipping, scroll, and overlays can
        // remove hover even when no new mouse move is dispatched.
        for tooltip_request_index in (0..self.next_frame.tooltip_requests.len()).rev() {
            if self.draw_budget_exhausted() {
                self.degrade_current_draw();
                break;
            }

            let Some(Some(tooltip_request)) = self
                .next_frame
                .tooltip_requests
                .get(tooltip_request_index)
                .cloned()
            else {
                log::error!("Unexpectedly absent TooltipRequest");
                continue;
            };
            if let Some(trigger) = &tooltip_request.trigger {
                if let Some(ticket) = trigger.passive {
                    if !self.passive_tooltip_prepaint_accepted(ticket) {
                        continue;
                    }
                } else {
                    let source_is_hovered = self.is_window_active()
                        && source_hits
                            .get_or_insert_with(|| {
                                self.pointer_hit_test(&self.next_frame, self.mouse_position)
                            })
                            .hovering_tooltip_source(trigger.hitbox);
                    if !source_is_hovered {
                        (trigger.on_leave)(self);
                        continue;
                    }
                }
            }
            let mut element = tooltip_request.tooltip.view.clone().into_any_element();
            let mouse_position = tooltip_request.tooltip.mouse_position;
            let tooltip_size = element.layout_as_root(AvailableSpace::min_size(), self, cx);

            let tooltip_bounds = self.placed_tooltip_bounds(
                tooltip_request.tooltip.view.entity_id(),
                mouse_position,
                tooltip_size,
                tooltip_request.trigger.as_ref().map(|trigger| trigger.hitbox),
            );

            let is_visible =
                (tooltip_request.tooltip.check_visible_and_update)(tooltip_bounds, self, cx);
            if !is_visible {
                continue;
            }

            self.with_absolute_element_offset(tooltip_bounds.origin, |window| {
                element.prepaint(window, cx)
            });

            self.tooltip_bounds = Some(TooltipBounds {
                id: tooltip_request.id,
                view: tooltip_request.tooltip.view.entity_id(),
                bounds: tooltip_bounds,
            });
            return Some(element);
        }
        None
    }
}

#[cfg(test)]
mod fragment_count_damage_tests {
    use super::*;

    fn append_quad(scene: &mut crate::scene::Painter, x: f32, width: f32) -> RetainedSceneSegment {
        let bounds = Bounds::new(
            point(ScaledPixels(x), ScaledPixels(0.0)),
            size(ScaledPixels(width), ScaledPixels(10.0)),
        );
        let start = scene.len();
        scene.insert_primitive(Quad {
            bounds,
            content_mask: crate::ContentMask::new(bounds),
            ..Quad::default()
        });
        RetainedSceneSegment::from_scene(EntityId::from(1_u64), bounds, scene, start..scene.len()).unwrap()
    }

    #[test]
    fn inserting_popup_fragment_preserves_large_static_background() {
        let mut previous = crate::scene::Painter::default();
        let old_background = append_quad(&mut previous, 0.0, 900.0);
        let old_control = append_quad(&mut previous, 700.0, 20.0);

        let mut current = crate::scene::Painter::default();
        let new_background = append_quad(&mut current, 0.0, 900.0);
        let popup = append_quad(&mut current, 150.0, 90.0);
        let new_control = append_quad(&mut current, 700.0, 20.0);

        let mut damage = Vec::new();
        for_each_changed_fragment_count_bounds(
            &previous,
            &[&old_background, &old_control],
            &current,
            &[&new_background, &popup, &new_control],
            |bounds| damage.push(bounds),
        );
        assert!(damage.contains(&popup.bounds));
        assert!(!damage.contains(&old_background.bounds));
        assert!(!damage.contains(&new_background.bounds));
    }

    #[test]
    fn removing_popup_fragment_preserves_large_static_background() {
        let mut previous = crate::scene::Painter::default();
        let old_background = append_quad(&mut previous, 0.0, 900.0);
        let popup = append_quad(&mut previous, 150.0, 90.0);
        let old_control = append_quad(&mut previous, 700.0, 20.0);

        let mut current = crate::scene::Painter::default();
        let new_background = append_quad(&mut current, 0.0, 900.0);
        let new_control = append_quad(&mut current, 700.0, 20.0);

        let mut damage = Vec::new();
        for_each_changed_fragment_count_bounds(
            &previous,
            &[&old_background, &popup, &old_control],
            &current,
            &[&new_background, &new_control],
            |bounds| damage.push(bounds),
        );
        assert!(damage.contains(&popup.bounds));
        assert!(!damage.contains(&old_background.bounds));
        assert!(!damage.contains(&new_background.bounds));
    }
}

#[cfg(test)]
mod degraded_recovery_damage_tests {
    use super::*;

    #[test]
    fn partitioned_retained_scene_recovery_can_damage_only_changed_operations() {
        let viewport = Bounds::new(
            crate::point(ScaledPixels(0.), ScaledPixels(0.)),
            crate::size(ScaledPixels(900.), ScaledPixels(600.)),
        );
        let build = |x| {
            let mut scene = crate::scene::Painter::default();
            // These are independent static visual fragments. No single
            // retained fragment need cover the entire painter stream.
            for (left, top) in [(30., 20.), (x, 160.)] {
                scene.insert_primitive(Quad {
                    bounds: Bounds::new(
                        crate::point(ScaledPixels(left), ScaledPixels(top)),
                        crate::size(ScaledPixels(40.), ScaledPixels(26.)),
                    ),
                    content_mask: crate::ContentMask::new(viewport),
                    ..Default::default()
                });
            }
            scene.finish();
            scene
        };
        let old = build(220.);
        let updated = build(246.);
        let mut dirty = DirtyRegion::empty();
        assert!(crate::paint::for_each_changed_bounds(
            &updated,
            0..updated.len(),
            &old,
            0..old.len(),
            |bounds| dirty.push(bounds),
        ));
        assert!(!dirty.is_full());
        assert!(dirty.rect_count() >= 1);
        assert!(dirty.area() < (900. * 600.) as f32);
    }
}
