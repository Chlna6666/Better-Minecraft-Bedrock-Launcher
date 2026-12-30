use super::animation::record_animation_worker_pool_wake;
use super::*;
use std::{
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

static PERFORMANCE_METRICS_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn lock_performance_metrics() -> MutexGuard<'static, ()> {
    PERFORMANCE_METRICS_TEST_LOCK
        .lock()
        .expect("performance metrics test lock should not be poisoned")
}

#[test]
fn records_aggregate_image_processing_metrics() {
    let _lock = lock_performance_metrics();
    let before = snapshot();

    record_image_metrics(
        10,
        20,
        1,
        Duration::from_millis(2),
        Duration::from_millis(1),
    );
    record_image_metrics(
        30,
        40,
        2,
        Duration::from_millis(3),
        Duration::from_millis(10),
    );

    let snapshot = snapshot();
    assert!(snapshot.image_processing_count >= before.image_processing_count + 2);
    assert!(
        snapshot.image_processing_compressed_bytes >= before.image_processing_compressed_bytes + 40
    );
    assert!(snapshot.image_processing_output_bytes >= before.image_processing_output_bytes + 60);
    assert!(snapshot.image_processing_frames >= before.image_processing_frames + 3);
    assert!(
        snapshot
            .image_processing_total_time
            .zip(before.image_processing_total_time)
            .map_or(true, |(after, before)| after
                >= before + Duration::from_millis(5))
    );
    assert!(
        snapshot
            .image_processing_max_time
            .is_some_and(|duration| duration >= Duration::from_millis(3))
    );
    assert!(snapshot.image_processing_slow_count > before.image_processing_slow_count);
}

#[test]
fn records_animation_stream_metrics() {
    let _lock = lock_performance_metrics();
    let before = snapshot().animation;

    record_animation_loop_restart(Duration::from_micros(7), true);
    record_animation_loop_restart(Duration::from_micros(11), false);
    record_animation_queue_backpressure();
    record_animation_stale_frame_count(3);
    record_animation_worker_pool_wake();

    let animation = snapshot().animation;
    assert!(animation.loop_restarts >= before.loop_restarts + 2);
    assert!(animation.loop_restart_failures > before.loop_restart_failures);
    assert!(
        animation
            .loop_restart_total_time
            .zip(before.loop_restart_total_time)
            .map_or(true, |(after, before)| after
                >= before + Duration::from_micros(18))
    );
    assert!(
        animation
            .loop_restart_max_time
            .is_some_and(|duration| duration >= Duration::from_micros(11))
    );
    assert!(animation.queue_backpressure_count > before.queue_backpressure_count);
    assert!(animation.stale_frame_count >= before.stale_frame_count + 3);
    assert!(animation.worker_pool_wake_count > before.worker_pool_wake_count);
}

#[test]
fn records_retained_image_asset_metrics() {
    let _lock = lock_performance_metrics();
    let key = 0xA55E7;
    drop_image_asset_retained(key);

    record_image_asset_retained(
        key,
        ImageRenderRecord {
            source: "images/background.webp".to_string(),
            original_width: 3840,
            original_height: 2160,
            target_width: 960,
            target_height: 540,
            resident_bytes: 2_073_600,
            render_path: "webp_scaled".to_string(),
        },
    );

    let snapshot = snapshot();
    assert!(snapshot.image_asset_retained_count >= 1);
    assert!(snapshot.image_asset_resident_bytes >= 2_073_600);
    assert!(snapshot.image_asset_largest_resident_bytes >= 2_073_600);
    assert!(
        snapshot.recent_image_processings.iter().any(|record| {
            record.source == "images/background.webp" && record.target_width == 960
        })
    );

    drop_image_asset_retained(key);
}

