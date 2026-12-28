use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use super::store::{WindowMetrics, shared_metrics};

mod backend_ready;
mod native_vsync;
pub(super) mod path_mask;

pub use backend_ready::BackendReadyMetricsSnapshot;
#[doc(hidden)]
pub use backend_ready::record_backend_ready_wake;
pub use native_vsync::VSyncMetricsSnapshot;
pub(crate) use native_vsync::record_present_preflight_deferred;
#[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
#[doc(hidden)]
pub use native_vsync::record_wayland_presentation_feedback;
pub use path_mask::PathMaskMetricsSnapshot;
pub(crate) use path_mask::record_path_mask;

/// Recent successful compositor frames driven by a time-dependent renderer extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionPresentMetricsSnapshot {
    /// Number of retained timing samples; zero means no measured submission.
    pub sample_count: usize,
    /// 95th percentile from GPU-owner frame start through submission, in microseconds.
    pub total_p95_micros: usize,
    /// 95th percentile scene packing and extension preparation, in microseconds.
    pub scene_prepare_p95_micros: usize,
    /// 95th percentile extension preparation within scene preparation, in microseconds.
    pub extension_prepare_p95_micros: usize,
    /// 95th percentile submission slot polling and presentation-buffer preparation, in microseconds.
    pub submission_prepare_p95_micros: usize,
    /// 95th percentile retained-resource preparation, in microseconds.
    pub retained_prepare_p95_micros: usize,
    /// 95th percentile command preparation, uploads and offscreen work, in microseconds.
    pub frame_upload_p95_micros: usize,
    /// 95th percentile backend main render and present call, in microseconds.
    pub backend_present_p95_micros: usize,
    /// 95th percentile of each frame's time outside the listed non-overlapping stages.
    pub other_p95_micros: usize,
}

/// Metrics for one window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsSnapshot {
    /// Platform window identifier.
    pub window_id: u64,
    /// Successful presentations in the trailing one-second window, in milli-FPS.
    /// Idle time is included; this is never shared across windows.
    pub present_fps_milli: usize,
    /// Mean time from the first dirty edge to a submitted presentation, in microseconds.
    pub dirty_to_present_average_micros: usize,
    /// Maximum recorded dirty-to-present latency, in microseconds.
    pub dirty_to_present_max_micros: usize,
    /// Number of dirty-to-present samples recorded for this window.
    pub dirty_to_present_count: usize,
    /// Median recent drawn-frame duration, in microseconds.
    pub frame_duration_p50_micros: usize,
    /// 95th percentile recent drawn-frame duration, in microseconds.
    pub frame_duration_p95_micros: usize,
    /// 99th percentile recent drawn-frame duration, in microseconds.
    pub frame_duration_p99_micros: usize,
    /// Number of recent drawn-frame duration samples retained.
    pub frame_duration_sample_count: usize,
    /// Median recent interval between submitted presentations, in microseconds.
    pub present_interval_p50_micros: usize,
    /// 95th percentile recent interval between submitted presentations, in microseconds.
    pub present_interval_p95_micros: usize,
    /// 99th percentile recent interval between submitted presentations, in microseconds.
    pub present_interval_p99_micros: usize,
    /// Number of recent presentation-interval samples retained.
    pub present_interval_sample_count: usize,
    /// Logical drawable width in milli logical-pixels.
    pub logical_width_milli: usize,
    /// Logical drawable height in milli logical-pixels.
    pub logical_height_milli: usize,
    /// Current drawable width in physical pixels.
    pub physical_width_px: usize,
    /// Current drawable height in physical pixels.
    pub physical_height_px: usize,
    /// Current display scale factor in milli-units.
    pub scale_factor_milli: usize,
    /// Whether this window is the OS-active window.
    pub active: bool,
    /// Whether this window is minimized.
    pub minimized: bool,
    /// Whether this window is currently visible to the platform compositor.
    pub visible: bool,
    /// Redraw requests.
    pub request_redraw_count: usize,
    /// Drawn frames.
    pub draw_count: usize,
    /// Successful presentation submissions, including renderer-only animation frames.
    pub present_count: usize,
    /// UI frame decisions that submitted or queued a packet. A queued packet may not be presented.
    #[serde(default)]
    pub accepted_present_count: usize,
    /// Successful presentations that carried an active animation sample.
    pub animation_sampled_present_count: usize,
    /// Active-animation presentations whose combined animation sample changed from the previous one.
    pub animation_sample_changed_present_count: usize,
    /// Active-animation presentations whose combined animation sample matched the previous one.
    pub animation_sample_unchanged_present_count: usize,
    /// Median interval between successful presentations carrying an active animation sample.
    pub animation_sample_interval_p50_micros: usize,
    /// 95th percentile interval between active-animation presentations.
    pub animation_sample_interval_p95_micros: usize,
    /// 99th percentile interval between active-animation presentations.
    pub animation_sample_interval_p99_micros: usize,
    /// Maximum retained interval between active-animation presentations.
    pub animation_sample_interval_max_micros: usize,
    /// Number of recent active-animation presentation intervals retained.
    pub animation_sample_interval_sample_count: usize,
    /// Timing of compositor frames driven by time-dependent renderer extensions.
    pub extension_present: ExtensionPresentMetricsSnapshot,
    /// DWM pacing and active-presentation counters for this window.
    pub native_vsync: VSyncMetricsSnapshot,
    /// Backend readiness wake counts and queue delay, separate from DWM pacing.
    pub backend_ready: BackendReadyMetricsSnapshot,
    /// Submitted path-mask rasterizations, pixel-cache reuse and CPU pass-call timing.
    pub path_mask: PathMaskMetricsSnapshot,
    /// Skipped frame decisions.
    pub skip_count: usize,
    /// Skipped frame opportunities.
    pub skipped_frame_count: usize,
    /// Surface reconfigurations.
    pub gpu_surface_reconfigure_count: usize,
    /// Surface errors.
    pub gpu_surface_error_count: usize,
    /// Layout recomputes.
    pub layout_recompute_count: usize,
    /// Uploaded bytes.
    pub upload_bytes: usize,
}

