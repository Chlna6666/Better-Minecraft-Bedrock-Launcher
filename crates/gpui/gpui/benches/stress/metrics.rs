use super::{Config, Page, Timing, Unit, Workload};
use gpui::{
    Window,
    diagnostics::{
        gpu_owner::{self, GpuOwnerJobOutcome},
        performance_metrics::{self, PerformanceMetricsSnapshot},
        process_memory, text,
    },
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Distribution {
    pub n: usize,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub max: u64,
}

pub fn distribution(data: impl Iterator<Item = u64>) -> Distribution {
    let mut values: Vec<_> = data.collect();
    values.sort_unstable();
    let n = values.len();
    if n == 0 {
        return Distribution::default();
    }
    let at = |p: usize| values[(n * p).div_ceil(100) - 1];
    Distribution {
        n,
        p50: at(50),
        p95: at(95),
        p99: at(99),
        max: at(100),
    }
}

#[derive(Serialize, Deserialize)]
pub struct Frame {
    pub build_us: u64,
    layout_us: Option<u64>,
    prepaint_us: Option<u64>,
    paint_us: Option<u64>,
    finish_us: Option<u64>,
    nodes: usize,
    primitives: usize,
    batches: usize,
    hits: usize,
    reuses: usize,
    misses: usize,
}

fn us(d: Duration) -> u64 {
    d.as_micros() as u64
}

impl Frame {
    fn read(s: &PerformanceMetricsSnapshot) -> Option<Self> {
        Some(Self {
            build_us: us(s.frame_build_time?),
            layout_us: s.frame_layout_time.map(us),
            prepaint_us: s.frame_prepaint_time.map(us),
            paint_us: s.frame_paint_time.map(us),
            finish_us: s.frame_scene_finish_time.map(us),
            nodes: s.layout_nodes,
            primitives: s.scene_primitives,
            batches: s.scene_batches,
            hits: s.text_layout_hits,
            reuses: s.text_layout_reuses,
            misses: s.text_layout_misses,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Submission {
    end_us: u64,
    pub owner_us: u64,
    wait_us: u64,
    queue_us: Option<u64>,
    #[serde(default)]
    dirty_to_submit_us: Option<u64>,
    extension_us: u64,
    backend_us: u64,
    pack_us: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Owner {
    #[serde(skip)]
    cursor: Option<(u64, u64)>,
    lost_jobs: u64,
    deferred: usize,
    failures: usize,
    submissions: Vec<Submission>,
    #[serde(default)]
    completed_main_pass_ns: Vec<u64>,
}

impl Owner {
    fn start(&mut self, id: u64) {
        self.cursor = gpu_owner::metrics_snapshot()
            .windows
            .into_iter()
            .find(|owner| owner.window_id == Some(id))
            .map(|owner| (owner.owner_id, owner.completed_jobs));
    }

    fn collect(&mut self) {
        let Some((id, last)) = &mut self.cursor else {
            return;
        };
        for job in gpu_owner::samples_since(*id, *last) {
            self.lost_jobs += job.job_id.saturating_sub(*last + 1);
            *last = job.job_id;
            if let Some(ns) = job.completed_main_pass_ns {
                self.completed_main_pass_ns.push(ns);
            }
            match job.outcome {
                GpuOwnerJobOutcome::Control => {}
                GpuOwnerJobOutcome::Failed => self.failures += 1,
                GpuOwnerJobOutcome::Deferred => self.deferred += 1,
                GpuOwnerJobOutcome::Submitted => {
                    let p = job.phases;
                    self.submissions.push(Submission {
                        end_us: job.completed_at_us,
                        owner_us: job.owner_job_duration_us,
                        wait_us: job.owner_blocking_wait_us,
                        queue_us: job.queue_wait_us,
                        dirty_to_submit_us: job.dirty_to_submit_us,
                        extension_us: p.extension_prepare_us
                            + p.extension_scene_prepare_us
                            + p.extension_camera_cull_us
                            + p.extension_resource_sync_us
                            + p.extension_batch_build_us
                            + p.extension_buffer_encode_us
                            + p.extension_command_encode_us,
                        backend_us: p.backend_submit_us,
                        pack_us: p.pack_scene_us,
                    });
                }
            }
        }
    }
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
struct TextCalls {
    shape: u64,
    rasterize: u64,
    bounds: u64,
    shape_us: u64,
    lock_us: u64,
}

impl TextCalls {
    fn read() -> Self {
        let mut counts = Self::default();
        for row in text::snapshot() {
            match row.operation {
                text::TextOperation::Shape => {
                    counts.shape += row.calls;
                    counts.shape_us += row.method_total_us;
                    counts.lock_us += row.lock_wait_total_us;
                }
                text::TextOperation::Rasterize => counts.rasterize += row.calls,
                text::TextOperation::RasterBounds => counts.bounds += row.calls,
            }
        }
        counts
    }

    fn since(self, before: Self) -> Self {
        Self {
            shape: self.shape - before.shape,
            rasterize: self.rasterize - before.rasterize,
            bounds: self.bounds - before.bounds,
            shape_us: self.shape_us - before.shape_us,
            lock_us: self.lock_us - before.lock_us,
        }
    }
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Conditions {
    schema: u32,
    backend: String,
    adapter: String,
    mode: String,
    viewport: [usize; 3],
    load: usize,
    refresh_ns: Option<u64>,
    timing: Timing,
    #[serde(default)]
    retained_reference: bool,
    #[serde(default)]
    retained_dirty_hud: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<crate::local_updates::Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    siblings: Option<crate::siblings::Options>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_oracle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blur: Option<crate::local_blur::Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    motion: Option<crate::motion_blur::Options>,
}

#[derive(Serialize, Deserialize)]
struct Interval {
    end_ms: u64,
    presents: usize,
    fps: f64,
    #[serde(flatten)]
    memory: Memory,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Memory {
    pub working_set_bytes: Option<u64>,
    pub private_bytes: Option<u64>,
    pub peak_working_set_bytes: Option<u64>,
    pub peak_private_bytes: Option<u64>,
    pub gpu_estimated_bytes: usize,
    pub peak_gpu_estimated_bytes: usize,
    pub atlas_bytes: usize,
    pub atlas_live_keys: usize,
    pub render_image_cpu_bytes: usize,
    #[serde(default)]
    pub frame_storage_bytes: usize,
    #[serde(default)]
    pub peak_frame_storage_bytes: usize,
    #[serde(default)]
    pub element_arena_bytes: usize,
    #[serde(default)]
    pub peak_element_arena_bytes: usize,
    pub memory_samples: usize,
    start_working_set_bytes: Option<u64>,
    start_private_bytes: Option<u64>,
    start_gpu_estimated_bytes: usize,
}

impl Memory {
    fn sample(&mut self, s: &PerformanceMetricsSnapshot, window: &Window) -> anyhow::Result<()> {
        // These capacities overlap process memory. Do not add them to working set.
        let frame = window.frame_storage_snapshot();
        self.frame_storage_bytes = frame.operation_bytes + frame.primitive_bytes
            + frame.descriptor_bytes + frame.hitbox_bytes;
        self.peak_frame_storage_bytes = self.peak_frame_storage_bytes.max(self.frame_storage_bytes);
        self.element_arena_bytes = frame.element_arena_bytes;
        self.peak_element_arena_bytes = self.peak_element_arena_bytes.max(frame.element_arena_bytes);
        let process = process_memory::snapshot()?;
        self.working_set_bytes = process.map(|p| p.working_set_bytes);
        self.private_bytes = process.map(|p| p.private_bytes);
        self.gpu_estimated_bytes = s.gpu_estimated_total_retained_bytes;
        self.atlas_bytes = s.atlas_monochrome_bytes + s.atlas_polychrome_bytes;
        self.atlas_live_keys = s.atlas_live_keys;
        self.render_image_cpu_bytes = s.render_image_cpu_bytes;
        if self.memory_samples == 0 {
            self.start_working_set_bytes = self.working_set_bytes;
            self.start_private_bytes = self.private_bytes;
            self.start_gpu_estimated_bytes = self.gpu_estimated_bytes;
        }
        self.memory_samples += 1;
        self.peak_working_set_bytes = self.peak_working_set_bytes.max(self.working_set_bytes);
        self.peak_private_bytes = self.peak_private_bytes.max(self.private_bytes);
        self.peak_gpu_estimated_bytes = self.peak_gpu_estimated_bytes.max(self.gpu_estimated_bytes);
        Ok(())
    }

    pub fn working_set_change(&self) -> Option<f64> {
        Some((self.working_set_bytes? as f64 - self.start_working_set_bytes? as f64) / 1048576.)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Report {
    pub pages: Vec<Measurement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_cycle: Vec<MemoryCyclePoint>,
}

#[derive(Serialize, Deserialize)]
pub struct MemoryCyclePoint {
    pub stage: usize,
    pub page: Page,
    pub point: String,
    pub snapshot: gpui::GpuiMemorySnapshot,
}

#[derive(Serialize, Deserialize)]
pub struct Measurement {
    pub page: Page,
    conditions: Conditions,
    pub samples: usize,
    pub elapsed_ms: u64,
    intervals: Vec<Interval>,
    pub submitted_fps: f64,
    pub vsync_wakes: usize,
    pub vsync_refresh_us: usize,
    pub vsync_interval_us: usize,
    #[serde(default)]
    pub backend_ready_wakes: usize,
    pub build_us: Distribution,
    pub layout_us: Distribution,
    prepaint_us: Distribution,
    pub paint_us: Distribution,
    finish_us: Distribution,
    pub owner_us: Distribution,
    #[serde(default)]
    pub gpu_main_pass_us: Distribution,
    pub backend_submit_us: Distribution,
    pub scene_pack_us: Distribution,
    pub owner_wait_us: Distribution,
    #[serde(default)]
    pub owner_queue_us: Distribution,
    #[serde(default)]
    pub dirty_to_submit_us: Distribution,
    pub interval_us: Distribution,
    pub extension_us: Distribution,
    pub over_budget: bool,
    pub invalid: Vec<String>,
    pub regression_pct: Option<f64>,
    pub late_intervals: usize,
    pub presents: usize,
    pub peak_nodes: usize,
    pub peak_primitives: usize,
    pub text_hit_pct: Option<f64>,
    native: TextCalls,
    pub rows_built: usize,
    pub scroll_distance_px: f32,
    pub full_rows_built: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retained_work: Option<crate::retained::Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_work: Option<crate::local_updates::Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sibling_work: Option<crate::siblings::Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) blur_work: Option<crate::local_blur::Stats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) motion_work: Option<crate::motion_blur::Report>,
    pub full_scroll_distance_px: f32,
    pub camera_samples: usize,
    pub changed_animation_samples: usize,
    #[serde(flatten)]
    pub memory: Memory,
    pub image_replacements: usize,
    peak_encoded_primitives: usize,
    pub peak_encoded_quads: usize,
    quad_upload_peak_bytes: usize,
    path_upload_peak_bytes: usize,
    pub atlas_upload_bytes: u64,
    pub image_drops: usize,
    pub upload_peak_bytes: usize,
    pub image_atlas_bytes: usize,
    pub image_upload_peak_bytes: usize,
    pub text_misses: usize,
    pub frames: Vec<Frame>,
    owner: Owner,
}

impl Measurement {
    pub fn backend(&self) -> &str {
        &self.conditions.backend
    }

    pub fn recent_costs(&self) -> Vec<u64> {
        if self.page.presentation_only() {
            self.owner
                .submissions
                .iter()
                .rev()
                .take(120)
                .map(|s| s.owner_us)
                .collect()
        } else {
            self.frames
                .iter()
                .rev()
                .take(120)
                .map(|s| s.build_us)
                .collect()
        }
    }

    pub fn cost(&self) -> Distribution {
        if self.page.presentation_only() {
            self.owner_us
        } else {
            self.build_us
        }
    }

    pub fn status(&self) -> &'static str {
        if !self.invalid.is_empty() {
            "无效"
        } else if self.regression_pct.is_some_and(|v| v > 10.) {
            "回退"
        } else if self.conditions.refresh_ns.is_none() {
            "刷新率未知"
        } else if self.over_budget {
            "超出预算"
        } else {
            "达标"
        }
    }
}

impl Report {
    pub fn get(&self, page: Page) -> Option<&Measurement> {
        self.pages.iter().find(|r| r.page == page)
    }

    pub fn push(&mut self, mut result: Measurement, config: &Config) {
        if let Some(baseline) = &config.baseline {
            if let Some(old) = baseline.get(result.page)
                && old.conditions == result.conditions
                && old.invalid.is_empty()
                && old.cost().p95 > 0
                && result.invalid.is_empty()
            {
                result.regression_pct =
                    Some((result.cost().p95 as f64 / old.cost().p95 as f64 - 1.) * 100.);
            } else {
                result
                    .invalid
                    .push("baseline unavailable, invalid or conditions differ".into());
            }
        }
        println!(
            "{} {} | VSync {} Hz | {:.1} submitted fps | {} presents in {:.2}s | build p95 {} us (n={}) | owner p95 {} us (n={}) | GPU main pass p95 {} (n={}) | dirty to submit p95 {} (n={}) | interval p99 {} us | virtual rows {} full rows {} camera {} animation {} | {} {}",
            result.page.key(),
            result.status(),
            result
                .conditions
                .refresh_ns
                .map_or_else(|| "unknown".into(), |ns| format!("{:.2}", 1e9 / ns as f64)),
            result.submitted_fps,
            result.presents,
            result.elapsed_ms as f64 / 1000.,
            result.build_us.p95,
            result.build_us.n,
            result.owner_us.p95,
            result.owner_us.n,
            if result.gpu_main_pass_us.n == 0 {
                "n/a".to_string()
            } else {
                format!("{} us", result.gpu_main_pass_us.p95)
            },
            result.gpu_main_pass_us.n,
            if result.dirty_to_submit_us.n == 0 {
                "n/a".to_string()
            } else {
                format!("{} us", result.dirty_to_submit_us.p95)
            },
            result.dirty_to_submit_us.n,
            result.interval_us.p99,
            result.rows_built,
            result.full_rows_built,
            result.camera_samples,
            result.changed_animation_samples,
            result
                .regression_pct
                .map_or_else(String::new, |n| format!("vs base {n:+.1}%")),
            result.invalid.join(", ")
        );
        // The interactive overview only needs summaries and the last chart.
        if config.output.is_none() {
            result
                .frames
                .drain(..result.frames.len().saturating_sub(120));
            result.frames.shrink_to_fit();
            result.owner.completed_main_pass_ns = Vec::new();
            let jobs = &mut result.owner.submissions;
            jobs.drain(..jobs.len().saturating_sub(120));
            jobs.shrink_to_fit();
        }
        if !config.memory_cycle {
            self.pages.retain(|r| r.page != result.page);
        }
        self.pages.push(result);
    }

    pub fn passed(&self, strict: bool) -> bool {
        !self.pages.is_empty()
            && self.pages.iter().all(|r| {
                r.invalid.is_empty()
                    && !r.regression_pct.is_some_and(|n| n > 10.)
                    && (!strict || (r.conditions.refresh_ns.is_some() && !r.over_budget))
            })
    }
}

fn presents(s: &PerformanceMetricsSnapshot) -> usize {
    s.direct_present_count + s.retained_present_count
}

// Cadenced diagnostic draws exercise several successive retained commits.
fn required_scene_checks(config: &Config, samples: usize) -> usize {
    if config.verify_local_every == 1 { samples } else { (samples / config.verify_local_every).max(2) }
}

fn viewport(s: &PerformanceMetricsSnapshot) -> [usize; 3] {
    s.window_metrics.first().map_or([0; 3], |w| {
        [
            w.physical_width_px,
            w.physical_height_px,
            w.scale_factor_milli,
        ]
    })
}

pub struct Run {
    pub step: usize,
    pub samples: usize,
    pub frames: Vec<Frame>,
    pub snapshot: PerformanceMetricsSnapshot,
    pub memory: Memory,
    last_memory_sample: Duration,
    replacements: usize,
    peak_encoded: usize,
    peak_quads: usize,
    peak_paths: usize,
    pub peak_encoded_quads: usize,
    owner: Owner,
    started: Instant,
    elapsed: Duration,
    intervals: Vec<Interval>,
    previous_presents: usize,
    last_hud: Instant,
    before: Option<PerformanceMetricsSnapshot>,
    native: TextCalls,
    rows: usize,
    full_rows: usize,
    retained_before: crate::retained::Counts,
    blur: crate::local_blur::Stats,
    scroll_y: f32,
    full_scroll_y: f32,
    cameras: usize,
    scroll_distance: f32,
    full_scroll_distance: f32,
    peak_upload: usize,
    image_upload: usize,
    resized: bool,
    refresh: Option<Duration>,
    initialized: bool,
}

impl Run {
    pub fn new(config: &Config) -> Self {
        Self {
            step: 0,
            samples: 0,
            frames: Vec::with_capacity(match config.timing.unit {
                Unit::Frames => config.timing.samples,
                Unit::Seconds => 0,
            }),
            snapshot: Default::default(),
            memory: Memory::default(),
            last_memory_sample: Duration::ZERO,
            replacements: 0,
            peak_encoded: 0,
            peak_quads: 0,
            peak_paths: 0,
            peak_encoded_quads: 0,
            owner: Owner::default(),
            started: Instant::now(),
            elapsed: Duration::ZERO,
            intervals: Vec::new(),
            previous_presents: 0,
            last_hud: Instant::now(),
            before: None,
            native: TextCalls::default(),
            rows: 0,
            full_rows: 0,
            retained_before: Default::default(),
            blur: Default::default(),
            scroll_y: 0.,
            full_scroll_y: 0.,
            cameras: 0,
            scroll_distance: 0.,
            full_scroll_distance: 0.,
            peak_upload: 0,
            image_upload: 0,
            resized: false,
            refresh: None,
            initialized: false,
        }
    }

    pub fn hud_due(&mut self) -> bool {
        if self.last_hud.elapsed() < Duration::from_millis(200) {
            return false;
        }
        self.last_hud = Instant::now();
        true
    }

    pub fn warming_up(&self) -> bool {
        self.before.is_none()
    }

    pub fn progress(&self, timing: Timing) -> f64 {
        timing.measure(
            if self.warming_up() {
                self.step
            } else {
                self.samples
            },
            self.elapsed,
        )
    }

    pub fn complete(&self, timing: Timing) -> bool {
        self.samples >= 2 && self.progress(timing) >= timing.samples as f64
    }

    pub fn observe(
        &mut self,
        page: Page,
        config: &Config,
        workload: &Workload,
        window: &Window,
        refresh: Option<Duration>,
    ) -> anyhow::Result<()> {
        let mut s = performance_metrics::snapshot();
        // Windows can draw several UI frames before the first packet binds the GPU owner.
        // Don't let initialization count toward the warmup or an explicitly zero-warmup run.
        let window_id = window.window_handle().window_id().as_u64();
        // Backend metrics can also contain a separate entry for the native surface ID.
        s.window_metrics.retain(|w| w.window_id == window_id);
        if !self.initialized {
            if presents(&s) == 0 || viewport(&s)[0] == 0 {
                return Ok(());
            }
            self.owner.start(window_id);
            if self.owner.cursor.is_none() {
                return Ok(());
            }
            self.started = Instant::now();
        }
        let drew = s.draw_count > self.snapshot.draw_count;
        let new = if page.presentation_only() {
            presents(&s).saturating_sub(presents(&self.snapshot))
        } else {
            usize::from(drew)
        };
        if self.initialized {
            self.step += new;
            if new != 0 {
                self.elapsed = self.started.elapsed();
            }
        }
        self.initialized = true;
        if let Some(before) = &self.before {
            self.samples += new;
            if page.blur() {
                self.blur.observe(&s);
            }
            if drew && let Some(frame) = Frame::read(&s) {
                self.frames.push(frame);
            }
            self.peak_upload = self.peak_upload.max(s.upload_bytes);
            self.image_upload = self.image_upload.max(s.poly_sprite_upload_bytes);
            self.peak_encoded = self.peak_encoded.max(s.encoded_scene_primitives);
            self.peak_quads = self.peak_quads.max(s.quad_upload_bytes);
            self.peak_paths = self.peak_paths.max(s.path_upload_bytes);
            self.peak_encoded_quads = self.peak_encoded_quads.max(s.encoded_quads);
            self.resized |= viewport(&s) != viewport(before) || self.refresh != refresh;
            self.scroll_distance += (workload.scroll_y() - self.scroll_y).abs();
            self.scroll_y = workload.scroll_y();
            let full_y = f32::from(workload.full_scroll.offset().y);
            self.full_scroll_distance += (full_y - self.full_scroll_y).abs();
            self.full_scroll_y = full_y;
            // The owner's ring contains 1,024 jobs, including controls and deferred attempts.
            if self.samples / 32 != self.samples.saturating_sub(new) / 32 {
                self.owner.collect();
            }
            let end_ms = self.elapsed.as_millis() as u64;
            let last_ms = self.intervals.last().map_or(0, |i| i.end_ms);
            let done = self.complete(config.timing);
            if done || self.elapsed >= self.last_memory_sample + Duration::from_millis(250) {
                self.memory.sample(&s, window)?;
                self.last_memory_sample = self.elapsed;
            }
            if end_ms >= last_ms + 1000 || (end_ms > last_ms && done) {
                let count = presents(&s).saturating_sub(self.previous_presents);
                self.intervals.push(Interval {
                    end_ms,
                    presents: count,
                    fps: count as f64 * 1000. / (end_ms - last_ms) as f64,
                    memory: self.memory,
                });
                self.previous_presents = presents(&s);
            }
        } else if self.progress(config.timing) >= config.timing.warmup as f64 {
            self.memory = Memory::default();
            self.memory.sample(&s, window)?;
            self.last_memory_sample = Duration::ZERO;
            self.replacements = workload.replacements;
            self.refresh = refresh;
            self.previous_presents = presents(&s);
            self.before = Some(s.clone());
            self.native = TextCalls::read();
            if config.timing.warmup != 0 {
                self.owner.start(window_id);
            }
            self.rows = workload.rows.get();
            self.full_rows = workload.full_rows.get();
            self.retained_before = workload.retained.as_ref().map_or_else(Default::default, |grid| grid.counts());
            if page.blur() { self.blur.start(s.backdrop_blur_frame_count); }
            self.scroll_y = workload.scroll_y();
            self.full_scroll_y = workload.full_scroll.offset().y.into();
            self.cameras = workload.camera_samples();
            self.elapsed = Duration::ZERO;
            self.started = Instant::now();
        } else if self.memory.memory_samples == 0
            || self.elapsed >= self.last_memory_sample + Duration::from_millis(250)
        {
            self.memory.sample(&s, window)?;
            self.last_memory_sample = self.elapsed;
        }
        self.snapshot = s;
        Ok(())
    }

    pub fn fps(&self) -> f64 {
        self.before.as_ref().map_or(0., |before| {
            presents(&self.snapshot).saturating_sub(presents(before)) as f64
                / self.elapsed.as_secs_f64().max(0.000001)
        })
    }

    pub fn rows_built(&self, workload: &Workload) -> usize {
        self.before
            .as_ref()
            .map_or(0, |_| workload.rows.get() - self.rows)
    }

    pub fn full_rows_built(&self, workload: &Workload) -> usize {
        self.before
            .as_ref()
            .map_or(0, |_| workload.full_rows.get() - self.full_rows)
    }

    pub fn camera_samples(&self, workload: &Workload) -> usize {
        self.before
            .as_ref()
            .map_or(0, |_| workload.camera_samples() - self.cameras)
    }

    pub fn animation_samples(&self) -> usize {
        self.before.as_ref().map_or(0, |before| {
            self.snapshot
                .presentation_animation_distinct_sample_count
                .saturating_sub(before.presentation_animation_distinct_sample_count)
        })
    }

    pub fn recent_costs(&self, page: Page) -> Vec<u64> {
        if page.presentation_only() {
            self.owner
                .submissions
                .iter()
                .rev()
                .take(120)
                .map(|s| s.owner_us)
                .collect()
        } else {
            self.frames
                .iter()
                .rev()
                .take(120)
                .map(|s| s.build_us)
                .collect()
        }
    }

    pub fn finish(mut self, page: Page, config: &Config, workload: &Workload) -> Measurement {
        let fps = self.fps();
        self.owner.collect();
        let s = &self.snapshot;
        let before = self.before.as_ref().expect("sampling follows warmup");
        let presents = presents(s).saturating_sub(presents(before));
        let native = TextCalls::read().since(self.native);
        let rows_built = self.rows_built(workload);
        let full_rows_built = self.full_rows_built(workload);
        let camera_samples = self.camera_samples(workload);
        let changed = self.animation_samples();
        let build_us = distribution(self.frames.iter().map(|f| f.build_us));
        let owner_us = distribution(self.owner.submissions.iter().map(|f| f.owner_us));
        let extension_us = distribution(self.owner.submissions.iter().map(|f| f.extension_us));
        let intervals = self
            .owner
            .submissions
            .windows(2)
            .map(|p| p[1].end_us.saturating_sub(p[0].end_us));
        let budget = self
            .refresh
            .map_or(f64::INFINITY, |t| t.as_secs_f64() * 1e6);
        let vsync = s.window_metrics.first().map(|w| &w.native_vsync);
        let previous_wakes = before
            .window_metrics
            .first()
            .map_or(0, |w| w.native_vsync.wake_count);
        let interval_us = distribution(intervals.clone());
        let late_intervals = intervals.filter(|t| *t as f64 > 1.5 * budget).count();
        let peak_nodes = self.frames.iter().map(|f| f.nodes).max().unwrap_or(0);
        let peak_primitives = self.frames.iter().map(|f| f.primitives).max().unwrap_or(0);
        let hits: usize = self.frames.iter().map(|f| f.hits + f.reuses).sum();
        let text_misses = self.frames.iter().map(|f| f.misses).sum::<usize>();
        let total = hits + text_misses;
        let mut invalid = Vec::new();
        let mut check = |valid: bool, why: &str| {
            if !valid {
                invalid.push(why.to_owned());
            }
        };
        check(presents > 0, "no native presentation");
        check(
            s.gpu_surface_error_count == before.gpu_surface_error_count && self.owner.failures == 0,
            "renderer error",
        );
        check(
            !self.resized && !viewport(s).contains(&0),
            "window size, scale or refresh rate changed or viewport is missing",
        );
        check(self.owner.lost_jobs == 0, "owner samples evicted");
        check(owner_us.n > 0 && owner_us.max > 0, "missing owner timings");
        if !page.presentation_only() {
            check(
                build_us.n == self.samples && peak_primitives > 0,
                "incomplete UI frame data",
            );
        }
        if page.includes(Page::List) {
            check(
                self.scroll_distance > 0. && rows_built > 0,
                "list did not scroll and build rows",
            );
        }
        if page.includes(Page::FullList) {
            check(
                self.full_scroll_distance > 0.
                    && full_rows_built >= self.samples * config.load * crate::pages::FULL_ROWS,
                "full list did not scroll and build every row",
            );
        }
        if page.includes(Page::World) {
            check(
                camera_samples > 0 && extension_us.max > 0,
                "missing 3D camera or sidecar work",
            );
        }
        if page.includes(Page::Animation) {
            check(changed > 0, "no distinct presentation animation samples");
        }
        if page.includes(Page::Text) || page.includes(Page::Reflow) {
            check(text_misses >= self.samples, "no sustained text layout");
        }
        if page.includes(Page::Elements) {
            check(peak_nodes >= workload.cells, "missing element grid");
        }
        if page.includes(Page::Render) {
            let canvas = if page == Page::Mixed {
                workload.quads / 4
            } else {
                workload.quads
            };
            let dots = if page == Page::Combined {
                192 * config.load
            } else {
                0
            };
            check(
                peak_primitives >= canvas + dots,
                "missing painted primitives",
            );
            check(
                self.peak_encoded_quads >= canvas + dots
                    && self.peak_quads > 0
                    && self.peak_paths > 0,
                "missing encoded quads or path upload",
            );
        }
        let image_replacements = workload.replacements - self.replacements;
        let image_drops = s.image_drop_count.saturating_sub(before.image_drop_count);
        let atlas_upload_bytes = s
            .total_atlas_upload_bytes
            .saturating_sub(before.total_atlas_upload_bytes);
        if page.includes(Page::Memory) {
            check(
                image_replacements > 0
                    && image_drops >= image_replacements
                    && atlas_upload_bytes > 0,
                "missing texture replacement, release or atlas upload",
            );
        }
        if page.includes(Page::Images) || page == Page::Memory {
            check(
                s.atlas_polychrome_bytes > 0 && peak_primitives >= 96 * config.load,
                "missing image atlas or grid",
            );
        }
        if let Some(blur) = &workload.blur {
            blur.finalize(&mut self.blur);
            check(!self.blur.visible_filter_logical.contains(&0.), "blur panel did not get laid out");
        }
        let motion_work = workload.motion.as_ref().map(|motion| motion.finish().clone());
        if let Some(motion) = &motion_work {
            self.blur.canvas_logical = motion.canvas_logical;
            self.blur.visible_filter_logical = motion.pane_logical;
            check(motion.geometry_samples > 0 && motion.min_full_panes == config.motion.layers,
                "animated blur fixture lost or clipped a pane");
            check(motion.moved_back_frames + motion.moved_pane_frames + motion.moved_front_frames
                + motion.changed_glass_frames >= motion.geometry_samples, "animated blur fixture did not move");
            if config.motion.layers > 1 {
                match config.motion.stacking {
                    crate::motion_blur::Stacking::Disjoint =>
                        check(motion.max_overlap_pairs == 0 && motion.max_interior_depth == 1,
                            "disjoint control panes overlapped"),
                    crate::motion_blur::Stacking::Overlap =>
                        check(motion.min_interior_depth >= 2 && motion.max_interior_depth >= 3,
                            "overlap case never produced the required stacked panes"),
                }
            }
            if config.verify_local {
                check(motion.scene_checks >= required_scene_checks(config, self.samples) && motion.scene_transitions > 0,
                    "animated blur Scene was not checked or never changed");
            }
        }
        let sibling_work = workload.siblings.as_ref().map(|workspace| {
            let report = workspace.report();
            check(workspace.report_valid(), "sibling workload lost rows or never mutated");
            if config.verify_local {
                check(report.scene_checks >= required_scene_checks(config, self.samples) && report.scene_transitions > 0,
                    "sibling scene oracle did not observe all sampled frames and real visual changes");
            }
            report
        });
        let local_work = workload.local.as_ref().map(|workspace| workspace.report());
        if let Some(local) = &local_work {
            let totals = local.offered_since_warmup;
            // Stable retained pages may request fewer new layout nodes than rows
            // during samples. Check that the first actual native mount laid out and
            // painted all rows, rather than forcing stable rows through layout again.
            check(local.mounted_rows == 1024 * config.load
                && local.warmup_callbacks.requested_layout >= local.mounted_rows
                && local.warmup_callbacks.painted >= local.mounted_rows,
                "non-virtual rows were not all mounted before measurement");
            check(totals.consumed > 0 && totals.mutations == totals.consumed * config.local.targets
                && local.pending_start + totals.offered == totals.consumed + local.pending_end,
                "incomplete stream or packet accounting");
            if config.local.geometry_check {
                check(local.geometry.as_ref().is_some_and(|geometry| geometry.frames_checked >= self.samples
                    && geometry.anchor_comparisons > 0),
                    "terminal geometry probe did not sample displayed frames");
            }
            if config.verify_local {
                check(local.scene_checks >= required_scene_checks(config, self.samples) && local.scene_transitions != 0,
                    "oracle did not compare every drawn frame or detected no visible state changes");
            }
        }
        Measurement {
            page,
            conditions: Conditions {
                schema: 3,
                backend: s.renderer_backend.to_string(),
                adapter: s.gpu_adapter_name.clone(),
                mode: s.gpu_surface_present_mode.clone(),
                viewport: viewport(s),
                load: config.load,
                refresh_ns: self.refresh.map(|t| t.as_nanos() as u64),
                timing: config.timing,
                retained_reference: (page.retained() || page == Page::BlurMotion) && config.retained_reference,
                retained_dirty_hud: page.retained() && (!config.auto || config.retained_dirty_hud),
                local: page.local().then_some(config.local),
                siblings: (page == Page::LocalSiblings).then_some(config.siblings),
                local_oracle: config.verify_local,
                blur: (page == Page::LocalBlur).then_some(config.blur),
                motion: (page == Page::BlurMotion).then_some(config.motion),
            },
            samples: self.samples,
            elapsed_ms: self.elapsed.as_millis() as u64,
            intervals: self.intervals,
            submitted_fps: fps,
            vsync_wakes: vsync.map_or(0, |v| v.wake_count.saturating_sub(previous_wakes)),
            vsync_refresh_us: vsync.map_or(0, |v| v.refresh_period_p50_micros),
            vsync_interval_us: vsync.map_or(0, |v| v.wake_interval_p50_micros),
            backend_ready_wakes: s.window_metrics.first().map_or(0, |w| {
                w.backend_ready.wake_count.saturating_sub(
                    before.window_metrics.first().map_or(0, |b| b.backend_ready.wake_count)
                )
            }),
            build_us,
            owner_us,
            gpu_main_pass_us: distribution(self.owner.completed_main_pass_ns.iter().map(|ns| ns / 1000)),
            scene_pack_us: distribution(self.owner.submissions.iter().map(|s| s.pack_us)),
            backend_submit_us: distribution(self.owner.submissions.iter().map(|s| s.backend_us)),
            owner_wait_us: distribution(self.owner.submissions.iter().map(|s| s.wait_us)),
            owner_queue_us: distribution(self.owner.submissions.iter().filter_map(|s| s.queue_us)),
            dirty_to_submit_us: distribution(self.owner.submissions.iter().filter_map(|s| s.dirty_to_submit_us)),
            extension_us,
            interval_us,
            layout_us: distribution(self.frames.iter().filter_map(|f| f.layout_us)),
            prepaint_us: distribution(self.frames.iter().filter_map(|f| f.prepaint_us)),
            paint_us: distribution(self.frames.iter().filter_map(|f| f.paint_us)),
            finish_us: distribution(self.frames.iter().filter_map(|f| f.finish_us)),
            over_budget: fps < 0.95 * (1e6 / budget)
                || owner_us.p95 as f64 > budget
                || (!page.presentation_only() && build_us.p95 as f64 > budget),
            regression_pct: None,
            invalid,
            late_intervals,
            presents,
            peak_nodes,
            peak_primitives,
            text_hit_pct: (total != 0).then(|| hits as f64 * 100. / total as f64),
            native,
            rows_built,
            scroll_distance_px: self.scroll_distance,
            full_rows_built,
            retained_work: workload.retained.as_ref().map(|grid| crate::retained::Report {
                mounted: grid.mounted(), callbacks: grid.counts().since(self.retained_before),
            }),
            local_work,
            sibling_work,
            blur_work: page.blur().then_some(self.blur),
            motion_work,
            full_scroll_distance_px: self.full_scroll_distance,
            camera_samples,
            changed_animation_samples: changed,
            upload_peak_bytes: self.peak_upload,
            memory: self.memory,
            image_replacements,
            peak_encoded_primitives: self.peak_encoded,
            quad_upload_peak_bytes: self.peak_quads,
            path_upload_peak_bytes: self.peak_paths,
            peak_encoded_quads: self.peak_encoded_quads,
            atlas_upload_bytes,
            image_drops,
            image_atlas_bytes: s.atlas_polychrome_bytes,
            image_upload_peak_bytes: self.image_upload,
            text_misses,
            frames: self.frames,
            owner: self.owner,
        }
    }
}
