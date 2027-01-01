//! Native frame/completion bridge to the shared, backend-neutral GPU owner.
//! Wayland/X11 protocol objects remain on their native thread.
use super::{
    NovaRenderer, PlatformAtlas,
    frame::PlatformFrameRequestSender,
    render_owner::{RenderOwner, RenderOwnerFrame},
};
use crate::{
    ActivePresentationFrame, DevicePixels, GpuSpecs, GpuiMemoryTrimLevel, PlatformFrameRequest,
    PlatformFrameResult, PresentationPacket, SceneAnimationCompletionSender, Size,
};
use anyhow::Result;
use parking_lot::Mutex;
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
type NativePresentationWake = Arc<dyn Fn() + Send + Sync>;

#[doc(hidden)]
pub struct OwnedNovaRenderer {
    owner: Option<RenderOwner>,
    frame_requests: Arc<Mutex<Option<PlatformFrameRequestSender>>>,
    animation_completions: Arc<Mutex<Option<SceneAnimationCompletionSender>>>,
    #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
    native_presentation_wake: Arc<Mutex<Option<NativePresentationWake>>>,
    presentation_interval: Cell<Option<Duration>>,
    presentation_visible: Cell<bool>,
}

impl OwnedNovaRenderer {
    #[doc(hidden)]
    pub fn new(
        create: impl FnOnce() -> Result<NovaRenderer> + Send + 'static,
    ) -> Result<Self> {
        let frame_requests = Arc::new(Mutex::new(None::<PlatformFrameRequestSender>));
        let animation_completions = Arc::new(Mutex::new(None::<SceneAnimationCompletionSender>));
        let requests = frame_requests.clone();
        let completions = animation_completions.clone();
        #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
        let native_presentation_wake = Arc::new(Mutex::new(None::<NativePresentationWake>));
        #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
        let native_wake = native_presentation_wake.clone();
        let report = Arc::new(move |frame: RenderOwnerFrame| {
            if frame.submitted {
                if let Some(sender) = completions.lock().clone() {
                    for completion in frame.completed_animations {
                        if sender.unbounded_send(completion).is_err() {
                            log::trace!("GPU animation completion receiver closed");
                            break;
                        }
                    }
                }
            }
            #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
            if frame.pending && !frame.autonomous && !frame.failed {
                if let Some(wake) = native_wake.lock().clone() {
                    wake();
                    return;
                }
            }
            if (frame.pending && !frame.autonomous) || frame.failed {
                if let Some(sender) = requests.lock().clone()
                    && !sender.request(if frame.failed {
                        PlatformFrameRequest::ui_commit()
                    } else {
                        PlatformFrameRequest::presentation()
                    })
                {
                    log::trace!("GPU frame request receiver closed");
                }
            }
        });
        let owner = RenderOwner::new(create, report)?;
        Ok(Self {
            owner: Some(owner),
            frame_requests,
            animation_completions,
            #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
            native_presentation_wake,
            presentation_interval: Cell::new(None),
            presentation_visible: Cell::new(false),
        })
    }

    fn owner(&self) -> &RenderOwner {
        self.owner
            .as_ref()
            .expect("native window does not render after destroying its GPU owner")
    }

    #[doc(hidden)]
    pub fn draw(&mut self, packet: PresentationPacket) -> PlatformFrameResult {
        self.submitted(self.owner().draw(packet))
    }

    #[doc(hidden)]
    pub fn present_framebuffer_only(
        &mut self,
        packet: PresentationPacket,
    ) -> PlatformFrameResult {
        self.submitted(self.owner().present_framebuffer_only(packet))
    }

    fn submitted(&self, result: Result<bool>) -> PlatformFrameResult {
        match result {
            Ok(true) => PlatformFrameResult::Submitted,
            // enqueue success transfers the packet even before the first
            // native present. Deferred means ownership was not transferred.
            Ok(false) => PlatformFrameResult::Queued,
            Err(error) => {
                log::error!("failed to submit GPU presentation: {error:#}");
                PlatformFrameResult::Deferred
            }
        }
    }