#[test]
fn records_extended_gpu_metrics() {
    let _lock = lock_performance_metrics();
    reset_frame_upload_metrics();
    let before = snapshot();
    record_scene_pack_time(Duration::from_micros(11));
    record_nova_scene_prepare_metrics(
        Duration::from_micros(7),
        Duration::from_micros(3),
        4096,
        4,
        2,
        2048,
        false,
        9,
        3,
    );
    record_frame_slot_wait(Duration::from_micros(13));
    record_nova_buffer_upload_time(Duration::from_micros(17));
    record_atlas_upload_metrics(64, 1, Duration::from_micros(2));
    record_nova_buffer_upload_time(Duration::from_micros(3));
    record_nova_buffer_upload_metrics(BufferUploadMetrics {
        requested_writes: 4,
        requested_bytes: 32,
        writes: 2,
        bytes: 24,
        backend_calls: 2,
        backend_bytes: 512,
    });
    record_nova_buffer_upload_metrics(BufferUploadMetrics::default());
    record_atlas_upload_metrics(32, 2, Duration::from_micros(3));
    record_prepared_command_count(32);
    record_upload_bytes(1024);
    record_upload_bytes(256);
    record_pod_upload_bytes(512);
    record_pod_upload_bytes(128);
    record_bind_group_creations(3);
    record_bind_group_cache_metrics(5, 2);
    record_upload_arena_metrics(65_536, 1_048_576, 768, 2048);
    record_gpu_cache_metrics(7, 1);
    record_gpu_pass_metrics(1, 2, 1);
    record_frame_upload_breakdown(FrameUploadBreakdown {
        encoded_primitives: 23,
        encoded_quads: 10,
        encoded_batches: 7,
        quad_bytes: 1920,
        shadow_bytes: 208,
        path_bytes: 512,
        mono_sprite_bytes: 288,
        poly_sprite_bytes: 384,
        underline_bytes: 96,
        backdrop_blur_bytes: 152,
        animation_bytes: 160,
    });
    let direct_before = before.direct_present_count;
    let retained_before = before.retained_present_count;
    let blur_before = before.backdrop_blur_frame_count;
    record_direct_present();
    record_retained_present(2_073_600, 16_588_800);
    record_backdrop_blur_frame(2_073_600, [129_600, 32_400, 8_100, 0, 0, 0]);
    record_backdrop_blur_primitive_count(2);
    record_gpu_submission_wait(Duration::from_millis(2));
    record_gpu_submission_wait(Duration::from_millis(9));
    record_surface_resize(
        Duration::from_millis(2),
        Duration::from_millis(5),
        Duration::from_millis(3),
        Duration::from_millis(10),
    );
    record_gpu_surface_metrics("Bgra8Unorm", "PreMultiplied", "Mailbox", 3, 2);
    record_dirty_region_metrics(2, 4096);
    record_partial_redraw();
    record_full_redraw_fallback();
    record_gpu_retained_bytes(123_456);

    let snapshot = snapshot();
    assert_eq!(snapshot.prepared_command_count, 32);
    assert_eq!(snapshot.gpu_surface_format, "Bgra8Unorm");
    assert_eq!(snapshot.gpu_surface_alpha_mode, "PreMultiplied");
    assert_eq!(snapshot.gpu_surface_present_mode, "Mailbox");
    assert_eq!(snapshot.atlas_upload_bytes, 96);
    assert_eq!(snapshot.total_atlas_upload_bytes - before.total_atlas_upload_bytes, 96);
    assert_eq!(snapshot.encoded_quads, 10);
    assert_eq!(snapshot.atlas_upload_tiles, 3);
    assert_eq!(snapshot.scene_pack_time, Some(Duration::from_micros(11)));
    assert_eq!(snapshot.scene_encode_time, Some(Duration::from_micros(7)));
    assert_eq!(
        snapshot.scene_signature_time,
        Some(Duration::from_micros(3))
    );
    assert_eq!(snapshot.scene_hashed_bytes, 4096);
    assert_eq!(snapshot.retained_chunk_hits, 4);
    assert_eq!(snapshot.retained_chunk_misses, 2);
    assert_eq!(snapshot.retained_chunk_reused_bytes, 2048);
    assert!(!snapshot.retained_upload_key_hit);
    assert_eq!(snapshot.static_stream_hits, 9);
    assert_eq!(snapshot.static_stream_misses, 3);
    assert_eq!(
        snapshot.frame_slot_wait_time,
        Some(Duration::from_micros(13))
    );
    assert_eq!(snapshot.buffer_upload_time, Some(Duration::from_micros(20)));
    assert_eq!(snapshot.buffer_upload_batches, 1);
    assert_eq!(snapshot.buffer_upload_requested_writes, 4);
    assert_eq!(snapshot.buffer_upload_requested_bytes, 32);
    assert_eq!(snapshot.buffer_upload_writes, 2);
    assert_eq!(snapshot.buffer_upload_bytes, 24);
    assert_eq!(snapshot.buffer_upload_backend_calls, 2);
    assert_eq!(snapshot.buffer_upload_backend_bytes, 512);
    assert_eq!(snapshot.atlas_upload_time, Some(Duration::from_micros(5)));
    assert_eq!(snapshot.upload_bytes, 1280);
    assert_eq!(snapshot.encoded_scene_primitives, 23);
    assert_eq!(snapshot.encoded_scene_batches, 7);
    assert_eq!(snapshot.quad_upload_bytes, 1920);
    assert_eq!(snapshot.shadow_upload_bytes, 208);
    assert_eq!(snapshot.path_upload_bytes, 512);
    assert_eq!(snapshot.mono_sprite_upload_bytes, 288);
    assert_eq!(snapshot.poly_sprite_upload_bytes, 384);
    assert_eq!(snapshot.underline_upload_bytes, 96);
    assert_eq!(snapshot.backdrop_blur_upload_bytes, 152);
    assert_eq!(snapshot.animation_upload_bytes, 160);
    assert_eq!(snapshot.direct_present_count, direct_before + 1);
    assert_eq!(snapshot.retained_present_count, retained_before + 1);
    assert_eq!(snapshot.backdrop_blur_frame_count, blur_before + 1);
    assert_eq!(snapshot.retained_copy_pixels, 2_073_600);
    assert_eq!(snapshot.retained_copy_estimated_bytes, 16_588_800);
    assert_eq!(snapshot.backdrop_blur_source_pixels, 2_073_600);
    assert_eq!(snapshot.backdrop_blur_target_pixels, 170_100);
    assert_eq!(
        snapshot.backdrop_blur_level_pixels,
        [129_600, 32_400, 8_100, 0, 0, 0]
    );
    assert_eq!(snapshot.backdrop_blur_primitives, 2);
    assert_eq!(snapshot.pod_upload_bytes, 640);
    assert_eq!(snapshot.bind_group_creations, 3);
    assert_eq!(snapshot.bind_group_cache_hits, 5);
    assert_eq!(snapshot.bind_group_cache_misses, 2);
    assert_eq!(snapshot.upload_arena_uniform_capacity, 65_536);
    assert_eq!(snapshot.upload_arena_storage_capacity, 1_048_576);
    assert_eq!(snapshot.upload_arena_uniform_used, 768);
    assert_eq!(snapshot.upload_arena_storage_used, 2048);
    assert_eq!(snapshot.gpu_cache_hits, 7);
    assert_eq!(snapshot.gpu_cache_misses, 1);
    assert_eq!(snapshot.mask_pass_count, 1);
    assert_eq!(snapshot.main_pass_count, 2);
    assert_eq!(snapshot.composite_pass_count, 1);
    assert_eq!(
        snapshot.gpu_submission_wait_count,
        before.gpu_submission_wait_count + 2
    );
    assert_eq!(
        snapshot.gpu_submission_wait_time,
        Some(Duration::from_millis(9))
    );
    assert!(
        snapshot
            .gpu_submission_wait_total_time
            .is_some_and(|duration| {
                duration
                    >= before.gpu_submission_wait_total_time.unwrap_or_default()
                        + Duration::from_millis(11)
            })
    );
    assert!(
        snapshot
            .gpu_submission_wait_max_time
            .is_some_and(|duration| duration >= Duration::from_millis(9))
    );
    assert!(snapshot.gpu_submission_slow_wait_count > before.gpu_submission_slow_wait_count);
    assert_eq!(
        snapshot.surface_resize_wait_time,
        Some(Duration::from_millis(2))
    );
    assert_eq!(
        snapshot.surface_resize_swapchain_time,
        Some(Duration::from_millis(5))
    );
    assert_eq!(
        snapshot.surface_resize_resources_time,
        Some(Duration::from_millis(3))
    );
    assert_eq!(
        snapshot.surface_resize_total_time,
        Some(Duration::from_millis(10))
    );
    assert_eq!(
        snapshot.surface_resize_count,
        before.surface_resize_count + 1
    );
    assert!(
        snapshot
            .surface_resize_max_time
            .is_some_and(|duration| duration >= Duration::from_millis(10))
    );
    assert_eq!(snapshot.gpu_surface_reconfigure_count, 3);
    assert_eq!(snapshot.gpu_surface_error_count, 2);
    assert_eq!(snapshot.dirty_rect_count, 2);
    assert_eq!(snapshot.dirty_rect_area, 4096);
    assert!(snapshot.partial_redraw_count > 0);
    assert!(snapshot.full_redraw_fallback_count > 0);
    assert_eq!(snapshot.gpu_retained_bytes, 123_456);
}