/// A successful presentation that sampled an active visual animation.
#[derive(Clone, Copy, Debug)]
pub struct AnimationSample {
    /// Monotonically increasing sequence number within the window.
    pub sequence: u64,
    /// Time at which the successful presentation sample was recorded.
    pub presented_at: Instant,
    /// Whether the combined active-animation value changed from the previous sample.
    /// This is `None` when the window had no previous active-animation sample.
    pub changed_from_previous: Option<bool>,
    /// Windows pacing and active-present timings when this frame was initiated by a VSync event.
    pub presentation_timing: Option<AnimationPresentationTiming>,
}

/// Windows frame-pacing stages measured for one successful active-animation presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnimationPresentationTiming {
    /// Time spent waiting for DWM pacing or the inactive-window cadence.
    pub frame_pacing_wait: Duration,
    /// Time from enqueueing the VSync event until winit delivered it.
    pub vsync_event_queue_delay: Duration,
    /// Time from event delivery until this window began its active frame.
    pub window_dispatch_delay: Duration,
    /// Wall time from the active-frame start through successful backend presentation.
    pub active_present_duration: Duration,
    /// Compositor scene preparation before the submission-readiness stage.
    pub renderer_scene_prepare: Duration,
    /// Extension encoding within `renderer_scene_prepare`, measured on the GPU owner.
    /// This is host work and can include compute submission; it is not GPU execution time.
    pub renderer_extension_prepare: Duration,
    /// Time spent polling or waiting for frame submission resources.
    pub submission_prepare: Duration,
    /// Time spent synchronizing retained atlas and mesh resources.
    pub retained_resource_prepare: Duration,
    /// Frame construction, uploads, and offscreen passes before main presentation.
    pub frame_prepare_upload: Duration,
    /// Draw-step and render-plan preparation before backend uploads.
    pub command_prepare: Duration,
    /// Host time spent uploading per-frame geometry and uniforms.
    pub buffer_upload: Duration,
    /// Host time spent uploading retained atlas regions.
    pub atlas_upload: Duration,
    /// Host time spent recording and submitting offscreen passes.
    pub offscreen_render: Duration,
    /// Wall time inside the backend's main render and present operation.
    pub backend_present: Duration,
    /// Renderer bookkeeping after a successful backend present.
    pub renderer_post_present: Duration,
    /// Backend-specific host-side presentation stages when the backend reported them.
    pub backend_timings: Option<gfx_core::PresentTimings>,
}