    #[doc(hidden)]
    pub fn present_active_frame(
        &self,
        now: Instant,
    ) -> Result<Option<ActivePresentationFrame>> {
        self.owner().present_active_frame(now, None)
    }

    #[doc(hidden)]
    pub fn has_active_presentation_animations(&self) -> bool {
        self.owner().has_active_presentation_animations()
    }

    #[cfg(all(feature = "x11", any(target_os = "linux", target_os = "freebsd")))]
    #[doc(hidden)]
    pub fn set_native_presentation_wake(&self, wake: NativePresentationWake) {
        *self.native_presentation_wake.lock() = Some(wake);
    }

    #[doc(hidden)]
    pub fn set_frame_request_sender(&self, sender: PlatformFrameRequestSender) {
        *self.frame_requests.lock() = Some(sender);
    }

    #[doc(hidden)]
    pub fn set_animation_completion_sender(&self, sender: SceneAnimationCompletionSender) {
        *self.animation_completions.lock() = Some(sender);
    }

    #[doc(hidden)]
    pub fn set_frame_interval(&self, interval: Option<std::time::Duration>) {
        self.owner().set_frame_interval(interval);
    }

    /// Updates the native display cadence. `None` suspends deadline-driven continuation.
    #[doc(hidden)]
    pub fn set_presentation_interval(&self, interval: Option<Duration>) {
        if self.presentation_interval.replace(interval) != interval {
            self.owner().set_presentation_interval(interval);
        }
    }

    #[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
    #[doc(hidden)]
    pub fn presentation_feedback_mailbox(&self) -> Result<Arc<Mutex<Option<gfx_core::PresentationFeedback>>>> {
        self.owner().presentation_feedback_mailbox()
    }

    #[doc(hidden)]
    #[cfg(all(feature = "wayland", any(target_os = "linux", target_os = "freebsd")))]
    pub fn queue_wayland_surface_commit(&self, commit: impl FnOnce(bool) + Send + 'static) -> Result<()> {
        self.owner.as_ref().ok_or_else(|| anyhow::anyhow!("Wayland window has closed"))?
            .control(move |renderer| commit(renderer.has_submitted_wayland_buffer()))
    }

    #[doc(hidden)]
    pub fn presentation_tick_sender(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.owner().presentation_tick_sender()
    }

    #[doc(hidden)]
    pub fn set_presentation_clock(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.owner().set_presentation_clock(callback);
    }

    #[doc(hidden)]
    pub fn set_presentation_visibility(&self, visible: bool) {
        if self.presentation_visible.replace(visible) != visible {
            self.owner().set_presentation_visibility(visible);
        }
    }

    #[doc(hidden)]
    pub fn platform_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.owner().platform_atlas()
    }

    #[doc(hidden)]
    pub fn viewport_size(&self) -> Size<DevicePixels> {
        self.owner().viewport_size()
    }

    #[doc(hidden)]
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        if let Err(error) = self.resize(size) {
            log::error!("failed to queue GPU resize: {error:#}");
        }
    }

    /// Queues the new drawable extent; GPU target recreation is deferred to presentation.
    #[doc(hidden)]
    pub fn resize(&mut self, size: Size<DevicePixels>) -> Result<()> {
        self.owner
            .as_mut()
            .expect("live GPU owner")
            .update_drawable_size_unversioned(size);
        Ok(())
    }

    #[doc(hidden)]
    pub fn update_transparency(&self, transparent: bool) {
        self.owner().update_transparency(transparent);
    }

    #[doc(hidden)]
    pub fn gpu_specs(&self) -> Result<GpuSpecs> {
        Ok(self.owner().gpu_specs())
    }

    #[doc(hidden)]
    pub fn trim_gpui_memory(&self, level: GpuiMemoryTrimLevel) {
        self.owner().trim_gpui_memory(level);
    }

    #[doc(hidden)]
    pub fn destroy(&mut self) {
        // RenderOwner waits for its destruction barrier before the native surface is released.
        self.owner.take();
    }
}