#[test]
fn resets_latest_nova_scene_prepare_metrics() {
    let _lock = lock_performance_metrics();
    record_nova_scene_prepare_metrics(
        Duration::from_micros(7),
        Duration::from_micros(3),
        4096,
        4,
        2,
        2048,
        true,
        12,
        0,
    );
    record_frame_slot_wait(Duration::from_micros(13));
    record_nova_buffer_upload_time(Duration::from_micros(17));
    record_nova_buffer_upload_metrics(BufferUploadMetrics {
        requested_writes: 4,
        requested_bytes: 32,
        writes: 2,
        bytes: 24,
        backend_calls: 2,
        backend_bytes: 512,
    });

    reset_frame_upload_metrics();
    let snapshot = snapshot();
    assert_eq!(snapshot.scene_encode_time, None);
    assert_eq!(snapshot.scene_signature_time, None);
    assert_eq!(snapshot.scene_hashed_bytes, 0);
    assert_eq!(snapshot.retained_chunk_hits, 0);
    assert_eq!(snapshot.retained_chunk_misses, 0);
    assert_eq!(snapshot.retained_chunk_reused_bytes, 0);
    assert!(!snapshot.retained_upload_key_hit);
    assert_eq!(snapshot.static_stream_hits, 0);
    assert_eq!(snapshot.static_stream_misses, 0);
    assert_eq!(snapshot.frame_slot_wait_time, None);
    assert_eq!(snapshot.buffer_upload_time, None);
    assert_eq!(snapshot.buffer_upload_batches, 0);
    assert_eq!(snapshot.buffer_upload_requested_writes, 0);
    assert_eq!(snapshot.buffer_upload_requested_bytes, 0);
    assert_eq!(snapshot.buffer_upload_writes, 0);
    assert_eq!(snapshot.buffer_upload_bytes, 0);
    assert_eq!(snapshot.buffer_upload_backend_calls, 0);
    assert_eq!(snapshot.buffer_upload_backend_bytes, 0);
}