/// Recent successful active-animation samples for one window.
#[derive(Clone, Debug)]
pub struct AnimationSamples {
    /// Sequence supplied to `animation_samples_since`.
    pub after_sequence: u64,
    /// Sequence of the newest recorded active-animation presentation.
    pub latest_sequence: u64,
    /// Whether one or more requested samples were evicted from the bounded history.
    pub history_overflowed: bool,
    /// Retained samples newer than `after_sequence`, in presentation order.
    pub samples: Vec<AnimationSample>,
}

/// Returns recent successful active-animation samples newer than `after_sequence`.
///
/// The bounded history retains at most 1,024 samples per window. Timestamps share the process
/// monotonic clock and describe successful presentation submission, not display scanout. Callers
/// that need strict continuity must reject a result whose `history_overflowed` field is true.
///
/// # Returns
///
/// Returns `None` when the window has no metrics entry or the metrics lock is poisoned.
pub fn animation_samples_since(window_id: u64, after_sequence: u64) -> Option<AnimationSamples> {
    let shared_metrics = shared_metrics();
    let window_metrics = shared_metrics.window_metrics.lock().ok()?;
    let metrics = window_metrics.get(&window_id)?;
    let latest_sequence = metrics.animation_sampled_present_count;
    let first_retained_sequence = metrics.animation_sample_history.front().map_or_else(
        || latest_sequence.saturating_add(1),
        |(sequence, _, _, _)| *sequence,
    );

    Some(AnimationSamples {
        after_sequence,
        latest_sequence,
        history_overflowed: after_sequence.saturating_add(1) < first_retained_sequence,
        samples: metrics
            .animation_sample_history
            .iter()
            .filter(|(sequence, _, _, _)| *sequence > after_sequence)
            .map(
                |(sequence, presented_at, changed_from_previous, presentation_timing)| {
                    AnimationSample {
                        sequence: *sequence,
                        presented_at: *presented_at,
                        changed_from_previous: *changed_from_previous,
                        presentation_timing: *presentation_timing,
                    }
                },
            )
            .collect(),
    })
}

/// Returns the number of successful presentations for this window in the trailing second.
/// This is a passive read: no timer, renderer work, or App-global dependency is installed.
/// Returns None if the window has no metrics entry.
pub fn recent_present_fps(window_id: crate::WindowId) -> Option<usize> {
    let windows = shared_metrics().window_metrics.lock().ok()?;
    Some(
        windows
            .get(&window_id.as_u64())?
            .recent_present_count(Instant::now()),
    )
}

/// Returns the metrics of one open GPUI window, addressed by its WindowId.
/// A WindowHandle's window_id() can be used directly. Reading never schedules a
/// frame, visits application views, or installs a global dependency.
pub fn snapshot_for_window(window_id: crate::WindowId) -> Option<MetricsSnapshot> {
    let windows = shared_metrics().window_metrics.lock().ok()?;
    let metrics = windows.get(&window_id.as_u64())?;
    Some(snapshot_window(window_id.as_u64(), metrics, Instant::now()))
}

/// Returns a point-in-time snapshot of all open windows, including hidden/minimized ones.
/// Window roles and parent/child relationships are independent of metrics identity.
/// This does not scan allocator/image/renderer state.
pub fn snapshot() -> Vec<MetricsSnapshot> {
    shared_metrics()
        .window_metrics
        .lock()
        .map(|windows| {
            let now = Instant::now();
            windows
                .iter()
                .map(|(&id, metrics)| snapshot_window(id, metrics, now))
                .collect()
        })
        .unwrap_or_default()
}

