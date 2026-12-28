use crate::RendererBackend;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicU64};
use std::time::{Duration, Instant};

use super::ImageRenderRecord;

#[derive(Default)]
pub(super) struct SharedMetrics {
    pub(super) renderer_backend: Mutex<RendererBackend>,
    pub(super) gpu_adapter_name: Mutex<String>,
    pub(super) gpu_adapter_type: Mutex<String>,
    pub(super) image_caches: Mutex<HashMap<u64, (usize, usize)>>,
    pub(super) atlas_textures: AtomicU64,
    pub(super) last_draw_micros: AtomicU64,
    pub(super) last_present_at: Mutex<Option<Instant>>,
    pub(super) present_fps_milli: AtomicU64,
    pub(super) dirty_to_present_total_micros: AtomicU64,
    pub(super) dirty_to_present_max_micros: AtomicU64,
    pub(super) dirty_to_present_count: AtomicU64,
    pub(super) atlas_upload_bytes: AtomicU64,
    pub(super) total_atlas_upload_bytes: AtomicU64,
    pub(super) atlas_upload_tiles: AtomicU64,
    pub(super) prepared_command_count: AtomicU64,
    pub(super) gpu_surface_format: Mutex<String>,
    pub(super) gpu_surface_alpha_mode: Mutex<String>,
    pub(super) gpu_surface_present_mode: Mutex<String>,
    pub(super) upload_bytes: AtomicU64,
    pub(super) encoded_scene_primitives: AtomicU64,
    pub(super) encoded_quads: AtomicU64,
    pub(super) encoded_scene_batches: AtomicU64,
    pub(super) quad_upload_bytes: AtomicU64,
    pub(super) shadow_upload_bytes: AtomicU64,
    pub(super) path_upload_bytes: AtomicU64,
    pub(super) mono_sprite_upload_bytes: AtomicU64,
    pub(super) poly_sprite_upload_bytes: AtomicU64,
    pub(super) underline_upload_bytes: AtomicU64,
    pub(super) backdrop_blur_upload_bytes: AtomicU64,
    pub(super) animation_upload_bytes: AtomicU64,
    pub(super) mask_pass_count: AtomicU64,
    pub(super) main_pass_count: AtomicU64,
    pub(super) composite_pass_count: AtomicU64,
    pub(super) gpu_surface_reconfigure_count: AtomicU64,
    pub(super) gpu_surface_error_count: AtomicU64,
    pub(super) retained_present_count: AtomicU64,
    pub(super) direct_present_count: AtomicU64,
    pub(super) presentation_animation_sample: AtomicU64,
    pub(super) presentation_animation_distinct_sample_count: AtomicU64,
    pub(super) backdrop_blur_frame_count: AtomicU64,
    pub(super) retained_copy_pixels: AtomicU64,
    pub(super) retained_copy_estimated_bytes: AtomicU64,
    pub(super) backdrop_blur_source_pixels: AtomicU64,
    pub(super) backdrop_blur_target_pixels: AtomicU64,
    pub(super) backdrop_blur_level_pixels: [AtomicU64; 6],
    pub(super) backdrop_blur_primitives: AtomicU64,
    pub(super) gpu_submission_wait_micros: AtomicU64,
    pub(super) gpu_submission_wait_count: AtomicU64,
    pub(super) gpu_submission_wait_total_micros: AtomicU64,
    pub(super) gpu_submission_wait_max_micros: AtomicU64,
    pub(super) gpu_submission_slow_wait_count: AtomicU64,
    pub(super) surface_resize_wait_micros: AtomicU64,
    pub(super) surface_resize_swapchain_micros: AtomicU64,
    pub(super) surface_resize_resources_micros: AtomicU64,
    pub(super) surface_resize_total_micros: AtomicU64,
    pub(super) surface_resize_count: AtomicU64,
    pub(super) surface_resize_max_micros: AtomicU64,
    pub(super) scene_pack_micros: AtomicU64,
    pub(super) scene_encode_micros: AtomicU64,
    pub(super) scene_signature_micros: AtomicU64,
    pub(super) scene_hashed_bytes: AtomicU64,
    pub(super) retained_chunk_hits: AtomicU64,
    pub(super) retained_chunk_misses: AtomicU64,
    pub(super) retained_chunk_reused_bytes: AtomicU64,
    pub(super) retained_upload_key_hit: AtomicU64,
    pub(super) static_stream_hits: AtomicU64,
    pub(super) static_stream_misses: AtomicU64,
    pub(super) frame_slot_wait_micros: AtomicU64,
    pub(super) buffer_upload_micros: AtomicU64,
    pub(super) buffer_upload_batches: AtomicU64,
    pub(super) buffer_upload_requested_writes: AtomicU64,
    pub(super) buffer_upload_requested_bytes: AtomicU64,
    pub(super) buffer_upload_writes: AtomicU64,
    pub(super) buffer_upload_bytes: AtomicU64,
    pub(super) buffer_upload_backend_calls: AtomicU64,
    pub(super) buffer_upload_backend_bytes: AtomicU64,
    pub(super) atlas_upload_micros: AtomicU64,
    pub(super) image_processing_compressed_bytes: AtomicU64,
    pub(super) image_processing_output_bytes: AtomicU64,
    pub(super) image_processing_frames: AtomicU64,
    pub(super) image_processing_micros: AtomicU64,
    pub(super) image_processing_count: AtomicU64,
    pub(super) image_processing_total_compressed_bytes: AtomicU64,
    pub(super) image_processing_total_decoded_bytes: AtomicU64,
    pub(super) image_processing_total_frames: AtomicU64,
    pub(super) image_processing_total_micros: AtomicU64,
    pub(super) image_processing_max_micros: AtomicU64,
    pub(super) image_processing_slow_count: AtomicU64,
    pub(super) animation_loop_restart_count: AtomicU64,
    pub(super) animation_loop_restart_failure_count: AtomicU64,
    pub(super) animation_loop_restart_total_micros: AtomicU64,
    pub(super) animation_loop_restart_max_micros: AtomicU64,
    pub(super) animation_queue_backpressure_count: AtomicU64,
    pub(super) animation_stale_frame_count: AtomicU64,
    pub(super) animation_worker_pool_wake_count: AtomicU64,
    pub(super) image_asset_retained: Mutex<HashMap<u64, ImageRenderRecord>>,
    pub(super) recent_image_processings: Mutex<VecDeque<ImageRenderRecord>>,
    pub(super) first_frame_build_micros: AtomicU64,
    pub(super) first_frame_layout_micros: AtomicU64,
    pub(super) first_frame_prepaint_micros: AtomicU64,
    pub(super) first_frame_paint_micros: AtomicU64,
    pub(super) first_frame_scene_finish_micros: AtomicU64,
    pub(super) first_frame_backend_draw_micros: AtomicU64,
    pub(super) frame_build_micros: AtomicU64,
    pub(super) frame_layout_micros: AtomicU64,
    pub(super) frame_prepaint_micros: AtomicU64,
    pub(super) frame_paint_micros: AtomicU64,
    pub(super) frame_scene_finish_micros: AtomicU64,
    pub(super) frame_backend_draw_micros: AtomicU64,
    pub(super) layout_nodes: AtomicU64,
    pub(super) measured_layout_nodes: AtomicU64,
    pub(super) layout_roots: AtomicU64,
    pub(super) layout_bounds_cache_hits: AtomicU64,
    pub(super) layout_bounds_cache_misses: AtomicU64,
    pub(super) scene_primitives: AtomicU64,
    pub(super) scene_batches: AtomicU64,
    pub(super) scene_segments: AtomicU64,
    pub(super) scene_replayed_primitives: AtomicU64,
    pub(super) scene_segment_rebuild_count: AtomicU64,
    pub(super) scene_segment_reuse_count: AtomicU64,
    pub(super) dirty_transform_count: AtomicU64,
    pub(super) retained_frame_skips: AtomicU64,
    pub(super) skipped_pointer_frame_count: AtomicU64,
    pub(super) dirty_rect_count: AtomicU64,
    pub(super) dirty_rect_area: AtomicU64,
    pub(super) partial_redraw_count: AtomicU64,
    pub(super) full_redraw_fallback_count: AtomicU64,
    pub(super) gpu_retained_bytes: AtomicU64,
    pub(super) atlas_retained_bytes: AtomicU64,
    pub(super) has_retained_frame_target: AtomicU64,
    pub(super) has_path_textures: AtomicU64,
    pub(super) has_backdrop_texture: AtomicU64,
    pub(super) has_depth_texture: AtomicU64,
    pub(super) backdrop_blur_target_groups: AtomicU64,
    pub(super) coalesced_refresh_count: AtomicU64,
    pub(super) coalesced_refresh_effect_count: AtomicU64,
    pub(super) inactive_present_skip_count: AtomicU64,
    pub(super) layout_cache_hits: AtomicU64,
    pub(super) layout_cache_misses: AtomicU64,
    pub(super) layout_cache_reused_roots: AtomicU64,
    pub(super) text_layout_hits: AtomicU64,
    pub(super) text_layout_reuses: AtomicU64,
    pub(super) text_layout_misses: AtomicU64,
    pub(super) style_refine_count: AtomicU64,
    pub(super) layout_conversion_count: AtomicU64,
    pub(super) arena_chunk_expansion_count: AtomicU64,
    pub(super) image_cache_evictions: AtomicU64,
    pub(super) image_drop_count: AtomicU64,
    pub(super) atlas_remove_count: AtomicU64,
    pub(super) pod_upload_bytes: AtomicU64,
    pub(super) scheduler_wakeups: AtomicU64,
    pub(super) foreground_task_budget_exhaustions: AtomicU64,
    pub(super) idle_sleep_micros: AtomicU64,
    pub(super) frame_request_count: AtomicU64,
    pub(super) draw_count: AtomicU64,
    pub(super) present_count: AtomicU64,
    pub(super) skip_count: AtomicU64,
    pub(super) bind_group_creations: AtomicU64,
    pub(super) bind_group_cache_hits: AtomicU64,
    pub(super) bind_group_cache_misses: AtomicU64,
    pub(super) upload_arena_uniform_capacity: AtomicU64,
    pub(super) upload_arena_storage_capacity: AtomicU64,
    pub(super) upload_arena_uniform_used: AtomicU64,
    pub(super) upload_arena_storage_used: AtomicU64,
    pub(super) gpu_cache_hits: AtomicU64,
    pub(super) gpu_cache_misses: AtomicU64,
    pub(super) scene_retained_capacity: AtomicU64,
    pub(super) frame_retained_capacity: AtomicU64,
    pub(super) allocator_allocated_bytes: AtomicU64,
    pub(super) allocator_reserved_bytes: AtomicU64,
    pub(super) allocator_block_count: AtomicU64,
    pub(super) allocator_allocation_count: AtomicU64,
    pub(super) allocator_gpu_only_allocated_bytes: AtomicU64,
    pub(super) allocator_gpu_only_reserved_bytes: AtomicU64,
    pub(super) allocator_gpu_only_block_count: AtomicU64,
    pub(super) allocator_gpu_only_committed_allocated_bytes: AtomicU64,
    pub(super) allocator_gpu_only_committed_allocation_count: AtomicU64,
    pub(super) allocator_cpu_to_gpu_allocated_bytes: AtomicU64,
    pub(super) allocator_cpu_to_gpu_reserved_bytes: AtomicU64,
    pub(super) allocator_cpu_to_gpu_block_count: AtomicU64,
    pub(super) allocator_cpu_to_gpu_committed_allocated_bytes: AtomicU64,
    pub(super) allocator_cpu_to_gpu_committed_allocation_count: AtomicU64,
    pub(super) allocator_gpu_to_cpu_allocated_bytes: AtomicU64,
    pub(super) allocator_gpu_to_cpu_reserved_bytes: AtomicU64,
    pub(super) allocator_gpu_to_cpu_block_count: AtomicU64,
    pub(super) allocator_gpu_to_cpu_committed_allocated_bytes: AtomicU64,
    pub(super) allocator_gpu_to_cpu_committed_allocation_count: AtomicU64,
    pub(super) hal_buffer_memory_bytes: AtomicU64,
    pub(super) hal_texture_memory_bytes: AtomicU64,
    pub(super) hal_acceleration_structure_memory_bytes: AtomicU64,
    pub(super) hal_memory_allocation_count: AtomicU64,
    pub(super) core_staging_buffer_live_bytes: AtomicU64,
    pub(super) core_staging_buffer_peak_live_bytes: AtomicU64,
    pub(super) core_staging_buffer_created_bytes: AtomicU64,
    pub(super) core_staging_buffer_pending_bytes: AtomicU64,
    pub(super) core_staging_buffer_peak_pending_bytes: AtomicU64,
    pub(super) core_staging_buffer_live_count: AtomicU64,
    pub(super) core_staging_buffer_peak_live_count: AtomicU64,
    pub(super) core_staging_buffer_pending_count: AtomicU64,
    pub(super) core_staging_buffer_peak_pending_count: AtomicU64,
    pub(super) window_metrics: Mutex<HashMap<u64, WindowMetrics>>,
}