#[test]
fn records_scene_and_refresh_metrics() {
    let _lock = lock_performance_metrics();
    record_scene_frame_metrics(SceneFrameMetrics {
        primitives: 7,
        batches: 3,
        segments: 2,
        replayed_primitives: 5,
        segment_rebuild_count: 1,
        segment_reuse_count: 4,
        retained_capacity: 0,
    });
    let before = snapshot().coalesced_refresh_count;
    record_coalesced_refresh();
    let before_effects = snapshot().coalesced_refresh_effect_count;
    record_coalesced_refresh_effect();
    record_inactive_present_skip();
    let before_pointer_skips = snapshot().skipped_pointer_frame_count;
    record_skipped_pointer_frame();
    record_layout_cache_metrics(8, 2);
    record_text_layout_cache_metrics(3, 4, 5);
    record_image_cache_eviction(2);
    record_image_drop(1);
    record_atlas_remove(6);
    reset_frame_upload_metrics();
    record_pod_upload_bytes(4096);

    let snapshot = snapshot();
    assert_eq!(snapshot.scene_primitives, 7);
    assert_eq!(snapshot.scene_batches, 3);
    assert_eq!(snapshot.scene_segments, 2);
    assert_eq!(snapshot.scene_replayed_primitives, 5);
    assert_eq!(snapshot.scene_segment_rebuild_count, 1);
    assert_eq!(snapshot.scene_segment_reuse_count, 4);
    assert_eq!(snapshot.coalesced_refresh_count, before + 1);
    assert_eq!(snapshot.coalesced_refresh_effect_count, before_effects + 1);
    assert_eq!(
        snapshot.skipped_pointer_frame_count,
        before_pointer_skips + 1
    );
    assert!(snapshot.inactive_present_skip_count > 0);
    assert_eq!(snapshot.layout_cache_hits, 8);
    assert_eq!(snapshot.layout_cache_misses, 2);
    assert_eq!(snapshot.text_layout_hits, 3);
    assert_eq!(snapshot.text_layout_reuses, 4);
    assert_eq!(snapshot.text_layout_misses, 5);
    assert!(snapshot.image_cache_evictions >= 2);
    assert!(snapshot.image_drop_count >= 1);
    assert!(snapshot.atlas_remove_count >= 6);
    assert_eq!(snapshot.pod_upload_bytes, 4096);
}

