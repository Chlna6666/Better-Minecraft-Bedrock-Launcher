use crate::{RendererBackend, SceneAnimationValue};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::store::shared_metrics;

const SLOW_GPU_SUBMISSION_WAIT_THRESHOLD: Duration = Duration::from_millis(4);

/// Records the selected renderer backend for diagnostics.
pub fn record_renderer_backend(backend: RendererBackend) {
    if let Ok(mut current_backend) = shared_metrics().renderer_backend.lock() {
        *current_backend = backend;
    }
}

/// Reads only the configured renderer backend, without collecting resource diagnostics.
pub fn renderer_backend() -> RendererBackend {
    shared_metrics()
        .renderer_backend
        .lock()
        .map_or(RendererBackend::Auto, |backend| *backend)
}

/// Records the resolved GPU adapter diagnostics for the active renderer.
pub fn record_gpu_adapter_diagnostics(name: &str, adapter_type: &str) {
    if let Ok(mut current_name) = shared_metrics().gpu_adapter_name.lock() {
        current_name.clear();
        current_name.push_str(name);
    }
    if let Ok(mut current_type) = shared_metrics().gpu_adapter_type.lock() {
        current_type.clear();
        current_type.push_str(adapter_type);
    }
}

/// Records the number of live atlas textures known to the active renderer.
pub fn record_atlas_texture_count(count: usize) {
    shared_metrics()
        .atlas_textures
        .store(count as u64, Ordering::Relaxed);
}

/// Records the number of prepared draw items submitted for the latest frame.
pub fn record_prepared_command_count(count: usize) {
    shared_metrics()
        .prepared_command_count
        .store(count as u64, Ordering::Relaxed);
}

/// Records backdrop blur primitives encoded by the latest renderer submission.
pub fn record_backdrop_blur_primitive_count(count: usize) {
    shared_metrics()
        .backdrop_blur_primitives
        .store(count as u64, Ordering::Relaxed);
}

/// Records estimated bytes retained by GPU resources.
pub fn record_gpu_retained_bytes(bytes: usize) {
    shared_metrics()
        .gpu_retained_bytes
        .store(bytes as u64, Ordering::Relaxed);
}

/// Records a startup-facing breakdown of retained GPUI-owned GPU resources.
pub fn record_gpu_resource_breakdown(
    atlas_retained_bytes: usize,
    has_retained_frame_target: bool,
    has_path_textures: bool,
    has_backdrop_texture: bool,
    has_depth_texture: bool,
    backdrop_blur_target_groups: usize,
) {
    let metrics = shared_metrics();
    metrics
        .atlas_retained_bytes
        .store(atlas_retained_bytes as u64, Ordering::Relaxed);
    metrics
        .has_retained_frame_target
        .store(u64::from(has_retained_frame_target), Ordering::Relaxed);
    metrics
        .has_path_textures
        .store(u64::from(has_path_textures), Ordering::Relaxed);
    metrics
        .has_backdrop_texture
        .store(u64::from(has_backdrop_texture), Ordering::Relaxed);
    metrics
        .has_depth_texture
        .store(u64::from(has_depth_texture), Ordering::Relaxed);
    metrics
        .backdrop_blur_target_groups
        .store(backdrop_blur_target_groups as u64, Ordering::Relaxed);
}

/// Records GPU pass diagnostics for the latest frame.
pub fn record_gpu_pass_metrics(
    mask_pass_count: usize,
    main_pass_count: usize,
    composite_pass_count: usize,
) {
    let metrics = shared_metrics();
    metrics
        .mask_pass_count
        .store(mask_pass_count as u64, Ordering::Relaxed);
    metrics
        .main_pass_count
        .store(main_pass_count as u64, Ordering::Relaxed);
    metrics
        .composite_pass_count
        .store(composite_pass_count as u64, Ordering::Relaxed);
}

/// Records gpu surface diagnostics.
pub fn record_gpu_surface_metrics(
    surface_format: &str,
    surface_alpha_mode: &str,
    surface_present_mode: &str,
    surface_reconfigure_count: usize,
    surface_error_count: usize,
) {
    let metrics = shared_metrics();
    if let Ok(mut format) = metrics.gpu_surface_format.lock() {
        *format = surface_format.to_string();
    }
    if let Ok(mut alpha_mode) = metrics.gpu_surface_alpha_mode.lock() {
        *alpha_mode = surface_alpha_mode.to_string();
    }
    if let Ok(mut present_mode) = metrics.gpu_surface_present_mode.lock() {
        *present_mode = surface_present_mode.to_string();
    }
    metrics
        .gpu_surface_reconfigure_count
        .store(surface_reconfigure_count as u64, Ordering::Relaxed);
    metrics
        .gpu_surface_error_count
        .store(surface_error_count as u64, Ordering::Relaxed);
}

