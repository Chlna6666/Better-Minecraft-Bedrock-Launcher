//! GPU ownership. Only immutable scenes and typed control work cross this boundary.
//!
//! Every window's device, pipelines, targets and extension renderers are created, consumed and
//! destroyed on the same GPU thread. Keeping one thread also preserves the thread-local device
//! and pipeline registries shared by windows on every supported Nova platform.
//! Thread-affine backend state cannot be scheduled on a work-stealing background executor;
//! application shutdown explicitly drains and joins this platform lifecycle thread.

use parking_lot::Mutex;
#[cfg(not(target_os = "windows"))]
use std::thread::ThreadId;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    ActivePresentationFrame, DevicePixels, GpuSpecs, GpuiMemoryTrimLevel, PresentationPacket, Size,
    platform::{NovaRenderer, frame::ActivePresentationTiming},
};
use anyhow::{Result, anyhow};
#[cfg(target_os = "windows")]
use futures::channel::oneshot;

mod queue;
mod schedule;

#[cfg(all(test, target_os = "windows"))]
mod tests;
mod worker;

use queue::{Command, DrawableResize, Queue};
use worker::{Entry, Worker};

#[derive(Debug)]
#[doc(hidden)]
pub struct RenderOwnerFrame {
    pub submitted: bool,
    pub pending: bool,
    /// Readiness is owned by a callback or a pending-submission retry deadline;
    /// speculative DWM ticks would duplicate that per-window continuation.
    #[cfg(target_os = "windows")]
    pub waiting_for_frame_ready: bool,
    #[cfg(not(target_os = "windows"))]
    pub autonomous: bool,
    pub failed: bool,
    pub ready_enqueued_at: Option<Instant>,
    pub completed_animations: smallvec::SmallVec<[crate::SceneAnimationCompletion; 4]>,
}

#[derive(Default)]
struct Status {
    pending: AtomicBool,
    submitted: AtomicBool,
    /// Only the affected window stops speculative ticks while readiness has
    /// an owner continuation; unrelated windows remain runnable.
    #[cfg(target_os = "windows")]
    waiting_for_frame_ready: AtomicBool,
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

struct Executor {
    sender: Sender<Job>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

static EXECUTOR: OnceLock<Result<Executor, std::io::Error>> = OnceLock::new();

fn sender() -> Result<&'static Sender<Job>> {
    EXECUTOR
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<Job>();
            let worker = thread::Builder::new()
                .name("gpui-gpu-owner".into())
                .spawn(move || {
                    let mut worker = Worker::default();
                    loop {
                        let received = match worker.next_deadline() {
                            Some(deadline) => receiver
                                .recv_timeout(deadline.saturating_duration_since(Instant::now())),
                            None => receiver
                                .recv()
                                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                        };
                        match received {
                            Ok(job) => {
                                let _dispatch = crate::diagnostics::gpu_owner::Dispatch::start();
                                job(&mut worker);
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                        if worker.is_closing() {
                            break;
                        }
                        worker.present_due();
                    }
                })?;
            Ok(Executor {
                sender,
                worker: Mutex::new(Some(worker)),
            })
        })
        .as_ref()
        .map(|executor| &executor.sender)
        .map_err(|error| anyhow!("failed to start GPU owner: {error}"))
}

/// Queues device and pipeline preparation, overlapping GPU and native/UI startup.
///
/// The job and subsequent window initialization use the same GPU thread and device registry.
/// Preparation errors are logged here; window initialization retries uncached failures.
///
/// # Errors
///
/// Returns an error if the GPU owner cannot start or accept the preparation job.
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "nova-gfx-vulkan")))]
#[doc(hidden)]
pub fn prepare_renderer(options: crate::RendererOptions) -> Result<()> {
    let enqueued_at = Instant::now();
    sender()?
        .send(Box::new(move |_| {
            let started_at = Instant::now();
            log::info!(
                "GPUI renderer preparation queue_wait_us={}",
                started_at
                    .saturating_duration_since(enqueued_at)
                    .as_micros()
            );
            match NovaRenderer::prepare_renderer(&options) {
                Ok(()) => log::info!(
                    "GPUI renderer preparation completed: backend={} elapsed_ms={}",
                    options.backend,
                    started_at.elapsed().as_millis(),
                ),
                Err(error) => log::warn!("GPUI renderer preparation failed: {error:#}"),
            }
        }))
        .map_err(|_| anyhow!("GPU owner stopped before renderer preparation"))
}