fn snapshot_window(window_id: u64, metrics: &WindowMetrics, now: Instant) -> MetricsSnapshot {
    let present_fps_milli = metrics.recent_present_count(now).saturating_mul(1000);
    let dirty_to_present_average_micros = if metrics.dirty_to_present_count == 0 {
        0
    } else {
        metrics.dirty_to_present_total_micros / metrics.dirty_to_present_count
    };
    let frame_duration = metrics.frame_duration_samples.percentiles();
    let present_interval = metrics.present_interval_samples.percentiles();
    let animation_sample_interval = metrics.animation_sample_interval_samples.percentiles();
    let extension_total = metrics.extension_present_total_samples.percentiles();
    let extension_present = ExtensionPresentMetricsSnapshot {
        sample_count: extension_total.count,
        total_p95_micros: extension_total.p95_micros as usize,
        scene_prepare_p95_micros: metrics
            .extension_scene_prepare_samples
            .percentiles()
            .p95_micros as usize,
        extension_prepare_p95_micros: metrics.extension_prepare_samples.percentiles().p95_micros
            as usize,
        submission_prepare_p95_micros: metrics
            .extension_submission_prepare_samples
            .percentiles()
            .p95_micros as usize,
        retained_prepare_p95_micros: metrics
            .extension_retained_prepare_samples
            .percentiles()
            .p95_micros as usize,
        frame_upload_p95_micros: metrics
            .extension_frame_upload_samples
            .percentiles()
            .p95_micros as usize,
        backend_present_p95_micros: metrics
            .extension_backend_present_samples
            .percentiles()
            .p95_micros as usize,
        other_p95_micros: metrics.extension_other_samples.percentiles().p95_micros as usize,
    };
    MetricsSnapshot {
        window_id,
        present_fps_milli,
        dirty_to_present_average_micros: dirty_to_present_average_micros as usize,
        dirty_to_present_max_micros: metrics.dirty_to_present_max_micros as usize,
        dirty_to_present_count: metrics.dirty_to_present_count as usize,
        frame_duration_p50_micros: frame_duration.p50_micros as usize,
        frame_duration_p95_micros: frame_duration.p95_micros as usize,
        frame_duration_p99_micros: frame_duration.p99_micros as usize,
        frame_duration_sample_count: frame_duration.count,
        present_interval_p50_micros: present_interval.p50_micros as usize,
        present_interval_p95_micros: present_interval.p95_micros as usize,
        present_interval_p99_micros: present_interval.p99_micros as usize,
        present_interval_sample_count: present_interval.count,
        animation_sampled_present_count: metrics.animation_sampled_present_count as usize,
        animation_sample_changed_present_count: metrics.animation_sample_changed_present_count
            as usize,
        animation_sample_unchanged_present_count: metrics.animation_sample_unchanged_present_count
            as usize,
        animation_sample_interval_p50_micros: animation_sample_interval.p50_micros as usize,
        animation_sample_interval_p95_micros: animation_sample_interval.p95_micros as usize,
        animation_sample_interval_p99_micros: animation_sample_interval.p99_micros as usize,
        animation_sample_interval_max_micros: metrics.animation_sample_interval_samples.max_micros()
            as usize,
        animation_sample_interval_sample_count: animation_sample_interval.count,
        extension_present,
        native_vsync: native_vsync::snapshot(metrics),
        backend_ready: backend_ready::snapshot(metrics),
        path_mask: metrics.path_mask.snapshot(),
        logical_width_milli: metrics.logical_width_milli as usize,
        logical_height_milli: metrics.logical_height_milli as usize,
        physical_width_px: metrics.physical_width_px as usize,
        physical_height_px: metrics.physical_height_px as usize,
        scale_factor_milli: metrics.scale_factor_milli as usize,
        active: metrics.active,
        minimized: metrics.minimized,
        visible: metrics.visible,
        request_redraw_count: metrics.request_redraw_count as usize,
        draw_count: metrics.draw_count as usize,
        present_count: metrics.present_count as usize,
        accepted_present_count: metrics.accepted_present_count as usize,
        skip_count: metrics.skip_count as usize,
        skipped_frame_count: metrics.skipped_frame_count as usize,
        gpu_surface_reconfigure_count: metrics.gpu_surface_reconfigure_count as usize,
        gpu_surface_error_count: metrics.gpu_surface_error_count as usize,
        layout_recompute_count: metrics.layout_recompute_count as usize,
        upload_bytes: metrics.upload_bytes as usize,
    }
}