/// Records a direct swapchain present and clears retained-copy metrics for the latest frame.
pub fn record_direct_present() {
    let metrics = shared_metrics();
    metrics.direct_present_count.fetch_add(1, Ordering::Relaxed);
    // This is a last-present diagnostic, not a startup allocation bit.
    // Vulkan/DX backbuffers rotate; a direct frame has no retained root
    // color attachment even if other windows cache their own layers.
    metrics
        .has_retained_frame_target
        .store(0, Ordering::Relaxed);
    metrics.retained_copy_pixels.store(0, Ordering::Relaxed);
    metrics
        .retained_copy_estimated_bytes
        .store(0, Ordering::Relaxed);
}

pub(crate) fn record_presentation_animation_sample(
    window_id: u64,
    samples: &[SceneAnimationValue],
    presentation_timing: Option<crate::ActivePresentationTiming>,
    backend_timings: Option<gfx_core::PresentTimings>,
) {
    if samples.is_empty() {
        return;
    }

    let metrics = shared_metrics();
    let mut hasher = DefaultHasher::new();
    samples.len().hash(&mut hasher);
    for sample in samples {
        sample.animation_id.hash(&mut hasher);
        sample.property.hash(&mut hasher);
        sample.progress.to_bits().hash(&mut hasher);
        for component in sample.from.into_iter().chain(sample.to) {
            component.to_bits().hash(&mut hasher);
        }
    }
    let sample = hasher.finish();
    if metrics
        .presentation_animation_sample
        .swap(sample, Ordering::Relaxed)
        != sample
    {
        metrics
            .presentation_animation_distinct_sample_count
            .fetch_add(1, Ordering::Relaxed);
    }
    super::window::record_animation_sample(
        window_id,
        sample,
        presentation_timing,
        backend_timings,
    );
}

/// Records a retained full-window texture present.
pub fn record_retained_present(pixels: usize, estimated_bytes: usize) {
    let metrics = shared_metrics();
    metrics
        .retained_present_count
        .fetch_add(1, Ordering::Relaxed);
    // The zero-radius root retained color texture is stored in the blur
    // target chain, not in an older dedicated retained-target allocation.
    // Report the actual current render path rather than the permanently
    // false legacy resource flag.
    metrics
        .has_retained_frame_target
        .store(1, Ordering::Relaxed);
    metrics
        .retained_copy_pixels
        .store(pixels as u64, Ordering::Relaxed);
    metrics
        .retained_copy_estimated_bytes
        .store(estimated_bytes as u64, Ordering::Relaxed);
}

/// Records backdrop blur work for the latest frame.
pub fn record_backdrop_blur_frame(source_pixels: usize, level_pixels: [usize; 6]) {
    let metrics = shared_metrics();
    let target_pixels = level_pixels.iter().copied().sum::<usize>();
    // A zero-radius retained scene-color compositor can repaint its source
    // without executing a single Gaussian pass. Such frames must not inflate
    // the "blur_frames" metric (the source work is tracked separately).
    if target_pixels != 0 {
        metrics
            .backdrop_blur_frame_count
            .fetch_add(1, Ordering::Relaxed);
    }
    metrics
        .backdrop_blur_source_pixels
        .store(source_pixels as u64, Ordering::Relaxed);
    metrics
        .backdrop_blur_target_pixels
        .store(target_pixels as u64, Ordering::Relaxed);
    for (target, pixels) in metrics.backdrop_blur_level_pixels.iter().zip(level_pixels) {
        target.store(pixels as u64, Ordering::Relaxed);
    }
}

/// Records a blocking wait for a GPU submission.
pub fn record_gpu_submission_wait(elapsed: Duration) {
    crate::diagnostics::gpu_owner::record_blocking_wait(elapsed);
    let metrics = shared_metrics();
    let elapsed_micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
    metrics
        .gpu_submission_wait_micros
        .store(elapsed_micros, Ordering::Relaxed);
    metrics
        .gpu_submission_wait_count
        .fetch_add(1, Ordering::Relaxed);
    metrics
        .gpu_submission_wait_total_micros
        .fetch_add(elapsed_micros, Ordering::Relaxed);
    metrics
        .gpu_submission_wait_max_micros
        .fetch_max(elapsed_micros, Ordering::Relaxed);
    if elapsed >= SLOW_GPU_SUBMISSION_WAIT_THRESHOLD {
        metrics
            .gpu_submission_slow_wait_count
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// Records the phases of one completed renderer surface resize transaction.
pub fn record_surface_resize(
    wait: Duration,
    swapchain: Duration,
    resources: Duration,
    total: Duration,
) {
    let metrics = shared_metrics();
    let duration_micros = |duration: Duration| duration.as_micros().min(u64::MAX as u128) as u64;
    let total_micros = duration_micros(total);
    metrics
        .surface_resize_wait_micros
        .store(duration_micros(wait), Ordering::Relaxed);
    metrics
        .surface_resize_swapchain_micros
        .store(duration_micros(swapchain), Ordering::Relaxed);
    metrics
        .surface_resize_resources_micros
        .store(duration_micros(resources), Ordering::Relaxed);
    metrics
        .surface_resize_total_micros
        .store(total_micros, Ordering::Relaxed);
    metrics.surface_resize_count.fetch_add(1, Ordering::Relaxed);
    metrics
        .surface_resize_max_micros
        .fetch_max(total_micros, Ordering::Relaxed);
}