#[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
#[test]
fn wayland_feedback_is_scoped_to_the_registered_surface_window() {
    let _lock = lock_performance_metrics();
    let first = crate::WindowId::from(0x0000_0001_0000_7fa1);
    let second = crate::WindowId::from(0x0000_0001_0000_7fa2);
    let first_registration = window::WindowMetricsRegistration::new(first.as_u64());
    let _second_registration = window::WindowMetricsRegistration::new(second.as_u64());
    window::record_wayland_presentation_feedback(first, Some(1), true, Some(1_000), Some(8_333_334), Some(3));
    window::record_wayland_presentation_feedback(second, Some(1), false, None, None, None);
    let a = window::snapshot_for_window(first).unwrap().native_vsync;
    let b = window::snapshot_for_window(second).unwrap().native_vsync;
    assert_eq!((a.wayland_presented_count, a.wayland_discarded_count), (1, 0));
    assert_eq!(a.wayland_last_refresh_ns, Some(8_333_334));
    assert_eq!((b.wayland_presented_count, b.wayland_discarded_count), (0, 1));
    drop(first_registration);
    window::record_wayland_presentation_feedback(first, None, false, None, None, None);
    assert!(window::snapshot_for_window(first).is_none());
}

#[test]
fn window_metrics_follow_open_window_identity() {
    let _lock = lock_performance_metrics();
    let first = crate::WindowId::from(0x0000_0001_0000_7f01);
    let second = crate::WindowId::from(0x0000_0001_0000_7f02);
    let first_raw = first.as_u64();
    let second_raw = second.as_u64();
    let first_registration = window::WindowMetricsRegistration::new(first_raw);
    let second_registration = window::WindowMetricsRegistration::new(second_raw);

    let present = FrameDisposition {
        drew_frame: false,
        frame_duration: None,
        presented_frame: true,
        skipped_frame: false,
    };
    record_visibility(first_raw, true);
    record_visibility(second_raw, true);
    for _ in 0..4 {
        record_frame_disposition(first_raw, present);
        window::record_native_present(first_raw);
        window::record_synchronous_present(first_raw);
    }
    record_frame_disposition(second_raw, present);
    window::record_synchronous_present(second_raw);
    assert_eq!(window::recent_present_fps(first), Some(4));
    assert_eq!(window::recent_present_fps(second), Some(1));
    let first_snapshot = window::snapshot_for_window(first).unwrap();
    assert_eq!(first_snapshot.present_fps_milli, 4000);
    assert_eq!(first_snapshot.present_count, 4);
    assert_eq!(first_snapshot.accepted_present_count, 4);
    // A queued UI frame is not an actual presentation and cannot influence FPS.
    record_frame_disposition(first_raw, present);
    assert_eq!(window::recent_present_fps(first), Some(4));
    assert_eq!(window::snapshot_for_window(first).unwrap().accepted_present_count, 5);
    assert_eq!(window::snapshot_for_window(second).unwrap().present_count, 1);

    record_visibility(first_raw, false);
    assert_eq!(window::recent_present_fps(first), Some(0));
    record_visibility(first_raw, true);
    assert_eq!(window::recent_present_fps(first), Some(0));
    window::record_native_present(first_raw);
    assert_eq!(window::recent_present_fps(first), Some(1));
    drop(first_registration);
    // A native notification/presentation completed after retirement cannot revive metrics.
    record_redraw_request(first_raw);
    record_visibility(first_raw, true);
    record_frame_disposition(first_raw, present);
    window::record_native_present(first_raw);
    assert!(window::snapshot_for_window(first).is_none());
    assert!(window::recent_present_fps(first).is_none());
    assert!(!window::snapshot().iter().any(|m| m.window_id == first_raw));
    assert_eq!(window::snapshot_for_window(second).unwrap().present_count, 1);
    drop(second_registration);
    assert!(window::snapshot_for_window(second).is_none());
}