pub(super) const WINDOW_TIMING_SAMPLE_CAPACITY: usize = 256;
pub(super) const WINDOW_ANIMATION_SAMPLE_HISTORY_CAPACITY: usize = 1_024;

#[derive(Clone, Debug)]
pub(super) struct WindowTimingSamples {
    values_micros: VecDeque<u64>,
}

impl Default for WindowTimingSamples {
    fn default() -> Self {
        Self {
            values_micros: VecDeque::with_capacity(WINDOW_TIMING_SAMPLE_CAPACITY),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WindowTimingPercentiles {
    pub(super) p50_micros: u64,
    pub(super) p95_micros: u64,
    pub(super) p99_micros: u64,
    pub(super) count: usize,
}

impl WindowTimingSamples {
    pub(super) fn record(&mut self, duration: std::time::Duration) {
        let micros = duration.as_micros().min(u64::MAX as u128) as u64;
        if self.values_micros.len() == WINDOW_TIMING_SAMPLE_CAPACITY {
            self.values_micros.pop_front();
        }
        self.values_micros.push_back(micros);
    }

    pub(super) fn percentiles(&self) -> WindowTimingPercentiles {
        if self.values_micros.is_empty() {
            return WindowTimingPercentiles::default();
        }

        let mut sorted = self.values_micros.iter().copied().collect::<Vec<_>>();
        sorted.sort_unstable();
        let percentile = |percent: usize| {
            let rank = percent.saturating_mul(sorted.len()).saturating_add(99) / 100;
            sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
        };

        WindowTimingPercentiles {
            p50_micros: percentile(50),
            p95_micros: percentile(95),
            p99_micros: percentile(99),
            count: sorted.len(),
        }
    }

    pub(super) fn max_micros(&self) -> u64 {
        self.values_micros.iter().copied().max().unwrap_or_default()
    }
}

#[derive(Default, Clone)]
pub(super) struct WindowMetrics {
    pub(super) path_mask: super::window::path_mask::Metrics,
    pub(super) last_present_at: Option<Instant>,
    pub(super) recent_presents: VecDeque<Instant>,
    pub(super) native_present_source: bool,
    pub(super) dirty_to_present_total_micros: u64,
    pub(super) dirty_to_present_max_micros: u64,
    pub(super) dirty_to_present_count: u64,
    pub(super) frame_duration_samples: WindowTimingSamples,
    pub(super) present_interval_samples: WindowTimingSamples,
    pub(super) last_animation_sample_at: Option<Instant>,
    pub(super) last_animation_sample_hash: Option<u64>,
    pub(super) animation_sampled_present_count: u64,
    pub(super) animation_sample_changed_present_count: u64,
    pub(super) animation_sample_unchanged_present_count: u64,
    pub(super) animation_sample_interval_samples: WindowTimingSamples,
    pub(super) extension_present_total_samples: WindowTimingSamples,
    pub(super) extension_scene_prepare_samples: WindowTimingSamples,
    pub(super) extension_prepare_samples: WindowTimingSamples,
    pub(super) extension_submission_prepare_samples: WindowTimingSamples,
    pub(super) extension_retained_prepare_samples: WindowTimingSamples,
    pub(super) extension_frame_upload_samples: WindowTimingSamples,
    pub(super) extension_backend_present_samples: WindowTimingSamples,
    pub(super) extension_other_samples: WindowTimingSamples,
    pub(super) wayland_presented_count: u64,
    pub(super) wayland_discarded_count: u64,
    pub(super) wayland_clock_id: Option<u32>,
    pub(super) wayland_last_presentation_ns: Option<u64>,
    pub(super) wayland_last_refresh_ns: Option<u32>,
    pub(super) wayland_last_sequence: Option<u64>,
    pub(super) native_vsync_wake_count: u64,
    pub(super) native_vsync_fallback_wake_count: u64,
    pub(super) last_native_vsync_wake_at: Option<Instant>,
    pub(super) native_vsync_interval_samples: WindowTimingSamples,
    pub(super) dwm_refresh_period_samples: WindowTimingSamples,
    pub(super) dwm_composition_period_samples: WindowTimingSamples,
    pub(super) backend_ready_wake_count: u64,
    pub(super) backend_ready_queue_delay_samples: WindowTimingSamples,
    pub(super) active_presentation_attempt_count: u64,
    pub(super) active_presentation_preflight_not_ready_count: u64,
    pub(super) active_presentation_retry_count: u64,
    pub(super) animation_sample_history: VecDeque<(
        u64,
        Instant,
        Option<bool>,
        Option<super::window::AnimationPresentationTiming>,
    )>,
    pub(super) logical_width_milli: u64,
    pub(super) logical_height_milli: u64,
    pub(super) physical_width_px: u64,
    pub(super) physical_height_px: u64,
    pub(super) scale_factor_milli: u64,
    pub(super) active: bool,
    pub(super) minimized: bool,
    pub(super) visible: bool,
    pub(super) request_redraw_count: u64,
    pub(super) draw_count: u64,
    pub(super) present_count: u64,
    pub(super) accepted_present_count: u64,
    pub(super) skip_count: u64,
    pub(super) skipped_frame_count: u64,
    pub(super) gpu_surface_reconfigure_count: u64,
    pub(super) gpu_surface_error_count: u64,
    pub(super) layout_recompute_count: u64,
    pub(super) upload_bytes: u64,
}

impl WindowMetrics {
    /// Count successful presentations in (now - 1 second, now], not the inverse of
    /// the most recent inter-frame interval. Idle time is part of the sampling window.
    pub(super) fn recent_present_count(&self, now: Instant) -> usize {
        if !self.visible || self.minimized {
            return 0;
        }
        self.recent_presents.len()
            - self.recent_presents.partition_point(|at| {
                now.saturating_duration_since(*at) >= Duration::from_secs(1)
            })
    }

    pub(super) fn reset_present_timing(&mut self) {
        self.last_present_at = None;
        self.recent_presents.clear();
    }

    pub(super) fn record_successful_present(&mut self, now: Instant) {
        self.present_count = self.present_count.saturating_add(1);
        if !self.visible || self.minimized {
            self.reset_present_timing();
            return;
        }
        if let Some(previous) = self.last_present_at.replace(now) {
            let delta = now.saturating_duration_since(previous);
            if delta >= Duration::from_micros(250) && delta <= Duration::from_secs(1) {
                self.present_interval_samples.record(delta);
            }
        }
        while self.recent_presents.front().is_some_and(|at| {
            now.saturating_duration_since(*at) >= Duration::from_secs(1)
        }) {
            self.recent_presents.pop_front();
        }
        self.recent_presents.push_back(now);
    }
}

static SHARED_METRICS: OnceLock<Arc<SharedMetrics>> = OnceLock::new();

pub(super) fn shared_metrics() -> &'static Arc<SharedMetrics> {
    if let Some(metrics) = SHARED_METRICS.get() {
        return metrics;
    }
    let _ = SHARED_METRICS.set(Arc::new(SharedMetrics::default()));
    SHARED_METRICS
        .get()
        .expect("shared metrics should be initialized")
}

#[cfg(test)]
mod tests {
    use super::{WINDOW_TIMING_SAMPLE_CAPACITY, WindowTimingSamples};
    use std::time::Duration;

    #[test]
    fn window_present_rate_counts_only_recent_successful_submissions() {
        use super::WindowMetrics;
        use std::time::Instant;

        let start = Instant::now();
        let mut first = WindowMetrics { visible: true, ..Default::default() };
        let mut second = WindowMetrics { visible: true, ..Default::default() };
        for index in 0..100 {
            first.record_successful_present(start + Duration::from_millis(index * 10));
            if index % 5 == 0 {
                second.record_successful_present(start + Duration::from_millis(index * 10));
            }
        }
        let sample = start + Duration::from_millis(990);
        assert_eq!(first.recent_present_count(sample), 100);
        assert_eq!(second.recent_present_count(sample), 20);
        assert_eq!(first.recent_present_count(start + Duration::from_millis(1490)), 50);
        assert_eq!(second.recent_present_count(start + Duration::from_millis(1490)), 10);
        assert_eq!(first.recent_present_count(start + Duration::from_millis(1990)), 0);
        assert_eq!(second.recent_present_count(start + Duration::from_millis(1990)), 0);
        first.record_successful_present(start + Duration::from_secs(3));
        assert_eq!(first.recent_present_count(start + Duration::from_secs(3)), 1);
        assert_eq!(first.recent_presents.len(), 1);
        first.reset_present_timing();
        assert_eq!(first.recent_present_count(start + Duration::from_secs(3)), 0);
        second.minimized = true;
        assert_eq!(second.recent_present_count(sample), 0);
    }

    #[test]
    fn window_timing_samples_report_nearest_rank_percentiles() {
        let mut samples = WindowTimingSamples::default();
        for micros in 1..=100 {
            samples.record(Duration::from_micros(micros));
        }

        let percentiles = samples.percentiles();
        assert_eq!(percentiles.count, 100);
        assert_eq!(percentiles.p50_micros, 50);
        assert_eq!(percentiles.p95_micros, 95);
        assert_eq!(percentiles.p99_micros, 99);
    }

    #[test]
    fn window_timing_samples_keep_only_the_recent_fixed_window() {
        let mut samples = WindowTimingSamples::default();
        for micros in 1..=(WINDOW_TIMING_SAMPLE_CAPACITY as u64 + 16) {
            samples.record(Duration::from_micros(micros));
        }

        let percentiles = samples.percentiles();
        assert_eq!(percentiles.count, WINDOW_TIMING_SAMPLE_CAPACITY);
        assert!(percentiles.p50_micros > 16);
        assert_eq!(
            percentiles.p99_micros,
            WINDOW_TIMING_SAMPLE_CAPACITY as u64 + 14
        );
    }
}