/// A registration is owned by one Window, including while native construction is in flight.
/// On destruction, all window-local samples are dropped and late backend callbacks can no
/// longer recreate the retired entry. Application roles are not encoded in the table.
pub(crate) struct WindowMetricsRegistration {
    window_id: u64,
}

impl WindowMetricsRegistration {
    pub(crate) fn new(window_id: u64) -> Self {
        if let Ok(mut windows) = shared_metrics().window_metrics.lock() {
            windows.insert(window_id, WindowMetrics::default());
        }
        Self { window_id }
    }
}

impl Drop for WindowMetricsRegistration {
    fn drop(&mut self) {
        if let Ok(mut windows) = shared_metrics().window_metrics.lock() {
            windows.remove(&self.window_id);
        }
    }
}

pub(crate) fn record_extension_present(window_id: u64, timing: crate::ActivePresentationTiming) {
    let total = timing.frame_started_at.elapsed();
    let measured = timing.renderer_scene_prepare
        + timing.submission_prepare
        + timing.retained_resource_prepare
        + timing.frame_prepare_upload
        + timing.backend_present;
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.extension_present_total_samples.record(total);
        metrics
            .extension_scene_prepare_samples
            .record(timing.renderer_scene_prepare);
        metrics
            .extension_prepare_samples
            .record(timing.renderer_extension_prepare);
        metrics
            .extension_submission_prepare_samples
            .record(timing.submission_prepare);
        metrics
            .extension_retained_prepare_samples
            .record(timing.retained_resource_prepare);
        metrics
            .extension_frame_upload_samples
            .record(timing.frame_prepare_upload);
        metrics
            .extension_backend_present_samples
            .record(timing.backend_present);
        metrics
            .extension_other_samples
            .record(total.saturating_sub(measured));
    }
}

/// Per-window frame accounting for one frame decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameDisposition {
    /// Whether the frame produced freshly drawn scene content.
    pub drew_frame: bool,
    /// End-to-end duration of this platform frame callback when it drew fresh scene content.
    pub frame_duration: Option<Duration>,
    /// Whether the UI frame decision submitted or queued visible content for presentation.
    /// This is not a confirmed native submission; renderer-owned counting is separate.
    pub presented_frame: bool,
    /// Whether the frame decision skipped visible work entirely.
    pub skipped_frame: bool,
}

/// Records that a specific window requested a redraw.
pub fn record_redraw_request(window_id: u64) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.request_redraw_count = metrics.request_redraw_count.saturating_add(1);
    }
}

/// Records the disposition of a specific window frame.
pub fn record_frame_disposition(window_id: u64, disposition: FrameDisposition) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        if disposition.drew_frame {
            metrics.draw_count = metrics.draw_count.saturating_add(1);
            if let Some(frame_duration) = disposition.frame_duration {
                metrics.frame_duration_samples.record(frame_duration);
            }
        }
        if disposition.presented_frame {
            metrics.accepted_present_count = metrics.accepted_present_count.saturating_add(1);
        }
        if disposition.skipped_frame {
            metrics.skip_count = metrics.skip_count.saturating_add(1);
            metrics.skipped_frame_count = metrics.skipped_frame_count.saturating_add(1);
        }
    }
}