/// Schedule only the Linux renderer whose device and pipelines need no native surface.
/// Do not prepare a fallback in parallel or create an EGL context for a different display.
///
/// # Errors
/// Returns an error if the GPU owner cannot enqueue preparation.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn prepare_linux_window_renderer(options: &crate::RendererOptions) -> Result<()> {
    #[cfg(feature = "nova-gfx-vulkan")]
    {
        use crate::RendererBackend;
        let requested = match options.backend {
            RendererBackend::Auto => RendererBackend::platform_default(),
            requested => requested,
        };
        if requested == RendererBackend::NovaVulkan {
            return prepare_renderer(crate::RendererOptions {
                backend: requested,
                ..options.clone()
            });
        }
    }
    #[cfg(not(feature = "nova-gfx-vulkan"))]
    let _ = options;
    Ok(())
}

/// Drains window resources and joins the GPU owner after the native/UI event loops exit.
pub(crate) fn shutdown(_service_driver_messages: impl Fn()) {
    let Some(Ok(executor)) = EXECUTOR.get() else {
        return;
    };
    let Some(worker) = executor.worker.lock().take() else {
        return;
    };
    if executor.sender.send(Box::new(Worker::shutdown)).is_err() {
        log::debug!("GPU owner already stopped before shutdown");
    }
    #[cfg(target_os = "windows")]
    while !worker.is_finished() {
        _service_driver_messages();
        thread::sleep(Duration::from_millis(1));
    }
    if worker.join().is_err() {
        log::error!("GPU owner panicked during shutdown");
    }
}

/// A window-side producer. It contains no renderer or backend handle.
#[doc(hidden)]
pub struct RenderOwner {
    id: u64,
    queue: Arc<Queue>,
    sender: Sender<Job>,
    #[cfg(not(target_os = "windows"))]
    owner_thread: ThreadId,
    status: Arc<Status>,
    gpu_specs: GpuSpecs,
    pending_drawable_size: Mutex<Option<DrawableResize>>,
    #[cfg(not(target_os = "windows"))]
    atlas: Arc<dyn crate::PlatformAtlas>,
    #[cfg(not(target_os = "windows"))]
    viewport_size: Size<DevicePixels>,
}

impl RenderOwner {
    #[cfg(not(target_os = "windows"))]
    pub(crate) fn new(
        create: impl FnOnce() -> Result<NovaRenderer> + Send + 'static,
        report: Arc<dyn Fn(RenderOwnerFrame) + Send + Sync>,
    ) -> Result<Self> {
        let (reply, receiver) = mpsc::sync_channel(1);
        let sender = sender()?.clone();
        let owner_sender = sender.clone();
        sender
            .send(Box::new(move |worker| {
                let result = Self::create(worker, create, Box::new(()), report, owner_sender);
                if reply.send(result).is_err() {
                    log::debug!("GPU owner initialization caller dropped");
                }
            }))
            .map_err(|_| anyhow!("GPU owner stopped before initialization"))?;
        receiver
            .recv()
            .map_err(|_| anyhow!("GPU owner initialization failed"))?
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn initialize(
        create: impl FnOnce() -> Result<NovaRenderer> + Send + 'static,
        keep_alive: Box<dyn std::any::Any + Send>,
        report: Arc<dyn Fn(RenderOwnerFrame) + Send + Sync>,
        reply: oneshot::Sender<Result<Self>>,
    ) -> Result<()> {
        let enqueued_at = Instant::now();
        let sender = sender()?.clone();
        let owner_sender = sender.clone();
        sender
            .send(Box::new(move |worker| {
                log::info!(
                    "GPUI renderer initialization queue_wait_us={}",
                    enqueued_at.elapsed().as_micros()
                );
                let result = Self::create(worker, create, keep_alive, report, owner_sender);
                if reply.send(result).is_err() {
                    log::debug!("GPU owner initialization receiver was dropped");
                }
            }))
            .map_err(|_| anyhow!("GPU owner stopped before initialization"))
    }

    fn create(
        worker: &mut Worker,
        create: impl FnOnce() -> Result<NovaRenderer>,
        keep_alive: Box<dyn std::any::Any + Send>,
        report: Arc<dyn Fn(RenderOwnerFrame) + Send + Sync>,
        sender: Sender<Job>,
    ) -> Result<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let renderer = create()?;
        let gpu_specs = renderer.gpu_specs();
        #[cfg(not(target_os = "windows"))]
        let atlas = renderer.platform_atlas();
        #[cfg(not(target_os = "windows"))]
        let viewport_size = renderer.viewport_size();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let queue = Arc::new(Queue::default());
        let status = Arc::new(Status::default());
        worker.insert(
            id,
            Entry::new(renderer, queue.clone(), status.clone(), keep_alive, report),
        );
        Ok(Self {
            id,
            queue,
            sender,
            #[cfg(not(target_os = "windows"))]
            owner_thread: thread::current().id(),
            status,
            gpu_specs,
            pending_drawable_size: Mutex::new(None),
            #[cfg(not(target_os = "windows"))]
            atlas,
            #[cfg(not(target_os = "windows"))]
            viewport_size,
        })
    }