#[test]
fn records_window_scoped_metrics() {
    let _lock = lock_performance_metrics();
    let _registration = window::WindowMetricsRegistration::new(10);
    record_redraw_request(10);
    record_frame_disposition(
        10,
        FrameDisposition {
            drew_frame: true,
            frame_duration: Some(Duration::from_micros(4_000)),
            presented_frame: true,
            skipped_frame: false,
        },
    );
    record_frame_disposition(
        10,
        FrameDisposition {
            drew_frame: false,
            frame_duration: None,
            presented_frame: false,
            skipped_frame: true,
        },
    );
    record_runtime_state(10, 972.0, 600.0, 1.25, true, false, true);
    window::record_synchronous_present(10);
    window::record_gpu_surface_metrics(10, 4, 1);
    record_layout_recompute(10);
    window::record_upload_bytes(10, 2048);

    let snapshot = snapshot();
    let window = snapshot
        .window_metrics
        .into_iter()
        .find(|window| window.window_id == 10)
        .expect("window metrics should be tracked");
    let lightweight_window = window::snapshot()
        .into_iter()
        .find(|window| window.window_id == 10)
        .expect("lightweight window metrics should be tracked");

    assert_eq!(window.logical_width_milli, 972_000);
    assert_eq!(window.logical_height_milli, 600_000);
    assert_eq!(
        lightweight_window.logical_width_milli,
        window.logical_width_milli
    );
    assert_eq!(
        lightweight_window.logical_height_milli,
        window.logical_height_milli
    );
    assert_eq!(
        lightweight_window.physical_width_px,
        window.physical_width_px
    );
    assert_eq!(
        lightweight_window.physical_height_px,
        window.physical_height_px
    );
    assert_eq!(
        lightweight_window.scale_factor_milli,
        window.scale_factor_milli
    );
    assert_eq!(lightweight_window.active, window.active);
    assert_eq!(lightweight_window.minimized, window.minimized);
    assert_eq!(lightweight_window.visible, window.visible);
    assert_eq!(
        lightweight_window.dirty_to_present_average_micros,
        window.dirty_to_present_average_micros
    );
    assert_eq!(
        lightweight_window.dirty_to_present_max_micros,
        window.dirty_to_present_max_micros
    );
    assert_eq!(
        lightweight_window.dirty_to_present_count,
        window.dirty_to_present_count
    );
    assert_eq!(window.frame_duration_p50_micros, 4_000);
    assert_eq!(window.frame_duration_p95_micros, 4_000);
    assert_eq!(window.frame_duration_p99_micros, 4_000);
    assert_eq!(window.frame_duration_sample_count, 1);
    assert_eq!(
        lightweight_window.frame_duration_p95_micros,
        window.frame_duration_p95_micros
    );
    assert_eq!(
        lightweight_window.present_interval_p95_micros,
        window.present_interval_p95_micros
    );
    assert_eq!(window.physical_width_px, 1_215);
    assert_eq!(window.physical_height_px, 750);
    assert_eq!(window.scale_factor_milli, 1_250);
    assert!(window.active);
    assert!(!window.minimized);
    assert!(window.visible);
    assert!(window.request_redraw_count >= 1);
    assert!(window.draw_count >= 1);
    assert!(window.present_count >= 1);
    assert!(window.skip_count >= 1);
    assert!(window.skipped_frame_count >= 1);
    assert_eq!(window.gpu_surface_reconfigure_count, 4);
    assert_eq!(window.gpu_surface_error_count, 1);
    assert!(window.layout_recompute_count >= 1);
    assert_eq!(window.upload_bytes, 2048);
}