/// Reports a successful Nova submission at the renderer boundary, including native
/// compositor-only frames and direct scroll presentations. Never called for a queued packet.
pub(crate) fn record_native_present(window_id: u64) {
    if let Ok(mut windows) = shared_metrics().window_metrics.lock()
        && let Some(metrics) = windows.get_mut(&window_id)
    {
        metrics.native_present_source = true;
        metrics.record_successful_present(Instant::now());
    }
}

/// Synchronous platform renderers that do not publish native submission reports can
/// count a Submitted result here. Nova reports before returning Submitted, or later
/// after Queued, so this fallback must never count the same native frame a second time.
pub(crate) fn record_synchronous_present(window_id: u64) {
    if let Ok(mut windows) = shared_metrics().window_metrics.lock()
        && let Some(metrics) = windows.get_mut(&window_id)
        && !metrics.native_present_source
    {
        metrics.record_successful_present(Instant::now());
    }
}

/// Records the combined active-animation sample carried by a successful presentation.
pub(crate) fn record_animation_sample(
    window_id: u64,
    sample_hash: u64,
    presentation_timing: Option<crate::ActivePresentationTiming>,
    backend_timings: Option<gfx_core::PresentTimings>,
) {
    let now = Instant::now();
    let presentation_timing =
        (presentation_timing.is_some() || backend_timings.is_some()).then(|| {
            let timing = presentation_timing;
            AnimationPresentationTiming {
                frame_pacing_wait: timing.map_or(Duration::ZERO, |timing| timing.frame_pacing_wait),
                vsync_event_queue_delay: timing
                    .map_or(Duration::ZERO, |timing| timing.vsync_event_queue_delay),
                window_dispatch_delay: timing
                    .map_or(Duration::ZERO, |timing| timing.window_dispatch_delay),
                active_present_duration: timing.map_or(Duration::ZERO, |timing| {
                    now.saturating_duration_since(timing.frame_started_at)
                }),
                renderer_scene_prepare: timing
                    .map_or(Duration::ZERO, |timing| timing.renderer_scene_prepare),
                renderer_extension_prepare: timing
                    .map_or(Duration::ZERO, |timing| timing.renderer_extension_prepare),
                submission_prepare: timing
                    .map_or(Duration::ZERO, |timing| timing.submission_prepare),
                retained_resource_prepare: timing
                    .map_or(Duration::ZERO, |timing| timing.retained_resource_prepare),
                frame_prepare_upload: timing
                    .map_or(Duration::ZERO, |timing| timing.frame_prepare_upload),
                command_prepare: timing.map_or(Duration::ZERO, |timing| timing.command_prepare),
                buffer_upload: timing.map_or(Duration::ZERO, |timing| timing.buffer_upload),
                atlas_upload: timing.map_or(Duration::ZERO, |timing| timing.atlas_upload),
                offscreen_render: timing.map_or(Duration::ZERO, |timing| timing.offscreen_render),
                backend_present: timing.map_or(Duration::ZERO, |timing| timing.backend_present),
                renderer_post_present: timing
                    .map_or(Duration::ZERO, |timing| timing.renderer_post_present),
                backend_timings,
            }
        });
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        let sequence = metrics.animation_sampled_present_count.saturating_add(1);
        let changed_from_previous = metrics
            .last_animation_sample_hash
            .map(|previous_hash| previous_hash != sample_hash);
        metrics.animation_sampled_present_count = sequence;

        if let Some(previous_at) = metrics.last_animation_sample_at.replace(now) {
            let interval = now.saturating_duration_since(previous_at);
            metrics.animation_sample_interval_samples.record(interval);

            if changed_from_previous == Some(false) {
                metrics.animation_sample_unchanged_present_count = metrics
                    .animation_sample_unchanged_present_count
                    .saturating_add(1);
            } else {
                metrics.animation_sample_changed_present_count = metrics
                    .animation_sample_changed_present_count
                    .saturating_add(1);
            }
        }
        metrics.last_animation_sample_hash = Some(sample_hash);
        if metrics.animation_sample_history.len()
            == super::store::WINDOW_ANIMATION_SAMPLE_HISTORY_CAPACITY
        {
            metrics.animation_sample_history.pop_front();
        }
        metrics.animation_sample_history.push_back((
            sequence,
            now,
            changed_from_previous,
            presentation_timing,
        ));
    }
}