    fn enqueue(&self, command: Command) -> Result<()> {
        let id = self.id;
        let sender = self.sender.clone();
        self.queue.enqueue(command, move || {
            sender
                .send(Box::new(move |worker| worker.drain(id)))
                .map_err(|_| anyhow!("GPU owner has stopped"))
        })
    }

    pub(super) fn control(&self, operation: impl FnOnce(&mut NovaRenderer) + Send + 'static) -> Result<()> {
        self.enqueue(Command::Call(Box::new(operation)))
    }

    fn submit(
        &self,
        packet: PresentationPacket,
        framebuffer_only: bool,
        resize: Option<DrawableResize>,
    ) -> Result<bool> {
        // Every native window shares its UI event thread with other windows.
        // Even the first immutable packet transfers ownership immediately;
        // the GPU owner's report/WSI commit, not a UI-thread recv, determines
        // successful presentation. Error reports schedule a fresh UI commit.
        self.status.pending.store(true, Ordering::Release);
        if let Err(error) = self.enqueue(Command::Draw {
            packet,
            framebuffer_only,
            reply: None,
            resize,
        }) {
            self.status.pending.store(false, Ordering::Release);
            if let Some(resize) = resize {
                *self.pending_drawable_size.lock() = Some(resize);
            }
            return Err(error);
        }
        Ok(false)
    }

