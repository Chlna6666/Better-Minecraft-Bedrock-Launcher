use crate::RendererBackend;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::animation::metrics_snapshot;
use super::store::shared_metrics;
use super::{AllocatorBucketMetricsSnapshot, PerformanceMetricsSnapshot};

/// Returns a point-in-time snapshot of GPUI performance metrics.
pub fn snapshot() -> PerformanceMetricsSnapshot {
    super::layout::publish_layout_work();
    let memory = crate::diagnostics::memory_profile_totals();
    let gpu_bytes = if memory.windows > 0 {
        memory.gpu_bytes
    } else {
        shared_metrics().gpu_retained_bytes.load(Ordering::Relaxed)
    };
    let atlas_bytes = if memory.windows > 0 {
        memory
            .mono_bytes
            .saturating_add(memory.color_bytes)
            .saturating_add(memory.subpixel_bytes)
    } else {
        shared_metrics()
            .atlas_retained_bytes
            .load(Ordering::Relaxed)
    };
    let renderer_backend = shared_metrics()
        .renderer_backend
        .lock()
        .map_or(RendererBackend::Auto, |backend| *backend);
    let gpu_adapter_name = shared_metrics()
        .gpu_adapter_name
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let gpu_adapter_type = shared_metrics()
        .gpu_adapter_type
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let (image_cache_items, image_cache_bytes) = shared_metrics()
        .image_caches
        .lock()
        .map(|image_caches| {
            image_caches.values().copied().fold(
                (0usize, 0usize),
                |(total_items, total_bytes), (items, bytes)| {
                    (
                        total_items.saturating_add(items),
                        total_bytes.saturating_add(bytes),
                    )
                },
            )
        })
        .unwrap_or_default();
    let last_draw_micros = shared_metrics().last_draw_micros.load(Ordering::Relaxed);
    let gpu_submission_wait_micros = shared_metrics()
        .gpu_submission_wait_micros
        .load(Ordering::Relaxed);
    let gpu_submission_wait_total_micros = shared_metrics()
        .gpu_submission_wait_total_micros
        .load(Ordering::Relaxed);
    let gpu_submission_wait_max_micros = shared_metrics()
        .gpu_submission_wait_max_micros
        .load(Ordering::Relaxed);
    let surface_resize_wait_micros = shared_metrics()
        .surface_resize_wait_micros
        .load(Ordering::Relaxed);
    let surface_resize_swapchain_micros = shared_metrics()
        .surface_resize_swapchain_micros
        .load(Ordering::Relaxed);
    let surface_resize_resources_micros = shared_metrics()
        .surface_resize_resources_micros
        .load(Ordering::Relaxed);
    let surface_resize_total_micros = shared_metrics()
        .surface_resize_total_micros
        .load(Ordering::Relaxed);
    let surface_resize_max_micros = shared_metrics()
        .surface_resize_max_micros
        .load(Ordering::Relaxed);
    let atlas_upload_micros = shared_metrics().atlas_upload_micros.load(Ordering::Relaxed);
    let scene_pack_micros = shared_metrics().scene_pack_micros.load(Ordering::Relaxed);
    let scene_encode_micros = shared_metrics().scene_encode_micros.load(Ordering::Relaxed);
    let scene_signature_micros = shared_metrics()
        .scene_signature_micros
        .load(Ordering::Relaxed);
    let frame_slot_wait_micros = shared_metrics()
        .frame_slot_wait_micros
        .load(Ordering::Relaxed);
    let buffer_upload_micros = shared_metrics()
        .buffer_upload_micros
        .load(Ordering::Relaxed);
    let image_processing_micros = shared_metrics()
        .image_processing_micros
        .load(Ordering::Relaxed);
    let image_processing_total_micros = shared_metrics()
        .image_processing_total_micros
        .load(Ordering::Relaxed);
    let image_processing_max_micros = shared_metrics()
        .image_processing_max_micros
        .load(Ordering::Relaxed);
    let (
        image_asset_resident_bytes,
        image_asset_retained_count,
        image_asset_largest_resident_bytes,
    ) = shared_metrics()
        .image_asset_retained
        .lock()
        .map(|retained| {
            retained.values().fold(
                (0usize, 0usize, 0usize),
                |(total, count, largest), record| {
                    (
                        total.saturating_add(record.resident_bytes),
                        count.saturating_add(1),
                        largest.max(record.resident_bytes),
                    )
                },
            )
        })
        .unwrap_or_default();
    let recent_image_processings = shared_metrics()
        .recent_image_processings
        .lock()
        .map(|records| records.iter().cloned().collect())
        .unwrap_or_default();
    let first_frame_build_micros = shared_metrics()
        .first_frame_build_micros
        .load(Ordering::Relaxed);
    let first_frame_layout_micros = shared_metrics()
        .first_frame_layout_micros
        .load(Ordering::Relaxed);
    let first_frame_prepaint_micros = shared_metrics()
        .first_frame_prepaint_micros
        .load(Ordering::Relaxed);
    let first_frame_paint_micros = shared_metrics()
        .first_frame_paint_micros
        .load(Ordering::Relaxed);
    let first_frame_scene_finish_micros = shared_metrics()
        .first_frame_scene_finish_micros
        .load(Ordering::Relaxed);
    let first_frame_backend_draw_micros = shared_metrics()
        .first_frame_backend_draw_micros
        .load(Ordering::Relaxed);
    let frame_build_micros = shared_metrics().frame_build_micros.load(Ordering::Relaxed);
    let frame_layout_micros = shared_metrics().frame_layout_micros.load(Ordering::Relaxed);
    let frame_prepaint_micros = shared_metrics()
        .frame_prepaint_micros
        .load(Ordering::Relaxed);
    let frame_paint_micros = shared_metrics().frame_paint_micros.load(Ordering::Relaxed);
    let frame_scene_finish_micros = shared_metrics()
        .frame_scene_finish_micros
        .load(Ordering::Relaxed);
    let frame_backend_draw_micros = shared_metrics()
        .frame_backend_draw_micros
        .load(Ordering::Relaxed);
    let idle_sleep_micros = shared_metrics().idle_sleep_micros.load(Ordering::Relaxed);
    let gpu_surface_format = shared_metrics()
        .gpu_surface_format
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let gpu_surface_alpha_mode = shared_metrics()
        .gpu_surface_alpha_mode
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let gpu_surface_present_mode = shared_metrics()
        .gpu_surface_present_mode
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let window_metrics = super::window::snapshot();
    let dirty_to_present_count = shared_metrics()
        .dirty_to_present_count
        .load(Ordering::Relaxed);
    let dirty_to_present_total_micros = shared_metrics()
        .dirty_to_present_total_micros
        .load(Ordering::Relaxed);
    let dirty_to_present_max_micros = shared_metrics()
        .dirty_to_present_max_micros
        .load(Ordering::Relaxed);
    let present_fps = shared_metrics()
        .last_present_at
        .lock()
        .ok()
        .and_then(|last_present_at| *last_present_at)
        .filter(|last_present_at| {
            Instant::now().saturating_duration_since(*last_present_at) <= Duration::from_secs(1)
        })
        .map(|_| shared_metrics().present_fps_milli.load(Ordering::Relaxed) as f32 / 1000.0)
        .unwrap_or(0.0);

    PerformanceMetricsSnapshot {
        renderer_backend,
        image_cache_items,
        image_cache_bytes,
        atlas_textures: if memory.windows > 0 {
            memory.atlas_pages
        } else {
            shared_metrics().atlas_textures.load(Ordering::Relaxed) as usize
        },
        last_draw_time: (last_draw_micros > 0).then(|| Duration::from_micros(last_draw_micros)),
        present_fps,
        dirty_to_present_average: (dirty_to_present_count > 0)
            .then(|| Duration::from_micros(dirty_to_present_total_micros / dirty_to_present_count)),
        dirty_to_present_max: (dirty_to_present_count > 0)
            .then(|| Duration::from_micros(dirty_to_present_max_micros)),
        dirty_to_present_count: dirty_to_present_count as usize,
        atlas_upload_bytes: shared_metrics().atlas_upload_bytes.load(Ordering::Relaxed) as usize,
        total_atlas_upload_bytes: shared_metrics().total_atlas_upload_bytes.load(Ordering::Relaxed),
        atlas_upload_tiles: shared_metrics().atlas_upload_tiles.load(Ordering::Relaxed) as usize,
        prepared_command_count: shared_metrics()
            .prepared_command_count
            .load(Ordering::Relaxed) as usize,
        gpu_surface_format: gpu_surface_format,
        gpu_surface_alpha_mode: gpu_surface_alpha_mode,
        gpu_surface_present_mode: gpu_surface_present_mode,
        upload_bytes: shared_metrics().upload_bytes.load(Ordering::Relaxed) as usize,
        encoded_scene_primitives: shared_metrics()
            .encoded_scene_primitives
            .load(Ordering::Relaxed) as usize,
        encoded_scene_batches: shared_metrics()
            .encoded_scene_batches
            .load(Ordering::Relaxed) as usize,
        encoded_quads: shared_metrics().encoded_quads.load(Ordering::Relaxed) as usize,
        quad_upload_bytes: shared_metrics().quad_upload_bytes.load(Ordering::Relaxed) as usize,
        shadow_upload_bytes: shared_metrics().shadow_upload_bytes.load(Ordering::Relaxed) as usize,
        path_upload_bytes: shared_metrics().path_upload_bytes.load(Ordering::Relaxed) as usize,
        mono_sprite_upload_bytes: shared_metrics()
            .mono_sprite_upload_bytes
            .load(Ordering::Relaxed) as usize,
        poly_sprite_upload_bytes: shared_metrics()
            .poly_sprite_upload_bytes
            .load(Ordering::Relaxed) as usize,
        underline_upload_bytes: shared_metrics()
            .underline_upload_bytes
            .load(Ordering::Relaxed) as usize,
        backdrop_blur_upload_bytes: shared_metrics()
            .backdrop_blur_upload_bytes
            .load(Ordering::Relaxed) as usize,
        animation_upload_bytes: shared_metrics()
            .animation_upload_bytes
            .load(Ordering::Relaxed) as usize,
        mask_pass_count: shared_metrics().mask_pass_count.load(Ordering::Relaxed) as usize,
        main_pass_count: shared_metrics().main_pass_count.load(Ordering::Relaxed) as usize,
        composite_pass_count: shared_metrics()
            .composite_pass_count
            .load(Ordering::Relaxed) as usize,
        gpu_surface_reconfigure_count: shared_metrics()
            .gpu_surface_reconfigure_count
            .load(Ordering::Relaxed) as usize,
        gpu_surface_error_count: shared_metrics()
            .gpu_surface_error_count
            .load(Ordering::Relaxed) as usize,
        retained_present_count: shared_metrics()
            .retained_present_count
            .load(Ordering::Relaxed) as usize,
        direct_present_count: shared_metrics()
            .direct_present_count
            .load(Ordering::Relaxed) as usize,
        presentation_animation_distinct_sample_count: shared_metrics()
            .presentation_animation_distinct_sample_count
            .load(Ordering::Relaxed) as usize,
        backdrop_blur_frame_count: shared_metrics()
            .backdrop_blur_frame_count
            .load(Ordering::Relaxed) as usize,
        retained_copy_pixels: shared_metrics()
            .retained_copy_pixels
            .load(Ordering::Relaxed) as usize,
        retained_copy_estimated_bytes: shared_metrics()
            .retained_copy_estimated_bytes
            .load(Ordering::Relaxed) as usize,
        backdrop_blur_source_pixels: shared_metrics()
            .backdrop_blur_source_pixels
            .load(Ordering::Relaxed) as usize,
        backdrop_blur_target_pixels: shared_metrics()
            .backdrop_blur_target_pixels
            .load(Ordering::Relaxed) as usize,
        backdrop_blur_level_pixels: std::array::from_fn(|index| {
            shared_metrics().backdrop_blur_level_pixels[index].load(Ordering::Relaxed) as usize
        }),
        backdrop_blur_primitives: shared_metrics()
            .backdrop_blur_primitives
            .load(Ordering::Relaxed) as usize,
        gpu_submission_wait_time: (gpu_submission_wait_micros > 0)
            .then(|| Duration::from_micros(gpu_submission_wait_micros)),
        gpu_submission_wait_count: shared_metrics()
            .gpu_submission_wait_count
            .load(Ordering::Relaxed) as usize,
        gpu_submission_wait_total_time: (gpu_submission_wait_total_micros > 0)
            .then(|| Duration::from_micros(gpu_submission_wait_total_micros)),
        gpu_submission_wait_max_time: (gpu_submission_wait_max_micros > 0)
            .then(|| Duration::from_micros(gpu_submission_wait_max_micros)),
        gpu_submission_slow_wait_count: shared_metrics()
            .gpu_submission_slow_wait_count
            .load(Ordering::Relaxed) as usize,
        surface_resize_wait_time: (surface_resize_wait_micros > 0)
            .then(|| Duration::from_micros(surface_resize_wait_micros)),
        surface_resize_swapchain_time: (surface_resize_swapchain_micros > 0)
            .then(|| Duration::from_micros(surface_resize_swapchain_micros)),
        surface_resize_resources_time: (surface_resize_resources_micros > 0)
            .then(|| Duration::from_micros(surface_resize_resources_micros)),
        surface_resize_total_time: (surface_resize_total_micros > 0)
            .then(|| Duration::from_micros(surface_resize_total_micros)),
        surface_resize_count: shared_metrics()
            .surface_resize_count
            .load(Ordering::Relaxed) as usize,
        surface_resize_max_time: (surface_resize_max_micros > 0)
            .then(|| Duration::from_micros(surface_resize_max_micros)),
        scene_pack_time: (scene_pack_micros > 0).then(|| Duration::from_micros(scene_pack_micros)),
        scene_encode_time: (scene_encode_micros > 0)
            .then(|| Duration::from_micros(scene_encode_micros)),
        scene_signature_time: (scene_signature_micros > 0)
            .then(|| Duration::from_micros(scene_signature_micros)),
        scene_hashed_bytes: shared_metrics().scene_hashed_bytes.load(Ordering::Relaxed) as usize,
        retained_chunk_hits: shared_metrics().retained_chunk_hits.load(Ordering::Relaxed) as usize,
        retained_chunk_misses: shared_metrics()
            .retained_chunk_misses
            .load(Ordering::Relaxed) as usize,
        retained_chunk_reused_bytes: shared_metrics()
            .retained_chunk_reused_bytes
            .load(Ordering::Relaxed) as usize,
        retained_upload_key_hit: shared_metrics()
            .retained_upload_key_hit
            .load(Ordering::Relaxed)
            != 0,
        static_stream_hits: shared_metrics().static_stream_hits.load(Ordering::Relaxed) as usize,
        static_stream_misses: shared_metrics()
            .static_stream_misses
            .load(Ordering::Relaxed) as usize,
        frame_slot_wait_time: (frame_slot_wait_micros > 0)
            .then(|| Duration::from_micros(frame_slot_wait_micros)),
        buffer_upload_time: (buffer_upload_micros > 0)
            .then(|| Duration::from_micros(buffer_upload_micros)),
        buffer_upload_batches: shared_metrics()
            .buffer_upload_batches
            .load(Ordering::Relaxed) as usize,
        buffer_upload_requested_writes: shared_metrics()
            .buffer_upload_requested_writes
            .load(Ordering::Relaxed) as usize,
        buffer_upload_requested_bytes: shared_metrics()
            .buffer_upload_requested_bytes
            .load(Ordering::Relaxed) as usize,
        buffer_upload_writes: shared_metrics()
            .buffer_upload_writes
            .load(Ordering::Relaxed) as usize,
        buffer_upload_bytes: shared_metrics().buffer_upload_bytes.load(Ordering::Relaxed) as usize,
        buffer_upload_backend_calls: shared_metrics()
            .buffer_upload_backend_calls
            .load(Ordering::Relaxed) as usize,
        buffer_upload_backend_bytes: shared_metrics()
            .buffer_upload_backend_bytes
            .load(Ordering::Relaxed) as usize,
        atlas_upload_time: (atlas_upload_micros > 0)
            .then(|| Duration::from_micros(atlas_upload_micros)),
        last_image_processing_compressed_bytes: shared_metrics()
            .image_processing_compressed_bytes
            .load(Ordering::Relaxed) as usize,
        last_image_processing_output_bytes: shared_metrics()
            .image_processing_output_bytes
            .load(Ordering::Relaxed) as usize,
        last_image_processing_frames: shared_metrics()
            .image_processing_frames
            .load(Ordering::Relaxed) as usize,
        last_image_processing_time: (image_processing_micros > 0)
            .then(|| Duration::from_micros(image_processing_micros)),
        image_processing_count: shared_metrics()
            .image_processing_count
            .load(Ordering::Relaxed) as usize,
        image_processing_compressed_bytes: shared_metrics()
            .image_processing_total_compressed_bytes
            .load(Ordering::Relaxed) as usize,
        image_processing_output_bytes: shared_metrics()
            .image_processing_total_decoded_bytes
            .load(Ordering::Relaxed) as usize,
        image_processing_frames: shared_metrics()
            .image_processing_total_frames
            .load(Ordering::Relaxed) as usize,
        image_processing_total_time: (image_processing_total_micros > 0)
            .then(|| Duration::from_micros(image_processing_total_micros)),
        image_processing_max_time: (image_processing_max_micros > 0)
            .then(|| Duration::from_micros(image_processing_max_micros)),
        image_processing_slow_count: shared_metrics()
            .image_processing_slow_count
            .load(Ordering::Relaxed) as usize,
        animation: metrics_snapshot(),
        image_asset_resident_bytes,
        image_asset_retained_count,
        image_asset_largest_resident_bytes,
        image_asset_cache_entries: image_cache_items.saturating_add(image_asset_retained_count),
        image_asset_compressed_bytes: 0,
        image_asset_total_resident_bytes: image_cache_bytes
            .saturating_add(image_asset_resident_bytes),
        render_image_cpu_bytes: image_cache_bytes,
        render_image_gpu_texture_bytes: if memory.windows > 0 {
            memory.color_bytes as usize
        } else {
            atlas_bytes as usize
        },
        icon_cache_entries: 0,
        icon_cache_resident_bytes: 0,
        atlas_monochrome_bytes: memory.mono_bytes as usize,
        atlas_polychrome_bytes: if memory.windows > 0 {
            memory.color_bytes as usize
        } else {
            atlas_bytes as usize
        },
        atlas_live_keys: memory.live_keys,
        atlas_unused_bytes: if memory.windows > 0 {
            atlas_bytes.saturating_sub(memory.tile_bytes) as usize
        } else {
            0
        },
        gpu_surface_texture_bytes: if memory.windows > 0 {
            memory.target_bytes as usize
        } else {
            gpu_bytes.saturating_sub(atlas_bytes) as usize
        },
        gpu_estimated_total_retained_bytes: gpu_bytes as usize,
        recent_image_processings,
        first_frame_build_time: (first_frame_build_micros > 0)
            .then(|| Duration::from_micros(first_frame_build_micros)),
        first_frame_layout_time: (first_frame_layout_micros > 0)
            .then(|| Duration::from_micros(first_frame_layout_micros)),
        first_frame_prepaint_time: (first_frame_prepaint_micros > 0)
            .then(|| Duration::from_micros(first_frame_prepaint_micros)),
        first_frame_paint_time: (first_frame_paint_micros > 0)
            .then(|| Duration::from_micros(first_frame_paint_micros)),
        first_frame_scene_finish_time: (first_frame_scene_finish_micros > 0)
            .then(|| Duration::from_micros(first_frame_scene_finish_micros)),
        first_frame_backend_draw_time: (first_frame_backend_draw_micros > 0)
            .then(|| Duration::from_micros(first_frame_backend_draw_micros)),
        frame_build_time: (frame_build_micros > 0)
            .then(|| Duration::from_micros(frame_build_micros)),
        frame_layout_time: (frame_layout_micros > 0)
            .then(|| Duration::from_micros(frame_layout_micros)),
        frame_prepaint_time: (frame_prepaint_micros > 0)
            .then(|| Duration::from_micros(frame_prepaint_micros)),
        frame_paint_time: (frame_paint_micros > 0)
            .then(|| Duration::from_micros(frame_paint_micros)),
        frame_scene_finish_time: (frame_scene_finish_micros > 0)
            .then(|| Duration::from_micros(frame_scene_finish_micros)),
        frame_backend_draw_time: (frame_backend_draw_micros > 0)
            .then(|| Duration::from_micros(frame_backend_draw_micros)),
        layout_nodes: shared_metrics().layout_nodes.load(Ordering::Relaxed) as usize,
        element_count: shared_metrics().layout_nodes.load(Ordering::Relaxed) as usize,
        measured_layout_nodes: shared_metrics()
            .measured_layout_nodes
            .load(Ordering::Relaxed) as usize,
        layout_roots: shared_metrics().layout_roots.load(Ordering::Relaxed) as usize,
        layout_bounds_cache_hits: shared_metrics()
            .layout_bounds_cache_hits
            .load(Ordering::Relaxed) as usize,
        layout_bounds_cache_misses: shared_metrics()
            .layout_bounds_cache_misses
            .load(Ordering::Relaxed) as usize,
        scene_primitives: shared_metrics().scene_primitives.load(Ordering::Relaxed) as usize,
        scene_batches: shared_metrics().scene_batches.load(Ordering::Relaxed) as usize,
        scene_segments: shared_metrics().scene_segments.load(Ordering::Relaxed) as usize,
        scene_replayed_primitives: shared_metrics()
            .scene_replayed_primitives
            .load(Ordering::Relaxed) as usize,
        scene_segment_rebuild_count: shared_metrics()
            .scene_segment_rebuild_count
            .load(Ordering::Relaxed) as usize,
        scene_segment_reuse_count: shared_metrics()
            .scene_segment_reuse_count
            .load(Ordering::Relaxed) as usize,
        dirty_transform_count: shared_metrics()
            .dirty_transform_count
            .load(Ordering::Relaxed) as usize,
        retained_frame_skips: shared_metrics()
            .retained_frame_skips
            .load(Ordering::Relaxed) as usize,
        skipped_pointer_frame_count: shared_metrics()
            .skipped_pointer_frame_count
            .load(Ordering::Relaxed) as usize,
        dirty_rect_count: shared_metrics().dirty_rect_count.load(Ordering::Relaxed) as usize,
        dirty_rect_area: shared_metrics().dirty_rect_area.load(Ordering::Relaxed) as usize,
        partial_redraw_count: shared_metrics()
            .partial_redraw_count
            .load(Ordering::Relaxed) as usize,
        full_redraw_fallback_count: shared_metrics()
            .full_redraw_fallback_count
            .load(Ordering::Relaxed) as usize,
        gpu_retained_bytes: gpu_bytes as usize,
        atlas_retained_bytes: atlas_bytes as usize,
        has_retained_frame_target: shared_metrics()
            .has_retained_frame_target
            .load(Ordering::Relaxed)
            != 0,
        has_path_textures: shared_metrics().has_path_textures.load(Ordering::Relaxed) != 0,
        has_backdrop_texture: shared_metrics()
            .has_backdrop_texture
            .load(Ordering::Relaxed)
            != 0,
        has_depth_texture: shared_metrics().has_depth_texture.load(Ordering::Relaxed) != 0,
        backdrop_blur_target_groups: shared_metrics()
            .backdrop_blur_target_groups
            .load(Ordering::Relaxed) as usize,
        gpu_adapter_name,
        gpu_adapter_type,
        coalesced_refresh_count: shared_metrics()
            .coalesced_refresh_count
            .load(Ordering::Relaxed) as usize,
        coalesced_refresh_effect_count: shared_metrics()
            .coalesced_refresh_effect_count
            .load(Ordering::Relaxed) as usize,
        inactive_present_skip_count: shared_metrics()
            .inactive_present_skip_count
            .load(Ordering::Relaxed) as usize,
        layout_cache_hits: shared_metrics().layout_cache_hits.load(Ordering::Relaxed) as usize,
        layout_cache_misses: shared_metrics().layout_cache_misses.load(Ordering::Relaxed) as usize,
        layout_cache_reused_roots: shared_metrics()
            .layout_cache_reused_roots
            .load(Ordering::Relaxed) as usize,
        text_layout_hits: shared_metrics().text_layout_hits.load(Ordering::Relaxed) as usize,
        text_layout_reuses: shared_metrics().text_layout_reuses.load(Ordering::Relaxed) as usize,
        text_layout_misses: shared_metrics().text_layout_misses.load(Ordering::Relaxed) as usize,
        style_refine_count: shared_metrics().style_refine_count.load(Ordering::Relaxed) as usize,
        layout_conversion_count: shared_metrics()
            .layout_conversion_count
            .load(Ordering::Relaxed) as usize,
        arena_chunk_expansion_count: shared_metrics()
            .arena_chunk_expansion_count
            .load(Ordering::Relaxed) as usize,
        image_cache_evictions: shared_metrics()
            .image_cache_evictions
            .load(Ordering::Relaxed) as usize,
        image_drop_count: shared_metrics().image_drop_count.load(Ordering::Relaxed) as usize,
        atlas_remove_count: shared_metrics().atlas_remove_count.load(Ordering::Relaxed) as usize,
        pod_upload_bytes: shared_metrics().pod_upload_bytes.load(Ordering::Relaxed) as usize,
        scheduler_wakeups: shared_metrics().scheduler_wakeups.load(Ordering::Relaxed) as usize,
        foreground_task_budget_exhaustions: shared_metrics()
            .foreground_task_budget_exhaustions
            .load(Ordering::Relaxed) as usize,
        idle_sleep_time: (idle_sleep_micros > 0).then(|| Duration::from_micros(idle_sleep_micros)),
        frame_request_count: shared_metrics().frame_request_count.load(Ordering::Relaxed) as usize,
        draw_count: shared_metrics().draw_count.load(Ordering::Relaxed) as usize,
        present_count: shared_metrics().present_count.load(Ordering::Relaxed) as usize,
        skip_count: shared_metrics().skip_count.load(Ordering::Relaxed) as usize,
        bind_group_creations: shared_metrics()
            .bind_group_creations
            .load(Ordering::Relaxed) as usize,
        bind_group_cache_hits: shared_metrics()
            .bind_group_cache_hits
            .load(Ordering::Relaxed) as usize,
        bind_group_cache_misses: shared_metrics()
            .bind_group_cache_misses
            .load(Ordering::Relaxed) as usize,
        upload_arena_uniform_capacity: shared_metrics()
            .upload_arena_uniform_capacity
            .load(Ordering::Relaxed) as usize,
        upload_arena_storage_capacity: shared_metrics()
            .upload_arena_storage_capacity
            .load(Ordering::Relaxed) as usize,
        upload_arena_uniform_used: shared_metrics()
            .upload_arena_uniform_used
            .load(Ordering::Relaxed) as usize,
        upload_arena_storage_used: shared_metrics()
            .upload_arena_storage_used
            .load(Ordering::Relaxed) as usize,
        gpu_cache_hits: shared_metrics().gpu_cache_hits.load(Ordering::Relaxed) as usize,
        gpu_cache_misses: shared_metrics().gpu_cache_misses.load(Ordering::Relaxed) as usize,
        scene_retained_capacity: shared_metrics()
            .scene_retained_capacity
            .load(Ordering::Relaxed) as usize,
        frame_retained_capacity: shared_metrics()
            .frame_retained_capacity
            .load(Ordering::Relaxed) as usize,
        allocator_allocated_bytes: shared_metrics()
            .allocator_allocated_bytes
            .load(Ordering::Relaxed) as usize,
        allocator_reserved_bytes: shared_metrics()
            .allocator_reserved_bytes
            .load(Ordering::Relaxed) as usize,
        allocator_block_count: shared_metrics()
            .allocator_block_count
            .load(Ordering::Relaxed) as usize,
        allocator_allocation_count: shared_metrics()
            .allocator_allocation_count
            .load(Ordering::Relaxed) as usize,
        allocator_gpu_only: AllocatorBucketMetricsSnapshot {
            allocated_bytes: shared_metrics()
                .allocator_gpu_only_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            reserved_bytes: shared_metrics()
                .allocator_gpu_only_reserved_bytes
                .load(Ordering::Relaxed) as usize,
            block_count: shared_metrics()
                .allocator_gpu_only_block_count
                .load(Ordering::Relaxed) as usize,
            committed_allocated_bytes: shared_metrics()
                .allocator_gpu_only_committed_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            committed_allocation_count: shared_metrics()
                .allocator_gpu_only_committed_allocation_count
                .load(Ordering::Relaxed) as usize,
        },
        allocator_cpu_to_gpu: AllocatorBucketMetricsSnapshot {
            allocated_bytes: shared_metrics()
                .allocator_cpu_to_gpu_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            reserved_bytes: shared_metrics()
                .allocator_cpu_to_gpu_reserved_bytes
                .load(Ordering::Relaxed) as usize,
            block_count: shared_metrics()
                .allocator_cpu_to_gpu_block_count
                .load(Ordering::Relaxed) as usize,
            committed_allocated_bytes: shared_metrics()
                .allocator_cpu_to_gpu_committed_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            committed_allocation_count: shared_metrics()
                .allocator_cpu_to_gpu_committed_allocation_count
                .load(Ordering::Relaxed) as usize,
        },
        allocator_gpu_to_cpu: AllocatorBucketMetricsSnapshot {
            allocated_bytes: shared_metrics()
                .allocator_gpu_to_cpu_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            reserved_bytes: shared_metrics()
                .allocator_gpu_to_cpu_reserved_bytes
                .load(Ordering::Relaxed) as usize,
            block_count: shared_metrics()
                .allocator_gpu_to_cpu_block_count
                .load(Ordering::Relaxed) as usize,
            committed_allocated_bytes: shared_metrics()
                .allocator_gpu_to_cpu_committed_allocated_bytes
                .load(Ordering::Relaxed) as usize,
            committed_allocation_count: shared_metrics()
                .allocator_gpu_to_cpu_committed_allocation_count
                .load(Ordering::Relaxed) as usize,
        },
        hal_buffer_memory_bytes: shared_metrics()
            .hal_buffer_memory_bytes
            .load(Ordering::Relaxed) as usize,
        hal_texture_memory_bytes: shared_metrics()
            .hal_texture_memory_bytes
            .load(Ordering::Relaxed) as usize,
        hal_acceleration_structure_memory_bytes: shared_metrics()
            .hal_acceleration_structure_memory_bytes
            .load(Ordering::Relaxed) as usize,
        hal_memory_allocation_count: shared_metrics()
            .hal_memory_allocation_count
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_live_bytes: shared_metrics()
            .core_staging_buffer_live_bytes
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_peak_live_bytes: shared_metrics()
            .core_staging_buffer_peak_live_bytes
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_created_bytes: shared_metrics()
            .core_staging_buffer_created_bytes
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_pending_bytes: shared_metrics()
            .core_staging_buffer_pending_bytes
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_peak_pending_bytes: shared_metrics()
            .core_staging_buffer_peak_pending_bytes
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_live_count: shared_metrics()
            .core_staging_buffer_live_count
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_peak_live_count: shared_metrics()
            .core_staging_buffer_peak_live_count
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_pending_count: shared_metrics()
            .core_staging_buffer_pending_count
            .load(Ordering::Relaxed) as usize,
        core_staging_buffer_peak_pending_count: shared_metrics()
            .core_staging_buffer_peak_pending_count
            .load(Ordering::Relaxed) as usize,
        window_metrics,
    }
}