/// Records one end-to-end latency sample from the first dirty edge to a submitted presentation.
pub fn record_dirty_to_present(window_id: u64, duration: Duration) {
    let micros = duration.as_micros().min(u64::MAX as u128) as u64;
    let shared = shared_metrics();
    shared
        .dirty_to_present_total_micros
        .fetch_add(micros, Ordering::Relaxed);
    shared
        .dirty_to_present_count
        .fetch_add(1, Ordering::Relaxed);
    shared
        .dirty_to_present_max_micros
        .fetch_max(micros, Ordering::Relaxed);

    if let Ok(mut window_metrics) = shared.window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.dirty_to_present_total_micros =
            metrics.dirty_to_present_total_micros.saturating_add(micros);
        metrics.dirty_to_present_count = metrics.dirty_to_present_count.saturating_add(1);
        metrics.dirty_to_present_max_micros = metrics.dirty_to_present_max_micros.max(micros);
    }
}

/// Records current per-window geometry and activation state.
pub fn record_runtime_state(
    window_id: u64,
    logical_width: f32,
    logical_height: f32,
    scale_factor: f32,
    active: bool,
    minimized: bool,
    visible: bool,
) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        if metrics.visible != visible || metrics.minimized != minimized || metrics.active != active
        {
            metrics.last_animation_sample_at = None;
            metrics.last_animation_sample_hash = None;
        }
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let logical_width = logical_width.max(0.0);
        let logical_height = logical_height.max(0.0);

        metrics.logical_width_milli = (logical_width * 1000.0).round() as u64;
        metrics.logical_height_milli = (logical_height * 1000.0).round() as u64;
        metrics.physical_width_px = (logical_width * scale_factor).round() as u64;
        metrics.physical_height_px = (logical_height * scale_factor).round() as u64;
        metrics.scale_factor_milli = (scale_factor * 1000.0).round() as u64;
        metrics.active = active;
        if metrics.visible != visible || metrics.minimized != minimized {
            metrics.reset_present_timing();
        }
        metrics.minimized = minimized;
        metrics.visible = visible;
    }
}

/// Records a platform visibility transition for one window.
///
/// Hiding starts a new presentation timing epoch. The first frame after becoming visible establishes
/// a fresh baseline instead of being compared with the last pre-hide presentation.
pub fn record_visibility(window_id: u64, visible: bool) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        if metrics.visible != visible {
            metrics.visible = visible;
            metrics.reset_present_timing();
            metrics.last_animation_sample_at = None;
            metrics.last_animation_sample_hash = None;
        }
    }
}

/// Records per-window gpu surface diagnostics.
pub fn record_gpu_surface_metrics(
    window_id: u64,
    surface_reconfigure_count: usize,
    surface_error_count: usize,
) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.gpu_surface_reconfigure_count = surface_reconfigure_count as u64;
        metrics.gpu_surface_error_count = surface_error_count as u64;
    }
}

/// Records a layout recompute for a specific window.
pub fn record_layout_recompute(window_id: u64) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.layout_recompute_count = metrics.layout_recompute_count.saturating_add(1);
    }
}

/// Records bytes uploaded for a specific window during the latest renderer submission.
pub fn record_upload_bytes(window_id: u64, bytes: usize) {
    if let Ok(mut window_metrics) = shared_metrics().window_metrics.lock() {
        let Some(metrics) = window_metrics.get_mut(&window_id) else {
            return;
        };
        metrics.upload_bytes = bytes as u64;
    }
}

#[doc(hidden)]
pub use native_vsync::{
    record_active_presentation_retry, record_native_vsync_wake, record_present_attempt,
};