    /// Covers a native client area that grew ahead of the committed drawable with the
    /// last presented frame. Coalesced latest-wins on the GPU owner; backends whose
    /// compositor retains the published content ignore it.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn cover_native_resize(&self, size: Size<DevicePixels>) {
        if let Err(error) = self.enqueue(Command::Cover { size }) {
            log::trace!("discarding native resize cover after shutdown: {error:#}");
        }
    }

    #[doc(hidden)]
    pub fn draw(&self, packet: PresentationPacket) -> Result<bool> {
        let resize = self.pending_drawable_size.lock().take();
        self.submit(packet, false, resize)
    }

    #[doc(hidden)]
    pub fn present_framebuffer_only(&self, packet: PresentationPacket) -> Result<bool> {
        self.submit(packet, true, None)
    }

    #[doc(hidden)]
    pub fn present_active_frame(
        &self,
        now: Instant,
        timing: Option<ActivePresentationTiming>,
    ) -> Result<Option<ActivePresentationFrame>> {
        if !self.has_active_presentation_animations() {
            return Ok(None);
        }
        self.enqueue(Command::Tick(now, timing))?;
        Ok(Some(ActivePresentationFrame {
            // Enqueueing is not a completed sample. The GPU report owns continuation after it
            // knows whether damage or timelines remain, including the animation's final frame.
            continues: false,
            completed_animations: smallvec::SmallVec::new(),
        }))
    }

    #[doc(hidden)]
    pub fn has_active_presentation_animations(&self) -> bool {
        #[cfg(target_os = "windows")]
        if self.status.waiting_for_frame_ready.load(Ordering::Acquire) {
            return false;
        }
        self.status.pending.load(Ordering::Acquire)
    }

    /// The UI producer can latch dirty work instead of rebuilding a scene while
    /// the owner is waiting on a native present credit or a resource retry.
    /// The first-frame and native resize paths retain their separate liveness rules.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn ui_frame_backpressured(&self) -> bool {
        self.status.submitted.load(Ordering::Acquire)
            && self.status.waiting_for_frame_ready.load(Ordering::Acquire)
    }

    /// True when an immutable GPU frame was queued but no submission report has arrived.
    /// In particular, a Windows first frame is queued rather than synchronously presented.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn has_pending_gpu_work(&self) -> bool {
        self.status.pending.load(Ordering::Acquire)
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn set_live_resize_active(&self, active: bool) {
        if let Err(error) = self.control(move |renderer| renderer.set_live_resize_active(active)) {
            log::warn!("failed to update Windows live-resize state: {error:#}");
        }
    }

    /// Accepts a resize in command order; target recreation runs on the next GPU frame
    /// whose Scene belongs to the same native geometry generation.
    #[doc(hidden)]
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>, epoch: u64) {
        *self.pending_drawable_size.lock() = Some(DrawableResize {
            size,
            epoch: Some(epoch),
        });
        #[cfg(not(target_os = "windows"))]
        {
            self.viewport_size = size;
        }
    }

    /// Unversioned Linux/FreeBSD native resize; pair the latest extent with the next
    /// UI scene instead of borrowing the Windows native geometry epoch.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn update_drawable_size_unversioned(&mut self, size: Size<DevicePixels>) {
        *self.pending_drawable_size.lock() = Some(DrawableResize { size, epoch: None });
        self.viewport_size = size;
    }

    #[doc(hidden)]
    pub fn set_frame_interval(&self, interval: Option<Duration>) {
        if let Err(error) = self.control(move |renderer| renderer.set_frame_interval(interval)) {
            log::error!("failed to queue GPU frame interval: {error:#}");
        }
    }

    #[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
    pub(super) fn presentation_feedback_mailbox(&self) -> Result<Arc<Mutex<Option<gfx_core::PresentationFeedback>>>> {
        let mailbox = Arc::new(Mutex::new(None));
        let owner_mailbox = mailbox.clone();
        self.control(move |renderer| renderer.set_presentation_feedback_mailbox(owner_mailbox))?;
        Ok(mailbox)
    }

    /// Supplies native display cadence, or pauses autonomous presentation while hidden.
    /// Windows retains DWM-driven ticks; Linux native owners update this on display/visibility changes.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn set_presentation_interval(&self, interval: Option<Duration>) {
        if let Err(error) = self.enqueue(Command::PresentationInterval(interval)) {
            log::error!("failed to queue GPU presentation cadence: {error:#}");
        }
    }

    /// A native frame source can wake GPU sampling without borrowing any UI/native window state.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn presentation_tick_sender(&self) -> Arc<dyn Fn() + Send + Sync> {
        let id = self.id;
        let queue = self.queue.clone();
        let sender = self.sender.clone();
        let status = self.status.clone();
        Arc::new(move || {
            if !status.pending.load(Ordering::Acquire) {
                return;
            }
            if let Err(error) = queue.enqueue(Command::Tick(Instant::now(), None), || {
                sender
                    .send(Box::new(move |worker| worker.drain(id)))
                    .map_err(|_| anyhow!("GPU owner stopped"))
            }) {
                log::trace!("discarding native GPU tick after shutdown: {error:#}");
            }
        })
    }

    /// Arms the native frame callback before a buffer submission, without a separate surface commit.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn set_presentation_clock(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        if let Err(error) = self.enqueue(Command::PresentationClock(callback)) {
            log::error!("failed to queue native presentation clock: {error:#}");
        }
    }

    #[doc(hidden)]
    pub fn set_presentation_visibility(&self, visible: bool) {
        if let Err(error) = self.enqueue(Command::PresentationVisibility(visible)) {
            log::error!("failed to queue native presentation visibility: {error:#}");
        }
    }

    #[doc(hidden)]
    pub fn update_transparency(&self, transparent: bool) {
        if let Err(error) = self.enqueue(Command::Transparency(transparent)) {
            log::error!("failed to queue GPU transparency: {error:#}");
        }
    }

    #[doc(hidden)]
    pub fn trim_gpui_memory(&self, level: GpuiMemoryTrimLevel) {
        if let Err(error) = self.control(move |renderer| renderer.trim_gpui_memory(level)) {
            log::error!("failed to queue GPU memory trim: {error:#}");
        }
    }

    #[doc(hidden)]
    pub fn gpu_specs(&self) -> GpuSpecs {
        self.gpu_specs.clone()
    }

    #[cfg(not(target_os = "windows"))]
    pub(super) fn platform_atlas(&self) -> Arc<dyn crate::PlatformAtlas> {
        self.atlas.clone()
    }

    #[cfg(not(target_os = "windows"))]
    pub(super) fn viewport_size(&self) -> Size<DevicePixels> {
        self.viewport_size
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn has_submitted_frame(&self) -> bool {
        self.status.submitted.load(Ordering::Acquire)
    }
}

impl Drop for RenderOwner {
    fn drop(&mut self) {
        if self.queue.is_closed() {
            return;
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        if let Err(error) = self.enqueue(Command::Shutdown(reply)) {
            if self.queue.is_closed() {
                log::trace!("GPU renderer was closed by application shutdown");
            } else {
                log::error!("failed to shut down GPU renderer: {error:#}");
            }
            return;
        }
        // On Windows, closing a child HWND must never wait for DX12/Vulkan
        // swapchain retirement on the UI message thread. The GPU owner holds its
        // own native-window keep_alive until this ordered Shutdown is executed.
        // Dropping receiver only detaches acknowledgment; it does NOT cancel
        // owner-side resource destruction. Global GPU shutdown still joins it.
        #[cfg(target_os = "windows")]
        drop(receiver);
        #[cfg(not(target_os = "windows"))]
        if thread::current().id() != self.owner_thread && receiver.recv().is_err() {
            log::error!("GPU owner stopped before renderer shutdown completed");
        }
    }
}
