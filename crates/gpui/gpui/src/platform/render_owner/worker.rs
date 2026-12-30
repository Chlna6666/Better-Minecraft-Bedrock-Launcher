use super::{
    RenderOwnerFrame, Status,
    queue::{Command, Queue},
    schedule::Schedule,
};

use crate::diagnostics::gpu_owner::{self, GpuOwnerJobKind, GpuOwnerJobOutcome, GpuOwnerJobSample};
use crate::platform::nova::PresentReadiness;
use crate::{PresentationPacket, platform::NovaRenderer};
use anyhow::Result;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

// Flip-model swapchains can stop signaling native readiness while occluded.
// After this bounded wait the owner releases the stalled wait for one attempt.
const PRESENT_READINESS_STALL_TIMEOUT: Duration = Duration::from_millis(250);

#[cfg(all(
    test,
    target_os = "windows",
    any(
        feature = "nova-gfx-dx11",
        feature = "nova-gfx-dx12",
        feature = "nova-gfx-vulkan",
        feature = "nova-gfx-opengl"
    )
))]
mod native_tests;

/// Whether a queued native resize may be applied while drawing this Scene.
///
/// The drawable extent and the Scene that paints it form one transaction. A
/// resize request belongs to exactly one native geometry generation; applying it
/// while drawing another generation either paints a stale Scene into a new
/// backbuffer or rebinds the drawable backwards and forces a second
/// ResizeBuffers. Unversioned requests keep the platform-agnostic behaviour.
#[cfg(any(test, target_os = "windows"))]
fn resize_matches_scene(requested_epoch: Option<u64>, scene_epoch: u64, unversioned: bool) -> bool {
    match requested_epoch {
        None => true,
        Some(_) if unversioned => true,
        Some(epoch) => epoch == scene_epoch,
    }
}

#[derive(Default)]
pub(super) struct Worker {
    entries: HashMap<u64, Entry>,
    closing: bool,
}

impl Worker {
    pub(super) fn is_closing(&self) -> bool {
        self.closing
    }

    pub(super) fn shutdown(&mut self) {
        self.entries.clear();
        self.closing = true;
    }
    pub(super) fn insert(&mut self, id: u64, entry: Entry) {
        let mut entry = entry;
        entry.id = id;
        gpu_owner::register(id);
        self.entries.insert(id, entry);
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|entry| {
                entry
                    .next_deadline()
                    .filter(|_| !entry.queue.has_commands())
            })
            .min()
    }

    pub(super) fn present_due(&mut self) {
        let now = Instant::now();
        let due = self
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                entry
                    .next_deadline()
                    .filter(|deadline| *deadline <= now && !entry.queue.has_commands())
                    .map(|deadline| (*id, deadline))
            })
            .min_by_key(|(_, deadline)| *deadline);
        // Check the command channel between windows, so overdue animations cannot delay a
        // resize/shutdown barrier behind a burst of submissions for every window.
        if let Some((id, deadline)) = due
            && let Some(entry) = self.entries.get_mut(&id)
        {
            let _dispatch = gpu_owner::Dispatch::start();
            if entry.renderer.release_inactive_filter_targets(now) {
                // A resource-only wake must not tick animations, emit a
                // present or overwrite a visual submission retry.
                if !entry.schedule.is_retrying_submission()
                    && entry.renderer.has_pollable_offscreen_retirements()
                {
                    entry.schedule.retry_work(now, false, true, None);
                }
                if entry.schedule.deadline().is_none_or(|deadline| deadline > now) {
                    return;
                }
            }
            entry.execute_timed(Command::Continue(now), None, Some(deadline));
        }
    }

    pub(super) fn drain(&mut self, id: u64) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        if let Some(queued) = entry.queue.take_timed() {
            if let Command::Shutdown(reply) = queued.command {
                self.entries.remove(&id);
                if reply.send(()).is_err() {
                    log::trace!("renderer shutdown caller dropped");
                }
                return;
            }
            entry.execute_timed(
                queued.command,
                Some((
                    queued.enqueued_at,
                    queued.first_enqueued_at,
                    queued.coalesced_count,
                )),
                None,
            );
        }
        // One command per dispatch lets another window initialize/present even under a steady
        // stream of commits. There is at most one global wake queued for each window.
        if entry.queue.finish_dispatch() {
            match super::sender().and_then(|sender| {
                sender
                    .send(Box::new(move |worker| worker.drain(id)))
                    .map_err(|_| anyhow::anyhow!("GPU owner stopped"))
            }) {
                Ok(()) => {}
                Err(error) => log::error!("failed to reschedule GPU work: {error:#}"),
            }
        }
    }
}