#[test]
fn records_per_present_animation_sample_continuity() {
    let _lock = lock_performance_metrics();
    use crate::{SceneAnimationId, SceneAnimationValue, TransitionProperty};

    let _registration = window::WindowMetricsRegistration::new(12);
    let before = window::snapshot()
        .into_iter()
        .find(|window| window.window_id == 12)
        .unwrap_or_default();

    let fixed_first_track = SceneAnimationValue {
        animation_id: SceneAnimationId(7),
        property: TransitionProperty::Opacity,
        progress: 0.0,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    let make_second_track = |progress| SceneAnimationValue {
        animation_id: SceneAnimationId(8),
        property: TransitionProperty::Translation,
        progress,
        from: [0.0; 4],
        to: [50.0, 0.0, 0.0, 0.0],
    };
    super::renderer::record_presentation_animation_sample(
        12,
        &[fixed_first_track, make_second_track(0.0)],
        None,
        None,
    );
    super::renderer::record_presentation_animation_sample(
        12,
        &[fixed_first_track, make_second_track(0.5)],
        None,
        None,
    );
    super::renderer::record_presentation_animation_sample(
        12,
        &[fixed_first_track, make_second_track(0.5)],
        None,
        None,
    );

    let after = window::snapshot()
        .into_iter()
        .find(|window| window.window_id == 12)
        .expect("animation sample metrics should be tracked");
    assert_eq!(
        after.animation_sampled_present_count,
        before.animation_sampled_present_count + 3
    );
    assert_eq!(
        after.animation_sample_changed_present_count,
        before.animation_sample_changed_present_count + 1
    );
    assert_eq!(
        after.animation_sample_unchanged_present_count,
        before.animation_sample_unchanged_present_count + 1
    );
    assert_eq!(
        after.animation_sample_interval_sample_count,
        before.animation_sample_interval_sample_count + 2
    );
}

#[test]
fn retains_ordered_active_animation_samples_after_a_cursor() {
    let _lock = lock_performance_metrics();
    use crate::{SceneAnimationId, SceneAnimationValue, TransitionProperty};

    let window_id = 91_743;
    let initial = window::animation_samples_since(window_id, 0);
    assert!(initial.is_none());
    let _registration = window::WindowMetricsRegistration::new(window_id);

    let make_sample = |progress| {
        [SceneAnimationValue {
            animation_id: SceneAnimationId(1),
            property: TransitionProperty::Opacity,
            progress,
            from: [0.0; 4],
            to: [1.0, 0.0, 0.0, 0.0],
        }]
    };
    super::renderer::record_presentation_animation_sample(window_id, &make_sample(0.0), None, None);
    let cursor = window::snapshot()
        .into_iter()
        .find(|window| window.window_id == window_id)
        .expect("animation sample metrics should be tracked")
        .animation_sampled_present_count as u64;

    super::renderer::record_presentation_animation_sample(
        window_id,
        &make_sample(0.25),
        None,
        None,
    );
    super::renderer::record_presentation_animation_sample(window_id, &make_sample(0.5), None, None);
    super::renderer::record_presentation_animation_sample(window_id, &make_sample(0.5), None, None);

    let samples = window::animation_samples_since(window_id, cursor)
        .expect("animation sample history should be tracked");
    assert_eq!(samples.after_sequence, cursor);
    assert_eq!(samples.latest_sequence, cursor + 3);
    assert!(!samples.history_overflowed);
    assert_eq!(samples.samples.len(), 3);
    assert_eq!(samples.samples[0].sequence, cursor + 1);
    assert_eq!(samples.samples[1].sequence, cursor + 2);
    assert_eq!(samples.samples[2].sequence, cursor + 3);
    assert_eq!(
        samples
            .samples
            .iter()
            .map(|sample| sample.changed_from_previous)
            .collect::<Vec<_>>(),
        [Some(true), Some(true), Some(false)]
    );
    assert!(
        samples
            .samples
            .windows(2)
            .all(|pair| pair[0].presented_at <= pair[1].presented_at)
    );
}

#[test]
fn records_windows_vsync_stages_with_the_successful_animation_sample() {
    let _lock = lock_performance_metrics();
    use crate::{SceneAnimationId, SceneAnimationValue, TransitionProperty};

    let window_id = 91_745;
    let _registration = window::WindowMetricsRegistration::new(window_id);
    let frame_started_at = Instant::now() - Duration::from_millis(8);
    let sample = [SceneAnimationValue {
        animation_id: SceneAnimationId(1),
        property: TransitionProperty::Opacity,
        progress: 0.5,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    }];
    super::renderer::record_presentation_animation_sample(
        window_id,
        &sample,
        Some(crate::ActivePresentationTiming {
            display_tick_at: None,
            frame_pacing_wait: Duration::from_millis(4),
            vsync_event_queue_delay: Duration::from_micros(300),
            window_dispatch_delay: Duration::from_micros(200),
            frame_started_at,
            renderer_scene_prepare: Duration::from_micros(600),
            renderer_extension_prepare: Duration::from_micros(250),
            submission_prepare: Duration::from_micros(700),
            retained_resource_prepare: Duration::from_micros(800),
            frame_prepare_upload: Duration::from_micros(900),
            command_prepare: Duration::from_micros(550),
            buffer_upload: Duration::from_micros(120),
            atlas_upload: Duration::from_micros(130),
            offscreen_render: Duration::from_micros(140),
            backend_present: Duration::from_millis(5),
            renderer_post_present: Duration::from_micros(1_000),
        }),
        Some(gfx_core::PresentTimings {
            acquire_fence_wait: Duration::from_micros(100),
            image_acquire: Duration::from_micros(200),
            command_encoder_create: Duration::from_micros(300),
            command_record: Duration::from_micros(400),
            fence_reset: Duration::from_micros(500),
            queue_submit: Duration::from_micros(300),
            submission_wait: Duration::from_micros(400),
            queue_present: Duration::from_millis(5),
            post_present_cleanup: Duration::from_micros(600),
        }),
    );

    let samples = window::animation_samples_since(window_id, 0)
        .expect("animation sample history should be tracked");
    let timing = samples.samples[0]
        .presentation_timing
        .expect("Windows VSync timing should be associated with the successful sample");
    assert_eq!(timing.frame_pacing_wait, Duration::from_millis(4));
    assert_eq!(timing.vsync_event_queue_delay, Duration::from_micros(300));
    assert_eq!(timing.window_dispatch_delay, Duration::from_micros(200));
    assert_eq!(
        timing
            .backend_timings
            .expect("backend timings should be associated with the sample")
            .queue_present,
        Duration::from_millis(5),
    );
    assert_eq!(
        timing
            .backend_timings
            .expect("backend timings should be associated with the sample")
            .command_record,
        Duration::from_micros(400),
    );
    assert_eq!(timing.renderer_scene_prepare, Duration::from_micros(600));
    assert_eq!(
        timing.renderer_extension_prepare,
        Duration::from_micros(250)
    );
    assert_eq!(timing.submission_prepare, Duration::from_micros(700));
    assert_eq!(timing.retained_resource_prepare, Duration::from_micros(800));
    assert_eq!(timing.frame_prepare_upload, Duration::from_micros(900));
    assert_eq!(timing.command_prepare, Duration::from_micros(550));
    assert_eq!(timing.buffer_upload, Duration::from_micros(120));
    assert_eq!(timing.atlas_upload, Duration::from_micros(130));
    assert_eq!(timing.offscreen_render, Duration::from_micros(140));
    assert_eq!(timing.backend_present, Duration::from_millis(5));
    assert_eq!(timing.renderer_post_present, Duration::from_micros(1_000));
    assert!(timing.active_present_duration >= Duration::from_millis(8));
}

#[test]
fn records_extension_only_presentation_stages_without_animation_samples() {
    let _lock = lock_performance_metrics();
    let window_id = 91_745;
    let _registration = window::WindowMetricsRegistration::new(window_id);
    for extension_us in [250, 750] {
        super::window::record_extension_present(
            window_id,
            crate::ActivePresentationTiming {
                display_tick_at: None,
                frame_pacing_wait: Duration::ZERO,
                vsync_event_queue_delay: Duration::ZERO,
                window_dispatch_delay: Duration::ZERO,
                frame_started_at: Instant::now() - Duration::from_millis(8),
                renderer_scene_prepare: Duration::from_micros(900),
                renderer_extension_prepare: Duration::from_micros(extension_us),
                submission_prepare: Duration::from_micros(300),
                retained_resource_prepare: Duration::from_micros(400),
                frame_prepare_upload: Duration::from_millis(2),
                command_prepare: Duration::ZERO,
                buffer_upload: Duration::ZERO,
                atlas_upload: Duration::ZERO,
                offscreen_render: Duration::ZERO,
                backend_present: Duration::from_millis(4),
                renderer_post_present: Duration::ZERO,
            },
        );
    }
    let sample = window::snapshot()
        .into_iter()
        .find(|sample| sample.window_id == window_id)
        .expect("extension presentation should have window metrics");
    assert_eq!(sample.extension_present.sample_count, 2);
    assert!(sample.extension_present.total_p95_micros >= 8_000);
    assert_eq!(sample.extension_present.scene_prepare_p95_micros, 900);
    assert_eq!(sample.extension_present.extension_prepare_p95_micros, 750);
    assert_eq!(sample.extension_present.submission_prepare_p95_micros, 300);
    assert_eq!(sample.extension_present.retained_prepare_p95_micros, 400);
    assert_eq!(sample.extension_present.frame_upload_p95_micros, 2_000);
    assert_eq!(sample.extension_present.backend_present_p95_micros, 4_000);
    assert!(sample.extension_present.other_p95_micros >= 400);
    assert_eq!(sample.animation_sampled_present_count, 0);
}

#[test]
fn reports_active_animation_sample_history_overflow() {
    let _lock = lock_performance_metrics();
    use crate::{SceneAnimationId, SceneAnimationValue, TransitionProperty};

    let window_id = 91_744;
    let _registration = window::WindowMetricsRegistration::new(window_id);
    let sample_capacity = super::store::WINDOW_ANIMATION_SAMPLE_HISTORY_CAPACITY;
    for index in 0..=sample_capacity {
        let value = [SceneAnimationValue {
            animation_id: SceneAnimationId(1),
            property: TransitionProperty::Opacity,
            progress: index as f32 / sample_capacity as f32,
            from: [0.0; 4],
            to: [1.0, 0.0, 0.0, 0.0],
        }];
        super::renderer::record_presentation_animation_sample(window_id, &value, None, None);
    }

    let samples = window::animation_samples_since(window_id, 0)
        .expect("animation sample history should be tracked");
    assert_eq!(samples.latest_sequence as usize, sample_capacity + 1);
    assert!(samples.history_overflowed);
    assert_eq!(samples.samples.len(), sample_capacity);
    assert_eq!(samples.samples[0].sequence, 2);
}