pub(super) struct Entry {
    id: u64,
    window_id: Option<u64>,
    #[cfg(target_os = "windows")]
    last_logged_swapchain_extent: Option<(u32, u32)>,
    last_slow_job_warning: Option<Instant>,
    suppressed_slow_jobs: u64,
    #[cfg(target_os = "windows")]
    requested_swapchain_extent: Option<(u32, u32)>,
    #[cfg(target_os = "windows")]
    requested_swapchain_epoch: Option<u64>,
    #[cfg(target_os = "windows")]
    resize_awaiting_draw: bool,

    renderer: NovaRenderer,
    queue: Arc<Queue>,
    status: Arc<Status>,
    _keep_alive: Box<dyn std::any::Any + Send>,
    report: Arc<dyn Fn(RenderOwnerFrame) + Send + Sync>,
    scene: Option<(PresentationPacket, bool)>,
    ready_registration: Arc<AtomicU64>,
    next_ready_registration: u64,
    // A resize resource/fence wait cannot be satisfied by a DXGI frame-ready
    // notification. Keep its latest packet alive with bounded GPU-owner polling.
    ready_poll_required: bool,
    readiness_wait_started: Option<Instant>,
    /// A native readiness registration after a successful Present, without
    /// a scene waiting for submission. It releases producer credit only.
    #[cfg(target_os = "windows")]
    producer_credit_only: bool,
    #[cfg(target_os = "windows")]
    producer_credit_wake_generation: Arc<AtomicU64>,
    schedule: Schedule,
    job_outcome: GpuOwnerJobOutcome,
    #[cfg(not(target_os = "windows"))]
    presentation_clock: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Entry {
    pub(super) fn new(
        renderer: NovaRenderer,
        queue: Arc<Queue>,
        status: Arc<Status>,
        keep_alive: Box<dyn std::any::Any + Send>,
        report: Arc<dyn Fn(RenderOwnerFrame) + Send + Sync>,
    ) -> Self {
        Self {
            id: 0,
            window_id: None,
            #[cfg(target_os = "windows")]
            last_logged_swapchain_extent: None,
            last_slow_job_warning: None,
            suppressed_slow_jobs: 0,
            #[cfg(target_os = "windows")]
            requested_swapchain_extent: None,
            #[cfg(target_os = "windows")]
            requested_swapchain_epoch: None,
            #[cfg(target_os = "windows")]
            resize_awaiting_draw: false,

            renderer,
            queue,
            status,
            _keep_alive: keep_alive,
            report,
            scene: None,
            ready_registration: Arc::new(AtomicU64::new(0)),
            next_ready_registration: 0,
            ready_poll_required: false,
            readiness_wait_started: None,
            #[cfg(target_os = "windows")]
            producer_credit_only: false,
            #[cfg(target_os = "windows")]
            producer_credit_wake_generation: Arc::new(AtomicU64::new(0)),
            schedule: Schedule::default(),
            job_outcome: GpuOwnerJobOutcome::Control,
            #[cfg(not(target_os = "windows"))]
            presentation_clock: None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.schedule.deadline().into_iter()
            .chain(self.renderer.inactive_filter_deadline()).min()
    }

    fn execute_timed(
        &mut self,
        command: Command,
        queued: Option<(Instant, Instant, u64)>,
        deadline: Option<Instant>,
    ) {
        if let Command::Draw { packet, .. } = &command {
            gpu_owner::bind_window(self.id, packet.window_id);
            if self.window_id != Some(packet.window_id) {
                self.window_id = Some(packet.window_id);
                #[cfg(target_os = "windows")]
                {
                    self.last_logged_swapchain_extent = None;
                }
            }
        }
        let kind = match &command {
            Command::Draw { .. } => GpuOwnerJobKind::Draw,
            Command::Tick(..) => GpuOwnerJobKind::Tick,
            Command::Continue(..) => GpuOwnerJobKind::Continue,
            #[cfg(any(test, windows))]
            Command::Resize { .. } => GpuOwnerJobKind::Resize,
            _ => GpuOwnerJobKind::Control,
        };
        let started_at = Instant::now(); // Command service time, not visual animation time.
        gpu_owner::phases::start(started_at);
        let previous_wait = gpu_owner::blocking_wait();
        self.job_outcome = GpuOwnerJobOutcome::Control;
        self.execute(command);
        let diagnostics_scope = gpu_owner::phases::enter(gpu_owner::phases::Phase::LogOutput);
        #[cfg(target_os = "windows")]
        if gpu_owner::resize_trace_enabled() {
            // Actual committed swapchain size (never merely the queued drawable size).
            // An initial frame also generates a baseline so a missing resize is detectable.
            let committed = self.renderer.committed_drawable_extent();
            if self.last_logged_swapchain_extent != Some(committed) {
                log::info!(
                    target: "gpui_resize_trace",
                    "gpui_resize stage=gpu window_id={} owner_id={} physical_px={}x{} target_px={}x{} requested_epoch={:?} job_kind={:?} queue_wait_us={:?} job_elapsed_us={}",
                    self.window_id.unwrap_or(0),
                    self.id,
                    committed.0,
                    committed.1,
                    self.requested_swapchain_extent.map_or(committed.0, |size| size.0),
                    self.requested_swapchain_extent.map_or(committed.1, |size| size.1),
                    self.requested_swapchain_epoch,
                    kind,
                    queued.map(|(time, _, _)| {
                        gpu_owner::micros(started_at.saturating_duration_since(time))
                    }),
                    started_at.elapsed().as_micros(),
                );
                self.last_logged_swapchain_extent = Some(committed);
            }
        }
        drop(diagnostics_scope);
        let completed_at = Instant::now();
        let phases = gpu_owner::phases::finish(completed_at);
        if let Some(phases) = phases.as_ref() {
            if completed_at.duration_since(started_at) >= std::time::Duration::from_millis(16) {
                // Preserve every job sample below, but don't turn repeated stalls
                // into synchronous log I/O on the shared render owner.
                if self.last_slow_job_warning.is_none_or(|last|
                    completed_at.saturating_duration_since(last) >= std::time::Duration::from_secs(5))
                {
                    log::warn!(
                        target: "gpui_gpu_owner",
                        "slow_owner_job owner_id={} window_id={:?} kind={:?} queue_wait_us={:?} total_us={} suppressed_since_last={} phases={:?}",
                        self.id, self.window_id, kind,
                        queued.map(|(time, _, _)| gpu_owner::micros(started_at.saturating_duration_since(time))),
                        gpu_owner::micros(completed_at.duration_since(started_at)),
                        self.suppressed_slow_jobs, phases,
                    );
                    self.last_slow_job_warning = Some(completed_at);
                    self.suppressed_slow_jobs = 0;
                } else {
                    self.suppressed_slow_jobs = self.suppressed_slow_jobs.saturating_add(1);
                }
            }
        }
        let completed_at = Instant::now(); // Include the outlier summary's sink in job metrics.
        gpu_owner::record_job(
            GpuOwnerJobSample {
                owner_id: self.id,
                window_id: self.window_id,
                job_id: 0,
                kind,
                outcome: if matches!(kind, GpuOwnerJobKind::Control | GpuOwnerJobKind::Resize) {
                    GpuOwnerJobOutcome::Control
                } else {
                    self.job_outcome
                },
                started_at_us: 0,
                completed_at_us: 0,
                queue_wait_us: queued.map(|(time, _, _)| {
                    gpu_owner::micros(started_at.saturating_duration_since(time))
                }),
                pending_age_us: queued.map(|(_, time, _)| {
                    gpu_owner::micros(started_at.saturating_duration_since(time))
                }),
                coalesced_count: queued.map_or(0, |(_, _, count)| count),
                owner_job_duration_us: gpu_owner::micros(
                    completed_at.saturating_duration_since(started_at),
                ),
                owner_blocking_wait_us: gpu_owner::micros(
                    gpu_owner::blocking_wait().saturating_sub(previous_wait),
                ),
                completed_main_pass_ns: phases.as_ref().and_then(|p| p.completed_main_pass_ns),
                dirty_to_submit_us: phases.as_ref().and_then(|p| p.dirty_to_submit_us),
                phases: phases.map(Into::into).unwrap_or_default(),
                schedule_lateness_us: deadline
                    .map(|time| gpu_owner::micros(started_at.saturating_duration_since(time))),
            },
            started_at,
            completed_at,
        );
    }

    fn execute(&mut self, command: Command) {
        match command {
            Command::Draw {
                mut packet,
                framebuffer_only,
                reply,
                resize,
            } => {
                #[cfg(target_os = "windows")]
                {
                    // A real scene now owns the registered readiness continuation.
                    self.producer_credit_only = false;
                }
                if let Some(resize) = resize {
                    #[cfg(target_os = "windows")]
                    {
                        let target = (
                            resize.size.width.0.max(1) as u32,
                            resize.size.height.0.max(1) as u32,
                        );
                        self.requested_swapchain_extent = Some(target);
                        self.requested_swapchain_epoch = resize.epoch;
                        self.resize_awaiting_draw = false;
                        if gpu_owner::resize_trace_enabled() {
                            log::info!(
                                target: "gpui_resize_trace",
                                "gpui_resize stage=gpu_queued window_id={} owner_id={} physical_px={}x{}",
                                packet.window_id,
                                self.id,
                                target.0,
                                target.1
                            );
                        }
                    }
                    self.ready_registration.store(0, Ordering::Release);
                    self.renderer
                        .update_drawable_size(resize.size, resize.epoch);
                }
                #[cfg(target_os = "windows")]
                {
                    // A newer native generation stays queued for its own Scene.
                    // This Draw keeps the drawable it was laid out for, which is
                    // still the committed swapchain extent.
                    if let Some((width, height)) = self.requested_swapchain_extent
                        && !resize_matches_scene(
                            self.requested_swapchain_epoch,
                            packet.paint.geometry.layout_epoch,
                            framebuffer_only,
                        )
                        && gpu_owner::resize_trace_enabled()
                    {
                        log::info!(
                            target: "gpui_resize_trace",
                            "gpui_resize stage=scene_generation_lag window_id={} owner_id={} scene_epoch={} requested_px={}x{}",
                            packet.window_id,
                            self.id,
                            packet.paint.geometry.layout_epoch,
                            width,
                            height
                        );
                    }
                    self.resize_awaiting_draw = false;
                }
                if let Some((previous, _)) = self.scene.take() {
                    packet.merge_pending_damage_from(&previous);
                }
                self.scene = Some((packet, framebuffer_only));
                let result = self.present_scene();
                self.report(&result, smallvec::SmallVec::new());
                if let Some(reply) = reply
                    && reply.send(result).is_err()
                {
                    log::trace!("first-frame caller dropped");
                }
            }
            Command::Tick(now, timing) => self.tick(now, timing),
            Command::Continue(now) => {
                #[cfg(target_os = "windows")]
                if self.producer_credit_only
                    && self.ready_registration.load(Ordering::Acquire) == 0
                    && self.scene.is_none()
                {
                    self.producer_credit_only = false;
                    // Default: let the display clock choose the next UI frame.
                    // Opaque HWND DXGI FIFO can use a real credit to wake a
                    // latched UI commit instead of also waiting an extra VBlank.
                    // A timeout, stale generation, or fence grants no credit.
                    let wake = self.producer_credit_wake_generation.swap(0, Ordering::AcqRel);
                    let credit_at = (wake != 0
                        && wake == self.next_ready_registration
                        && self.renderer.dxgi_hwnd_fifo()
                        && !self.resize_awaiting_draw
                        && !self.schedule.is_hidden()
                        && !self.renderer.has_pending_drawable_size()
                        && matches!(self.renderer.poll_native_frame_credit(), Ok(true)))
                        .then_some(now);
                    self.report_with_credit(&Ok(false), smallvec::SmallVec::new(), credit_at);
                    return;
                }
                // Physical Root/Filter retirement is not a visual frame.
                // Once the last animation ends, continue polling only the
                // exact fences still reading an old target, without drawing
                // the last Scene again or requesting an empty UI frame.
                if self.schedule.retirement_due(now)
                    || (self.scene.is_none()
                        && !self.renderer.has_active_presentation_animations()
                        && self.renderer.has_pollable_offscreen_retirements())
                {
                    self.schedule.begin_submission_retry(now);
                    match self.renderer.poll_offscreen_retirements() {
                        Ok(()) => self.schedule.retry_work(
                            now, false, self.renderer.has_pollable_offscreen_retirements(), None,
                        ),
                        Err(error) => {
                            self.schedule.retry_work(now, false, false, None);
                            log::warn!(
                                target: "gpui_gpu_stall",
                                "offscreen retirement fence poll failed: {error:#}",
                            );
                        }
                    }
                } else if self.schedule.is_enabled()
                    || self.schedule.is_retrying_submission()
                    || cfg!(target_os = "windows")
                {
                    // Windows swapchain-ready callbacks are serialized into the
                    // per-window GPU queue, not reported by a foreign thread.
                    self.tick(now, None);
                }
            }
            #[cfg(any(test, windows))]
            Command::Resize { size, epoch } => {
                #[cfg(target_os = "windows")]
                let target = (size.width.0.max(1) as u32, size.height.0.max(1) as u32);
                #[cfg(target_os = "windows")]
                {
                    self.requested_swapchain_extent = Some(target);
                    self.requested_swapchain_epoch = epoch;
                    self.resize_awaiting_draw = true;
                    // The producer queues the matching Draw next. A retry of
                    // the old packet must not consume this extent in that gap.
                    self.schedule.retry_work(Instant::now(), false, false, None);
                }
                #[cfg(target_os = "windows")]
                if gpu_owner::resize_trace_enabled() {
                    log::info!(
                        target: "gpui_resize_trace",
                        "gpui_resize stage=gpu_queued window_id={} owner_id={} physical_px={}x{}",
                        self.window_id.unwrap_or(0),
                        self.id,
                        target.0,
                        target.1
                    );
                }
                // Target recreation may cancel the backend's old readiness registration.
                // Old callbacks must not consume a later registration or wake a closed window.
                self.ready_registration.store(0, Ordering::Release);
                self.renderer.update_drawable_size(size, epoch);
            }
            Command::Cover { size } => {
                // A compositor-covered backend returns Ok(false); the retained-frame
                // path only exists where the window system cannot scale the last frame.
                if let Err(error) = self.renderer.cover_native_resize(size) {
                    log::debug!("native resize cover failed: {error:#}");
                }
            }
            Command::Call(operation) => operation(&mut self.renderer),
            Command::Transparency(transparent) => {
                self.ready_registration.store(0, Ordering::Release);
                self.renderer.update_transparency(transparent);
                #[cfg(target_os = "windows")]
                if std::mem::take(&mut self.producer_credit_only) {
                    self.report(&Ok(false), smallvec::SmallVec::new());
                }
            }
            #[cfg(any(test, not(target_os = "windows")))]
            Command::PresentationInterval(interval) => {
                self.ready_registration.store(0, Ordering::Release);
                self.schedule.set_interval(interval);
                self.report(&Ok(false), smallvec::SmallVec::new());
            }
            #[cfg(not(target_os = "windows"))]
            Command::PresentationClock(callback) => {
                self.presentation_clock = Some(callback);
                self.schedule.set_native_callbacks();
            }
            Command::PresentationVisibility(visible) => {
                self.ready_registration.store(0, Ordering::Release);
                self.ready_poll_required = false;
                self.schedule.set_native_visible(visible);
                self.renderer.reset_pacing_evidence();
                #[cfg(target_os = "windows")]
                {
                    self.producer_credit_only = false;
                    let was_waiting = self.status.waiting_for_frame_ready
                        .swap(false, Ordering::AcqRel);
                    if visible && was_waiting {
                        // The invalidated registration can no longer wake the UI. Publish
                        // the new readiness state so it can resume latched producer work.
                        self.report(&Ok(false), smallvec::SmallVec::new());
                    }
                }
                if !visible {
                    self.schedule.retry_work(
                        Instant::now(), false, self.renderer.has_pollable_offscreen_retirements(), None,
                    );
                }
            }
            Command::Shutdown(_) => unreachable!("shutdown is handled by the worker"),
        }
    }

    fn tick(
        &mut self,
        now: Instant,
        timing: Option<crate::platform::frame::ActivePresentationTiming>,
    ) {
        if self.schedule.is_hidden() {
            return;
        }
        #[cfg(target_os = "windows")]
        if self.resize_awaiting_draw {
            return;
        }
        // A backend-ready callback can arrive between the producer's Resize
        // and Draw commands. Do not render the old scene at the newly requested
        // extent: the queued Draw owns the matching layout and samples the
        // current timeline itself. Resource-control barriers remain ordered.
        if self.queue.has_pending_draw() || self.queue.has_pending_resize_draw() {
            return;
        }
        #[cfg(not(target_os = "windows"))]
        if self.presentation_clock.is_some()
            && !self.schedule.is_enabled()
            && !self.schedule.is_retrying_submission()
        {
            return;
        }
        // An early compositor callback is not a reason to poll the swapchain,
        // arm a resource continuation or report a deferred GPU submission.
        // A real producer packet or readiness continuation takes precedence.
        #[cfg(not(target_os = "windows"))]
        if self.scene.is_none()
            && self.ready_registration.load(Ordering::Acquire) == 0
            && !self.ready_poll_required
            && self.schedule.defer_animation_until(
                Instant::now(), self.renderer.autonomous_animation_deadline(),
            )
        {
            return;
        }
        // Claim a due retry only after the queue/visibility guards accepted
        // this attempt. The native-callback guard above still needs to see it.
        self.schedule.begin_submission_retry(now);
        let mut completions = smallvec::SmallVec::new();
        let result = if self.scene.is_some() {
            self.present_scene()
        } else {
            (|| {
                // The renderer may own a Pending Scene after its previous
                // draw was deferred. Use that Scene's epoch for the native
                // Resize gate; None would make a versioned resize request
                // appear permanently unmatchable during compositor ticks.
                let pending_epoch = self.renderer.pending_presentation_epoch();
                let pending_extent = self.renderer.pending_presentation_extent();
                if !self.ready(pending_epoch, pending_extent)? {
                    return Ok(false);
                }
                let eligibility_time = Instant::now();
                let display_tick_at = timing.and_then(|timing| timing.display_tick_at);
                if !self
                    .renderer
                    .active_presentation_is_due(eligibility_time, display_tick_at)
                {
                    return Ok(false);
                }
                #[cfg(not(target_os = "windows"))]
                if let Some(callback) = &self.presentation_clock {
                    callback();
                }
                // One visual timestamp after native arming, shared by sampling, damage and upload.
                #[cfg(not(target_os = "windows"))]
                let frame_time = Instant::now();
                #[cfg(target_os = "windows")]
                let frame_time = eligibility_time;
                let timing = timing.map(|mut timing| {
                    timing.window_dispatch_delay += frame_time.saturating_duration_since(now);
                    timing.frame_started_at = frame_time;
                    timing
                });
                let _phase = gpu_owner::phases::enter(gpu_owner::phases::Phase::RenderPrepare);
                if let Some(frame) = self.renderer.present_active_frame(frame_time, timing)? {
                    completions = frame.completed_animations;
                    Ok(true)
                } else {
                    Ok(false)
                }
            })()
        };
        self.report(&result, completions);
    }

    #[cfg(any(test, not(target_os = "windows")))]
    fn update_schedule(&mut self, retry: bool, submitted: bool) {
        let pending = self.scene.is_some() || self.renderer.has_active_presentation_animations();
        let now = Instant::now();
        let waiting = self.ready_registration.load(Ordering::Acquire) != 0
            || (!submitted && self.schedule.is_retrying_submission()
                && (self.ready_poll_required || self.renderer.has_submission_retry()));
        self.schedule.after_frame(
            now, pending && retry, waiting,
            self.renderer.presentation_deadline(), submitted,
        );
        #[cfg(not(target_os = "windows"))]
        if pending && retry && !waiting && !self.ready_poll_required && self.scene.is_none() {
            self.schedule.defer_animation_until(now, self.renderer.autonomous_animation_deadline());
        }
    }

    fn present_scene(&mut self) -> Result<bool> {
        // Queue compaction already selects the newest unstarted Scene. Once a Draw
        // reaches the owner, let it make progress: continuous native resize commits
        // can otherwise cancel every ready frame without ever presenting one.
        if self.schedule.is_hidden() {
            return Ok(false);
        }
        let scene_epoch = self
            .scene
            .as_ref()
            .map(|(packet, _)| packet.paint.geometry.layout_epoch);
        let scene_extent = self
            .scene
            .as_ref()
            .and_then(|(packet, _)| packet.paint.geometry.layout_extent);
        if !self.ready(scene_epoch, scene_extent)? {
            return Ok(false);
        }
        let Some((mut packet, framebuffer_only)) = self.scene.take() else {
            return Ok(false);
        };
        #[cfg(not(target_os = "windows"))]
        if let Some(callback) = &self.presentation_clock {
            callback();
        }
        // This is the GPU frame's single visual sample, after waiting in the producer queue.
        // UI layout stays immutable; retained timelines are sampled by Nova using this timestamp.
        packet.frame_time = Instant::now();
        let _phase = gpu_owner::phases::enter(gpu_owner::phases::Phase::RenderPrepare);
        if framebuffer_only {
            self.renderer.present_framebuffer_only(packet)
        } else {
            self.renderer.draw(packet)
        }
    }

    fn ready(
        &mut self,
        scene_epoch: Option<u64>,
        scene_extent: Option<(u32, u32)>,
    ) -> Result<bool> {
        let _phase = gpu_owner::phases::enter(gpu_owner::phases::Phase::Readiness);
        let readiness = match self
            .renderer
            .presentation_readiness(scene_epoch, scene_extent)
        {
            Ok(ready) => ready,
            Err(error) if self.renderer.has_pending_drawable_size() => {
                // ResizeBuffers / swapchain recreation can transiently fail while
                // the previous extent is still in use. Keep the newest request
                // and retry from the GPU owner, not an unrelated DXGI callback.
                gpu_owner::phases::timed_log!(
                    debug,
                    "deferring pending drawable resize: {error:#}"
                );
                PresentReadiness::Resources
            }
            Err(error) => return Err(error),
        };
        if readiness == PresentReadiness::Ready {
            self.readiness_wait_started = None;
            self.ready_poll_required = false;
            return Ok(true);
        }
        if readiness == PresentReadiness::Resources {
            self.readiness_wait_started = None;
            // The size change is still waiting on resources/submission retirement,
            // not on the old swapchain's frame latency event. Such an event may
            // never fire again, especially across a Vulkan swapchain recreation.
            self.ready_registration.store(0, Ordering::Release);
            self.ready_poll_required = true;
            self.arm_resource_readiness();
            return Ok(false);
        }
        let waited = self
            .readiness_wait_started
            .get_or_insert_with(Instant::now)
            .elapsed();
        if waited >= PRESENT_READINESS_STALL_TIMEOUT {
            self.readiness_wait_started = None;
            self.ready_registration.store(0, Ordering::Release);
            self.ready_poll_required = false;
            match self.renderer.reset_present_readiness() {
                Ok(true) => {
                    log::warn!(
                        target: "gpui_gpu_stall",
                        "released stalled native present readiness: owner_id={} window_id={:?} waited_us={}",
                        self.id,
                        self.window_id,
                        waited.as_micros()
                    );
                    match self
                        .renderer
                        .presentation_readiness(scene_epoch, scene_extent)?
                    {
                        PresentReadiness::Ready => return Ok(true),
                        PresentReadiness::Resources => {
                            self.ready_poll_required = true;
                            self.arm_resource_readiness();
                            return Ok(false);
                        }
                        PresentReadiness::NativeFrame => {}
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    log::debug!(
                        "failed to release stalled native present readiness: {error:#}"
                    );
                }
            }
        }
        // Count only native pacing preflight rejections, never resize or resource deferrals.
        crate::diagnostics::performance_metrics::record_present_preflight_deferred(self.id);
        self.arm_native_readiness()?;
        Ok(false)
    }

    /// Unlike DXGI frame latency, resource completion is not a display tick.
    /// Serialize the continuation on the existing owner lane; a stale window
    /// generation cannot publish or consume a newer registration.
    fn arm_resource_readiness(&mut self) {
        if self.ready_registration.load(Ordering::Acquire) != 0 {
            return;
        }
        self.next_ready_registration = self.next_ready_registration.wrapping_add(1).max(1);
        let generation = self.next_ready_registration;
        self.ready_registration.store(generation, Ordering::Release);
        let registration = self.ready_registration.clone();
        let queue = self.queue.clone();
        let id = self.id;
        let callback = Box::new(move || {
            if registration.compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return;
            }
            let result = queue.enqueue(Command::Continue(Instant::now()), || {
                super::sender()?.send(Box::new(move |worker| worker.drain(id)))
                    .map_err(|_| anyhow::anyhow!("GPU owner stopped"))
            });
            if let Err(error) = result {
                log::trace!("discarding GPU fence readiness after shutdown: {error:#}");
            }
        });
        match self.renderer.request_resource_ready(callback) {
            Ok(true) => { self.ready_poll_required = false; }
            Ok(false) => { self.ready_registration.store(0, Ordering::Release); }
            Err(error) => {
                self.ready_registration.store(0, Ordering::Release);
                log::debug!("native resource readiness unavailable; retain bounded retry: {error:#}");
            }
        }
    }

    fn arm_native_readiness(&mut self) -> Result<()> {
        if !self
            .renderer
            .surface_capabilities()
            .frame_ready_notification
        {
            self.ready_poll_required = true;
            return Ok(());
        }
        self.ready_poll_required = false;
        if self.ready_registration.load(Ordering::Acquire) == 0 {
            self.next_ready_registration += 1;
            let generation = self.next_ready_registration;
            self.ready_registration.store(generation, Ordering::Release);
            let registration = self.ready_registration.clone();
            let report = self.report.clone();
            // Serialize Windows readiness behind the same per-window GPU queue:
            // otherwise a callback can overtake an in-flight deferred report and
            // restore a stale waiting=true status after ready was already signaled.
            let autonomous = self.schedule.is_enabled() || cfg!(target_os = "windows");
            #[cfg(target_os = "windows")]
            let credit_generation = self.renderer.dxgi_hwnd_fifo()
                .then(|| self.producer_credit_wake_generation.clone());
            let queue = self.queue.clone();
            let id = self.id;
            let callback = Box::new(move || {
                if registration
                    .compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }
                if autonomous {
                    #[cfg(target_os = "windows")]
                    if let Some(credit_generation) = credit_generation {
                        credit_generation.store(generation, Ordering::Release);
                    }
                    let result = queue.enqueue(Command::Continue(Instant::now()), || {
                        super::sender()?
                            .send(Box::new(move |worker| worker.drain(id)))
                            .map_err(|_| anyhow::anyhow!("GPU owner stopped"))
                    });
                    if let Err(error) = result {
                        log::trace!("discarding GPU readiness after renderer shutdown: {error:#}");
                    }
                    return;
                }
                report(RenderOwnerFrame {
                    submitted: false,
                    pending: true,
                    #[cfg(target_os = "windows")]
                    waiting_for_frame_ready: false,
                    #[cfg(not(target_os = "windows"))]
                    autonomous: false,
                    failed: false,
                    ready_enqueued_at: Some(Instant::now()),
                    completed_animations: smallvec::SmallVec::new(),
                });
            });
            match self.renderer.request_frame_ready(callback) {
                Ok(true) => {}
                Ok(false) => {
                    self.ready_registration.store(0, Ordering::Release);
                    // This backend did not arm a callback. Do not strand the
                    // pending scene while the outer Win32 event loop is modal.
                    self.ready_poll_required = true;
                }
                Err(error) => {
                    self.ready_registration.store(0, Ordering::Release);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn prime_producer_credit(&mut self) {
        self.producer_credit_only = false;
        if self.schedule.is_hidden()
            || !self.renderer.surface_capabilities().frame_ready_notification
            || self.renderer.has_pending_drawable_size()
        {
            return;
        }
        match self.renderer.poll_native_frame_credit() {
            Ok(true) => {}
            Ok(false) => {
                match self.arm_native_readiness() {
                    Ok(()) => {
                        // An immediate callback may have already queued Continue.
                        // It is still a credit-only wake, not a display tick.
                        self.producer_credit_only = !self.ready_poll_required;
                    }
                    Err(error) => log::debug!("could not prime native frame credit: {error:#}"),
                }
            }
            Err(error) => log::debug!("could not query native frame credit: {error:#}"),
        }
    }

    fn report(
        &mut self,
        result: &Result<bool>,
        completed_animations: smallvec::SmallVec<[crate::SceneAnimationCompletion; 4]>,
    ) {
        self.report_with_credit(result, completed_animations, None);
    }

    fn report_with_credit(
        &mut self,
        result: &Result<bool>,
        mut completed_animations: smallvec::SmallVec<[crate::SceneAnimationCompletion; 4]>,
        credit_at: Option<Instant>,
    ) {
        let _phase = gpu_owner::phases::enter(gpu_owner::phases::Phase::Report);
        self.job_outcome = match result {
            Ok(true) => GpuOwnerJobOutcome::Submitted,
            Ok(false) => GpuOwnerJobOutcome::Deferred,
            Err(_) => GpuOwnerJobOutcome::Failed,
        };
        let submitted = result.as_ref().is_ok_and(|submitted| *submitted);
        if submitted {
            // Native submission made progress. Retired targets may still require
            // a fence poll, but must not carry a preceding failure's 16ms backoff.
            self.schedule.reset_submission_retry();
            self.ready_registration.store(0, Ordering::Release);
            self.status.submitted.store(true, Ordering::Release);
            #[cfg(target_os = "windows")]
            self.prime_producer_credit();
        }
        let pending = self.scene.is_some()
            || self.renderer.has_active_presentation_animations()
            || self.queue.has_presentation();
        // An already-submitted frame can leave old physical Root/Filter
        // allocations behind. Keep a bounded GPU-only Fence poll active until
        // the retired generation is safe, independently of animation requests.
        let retirement_poll = result.is_ok() && self.renderer.has_pollable_offscreen_retirements();
        if pending && result.is_ok() && !submitted && !self.schedule.is_hidden()
            && self.renderer.has_submission_retry()
        {
            self.arm_resource_readiness();
        }
        let presentation_retry = pending
            && result.is_ok()
            && !submitted
            && (self.renderer.has_submission_retry() || self.ready_poll_required)
            && self.ready_registration.load(Ordering::Acquire) == 0;
        self.schedule.retry_work(
            Instant::now(), presentation_retry, retirement_poll,
            self.renderer.native_refresh_period(),
        );
        self.status.pending.store(pending, Ordering::Release);
        #[cfg(target_os = "windows")]
        let waiting_for_frame_ready = self.ready_registration.load(Ordering::Acquire) != 0
            || (!submitted && pending && self.schedule.is_retrying_submission());
        #[cfg(target_os = "windows")]
        self.status.waiting_for_frame_ready.store(waiting_for_frame_ready, Ordering::Release);
        #[cfg(any(test, not(target_os = "windows")))]
        self.update_schedule(result.is_ok(), submitted);
        if let Err(error) = result {
            gpu_owner::phases::timed_log!(error, "GPU owner presentation failed: {error:#}");
        }
        if submitted {
            completed_animations.extend(self.renderer.take_animation_completions());
        }
        (self.report)(RenderOwnerFrame {
            submitted,
            pending,
            #[cfg(target_os = "windows")]
            waiting_for_frame_ready,
            #[cfg(not(target_os = "windows"))]
            autonomous: self.schedule.is_hidden() || self.schedule.is_enabled()
                || self.presentation_clock.is_some()
                || (!submitted && pending
                    && (self.ready_registration.load(Ordering::Acquire) != 0
                        || (self.schedule.is_retrying_submission()
                            && (self.renderer.has_submission_retry() || self.ready_poll_required)))),
            failed: result.is_err(),
            ready_enqueued_at: credit_at,
            completed_animations,
        });
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // This is the GPU owner thread, not the HWND/UI thread. Pair these
        // boundaries with the native close log to distinguish renderer
        // teardown faults from erroneous application-level exit decisions.
        log::debug!(
            target: "gpui_gpu_shutdown",
            "renderer shutdown begin owner_id={} window_id={:?}",
            self.id,
            {
                #[cfg(target_os = "windows")]
                { self.window_id }
                #[cfg(not(target_os = "windows"))]
                { Option::<u64>::None }
            }
        );
        self.queue.close();
        self.ready_registration.store(0, Ordering::Release);
        self.renderer.destroy();
        log::debug!(
            target: "gpui_gpu_shutdown",
            "renderer shutdown completed owner_id={}",
            self.id
        );
        gpu_owner::unregister(self.id);
    }
}

#[cfg(test)]
mod scene_resize_tests {
    use super::resize_matches_scene;

    #[test]
    fn resize_submission_requires_matching_native_generation() {
        assert!(resize_matches_scene(Some(7), 7, false));
        assert!(!resize_matches_scene(Some(7), 6, false));
    }

    #[test]
    fn unversioned_resize_keeps_existing_backend_behavior() {
        assert!(resize_matches_scene(None, 7, false));
        assert!(resize_matches_scene(Some(7), 6, true));
    }
}
