//! One-shot DXGI readiness waits. Only the device owner registers/cancels waits.

use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError},
};

use gfx_core::{Error, Result};
use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Graphics::Direct3D11::ID3D11Fence,
    System::Threading::{
        CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait, PTP_CALLBACK_INSTANCE, PTP_WAIT,
        SetThreadpoolWait, WaitForSingleObject, WaitForThreadpoolWaitCallbacks,
    },
};

type ReadyCallback = Box<dyn FnOnce() + Send + 'static>;

// A missing DXGI wake must not leave the frame producer waiting indefinitely.
// Normal frames still use the signal, not a timer-driven rendering cadence.
const FRAME_READY_RECHECK_MS: i64 = 50;

fn frame_ready_recheck_timeout() -> FILETIME {
    // A negative FILETIME represents a relative timeout in 100 ns units.
    let ticks = (-FRAME_READY_RECHECK_MS * 10_000) as u64;
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

#[derive(Default)]
struct ReadyState {
    ready: bool,
    armed: bool,
    callback: Option<ReadyCallback>,
}

#[derive(Default)]
pub(crate) struct FrameLatencyWait {
    wait: Option<PTP_WAIT>,
    // Stable allocation outlives the native wait and every drained callback.
    state: Box<Mutex<ReadyState>>,
}

impl FrameLatencyWait {
    pub(crate) fn ready(&self, handle: HANDLE) -> Result<bool> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.ready || state.armed {
            return Ok(state.ready);
        }
        // SAFETY: The swapchain owns the live handle. Holding this lock prevents
        // the poll path from competing with an armed native wait for its signal.
        let result = unsafe { WaitForSingleObject(handle, 0) };
        if result == WAIT_OBJECT_0 {
            state.ready = true;
            Ok(true)
        } else if result == WAIT_TIMEOUT {
            Ok(false)
        } else {
            Err(Error::Backend(format!(
                "D3D11 frame-latency readiness query failed: {result:?}"
            )))
        }
    }

    pub(crate) fn arm(&mut self, handle: HANDLE, callback: ReadyCallback) -> Result<()> {
        self.cancel();
        if self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready
        {
            callback();
            return Ok(());
        }
        let wait = if let Some(wait) = self.wait {
            wait
        } else {
            let context = (&raw const *self.state).cast_mut().cast::<c_void>();
            // SAFETY: The boxed context is stable until Drop drains and closes
            // this wait. The callback accesses only its mutex-protected state.
            let wait = unsafe { CreateThreadpoolWait(Some(on_ready), Some(context), None) }
                .map_err(|error| Error::Backend(error.to_string()))?;
            self.wait = Some(wait);
            wait
        };
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.callback = Some(callback);
            state.armed = true;
        }
        let recheck_timeout = frame_ready_recheck_timeout();
        // SAFETY: Both wait and handle remain live until cancel drains callbacks.
        // Windows copies the relative timeout when arming this one-shot wait.
        unsafe { SetThreadpoolWait(wait, Some(handle), Some(&raw const recheck_timeout)) };
        Ok(())
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(wait) = self.wait {
            // SAFETY: Stop new waits while the wait/context are still live.
            unsafe { SetThreadpoolWait(wait, None, None) };
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .callback = None;
            // SAFETY: Drain queued/running callbacks without holding their mutex.
            // Do not cancel queued native callbacks: the OS may already have
            // consumed the auto-reset signal. They must publish its ready credit,
            // while the removed user callback suppresses stale notifications.
            unsafe {
                WaitForThreadpoolWaitCallbacks(wait, false);
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.armed = false;
        state.callback = None;
    }

    pub(crate) fn consume_ready(&mut self) {
        self.cancel();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready = false;
    }

    /// Releases a stalled native wait so one presentation attempt can proceed.
    pub(crate) fn force_ready(&mut self) {
        self.cancel();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready = true;
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        self.consume_ready();
    }
}

impl Drop for FrameLatencyWait {
    fn drop(&mut self) {
        self.cancel();
        if let Some(wait) = self.wait.take() {
            // SAFETY: cancel drained every callback; the context is still live.
            unsafe { CloseThreadpoolWait(wait) };
        }
    }
}

unsafe extern "system" fn on_ready(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _wait: PTP_WAIT,
    result: u32,
) {
    // SAFETY: arm passes the stable boxed mutex; Drop drains us before freeing it.
    let state = unsafe { &*context.cast::<Mutex<ReadyState>>() };
    let callback = {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        state.armed = false;
        if result == WAIT_OBJECT_0.0 {
            state.ready = true;
        }
        // Timeout only wakes the owner to recheck the original DXGI handle.
        // Only a real signal grants permission to submit the next frame.
        state.callback.take()
    };
    if let Some(callback) = callback {
        // A panic must not unwind through a native callback boundary.
        if catch_unwind(AssertUnwindSafe(callback)).is_err() {
            log::error!("D3D11 frame-ready notification panicked");
        }
    }
}

/// A submission can be re-armed by a newer window generation without
/// registering another native wait. Completion is not a reusable frame credit.
#[derive(Default)]
pub(crate) struct SubmissionWake {
    state: Mutex<ReadyState>,
}

impl SubmissionWake {
    pub(crate) fn register(
        fence: ID3D11Fence, value: u64, callback: ReadyCallback,
    ) -> Result<Arc<Self>> {
        let signal = Arc::new(Self::default());
        signal.arm(callback);
        // SAFETY: A private auto-reset event, retained in the callback context
        // until the GPU signals it, even if the renderer is destroyed meanwhile.
        let event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|error| Error::Backend(error.to_string()))?;
        let context = Box::new(SubmissionWaitContext {
            signal: signal.clone(), event, _fence: fence.clone(),
        });
        let ptr = Box::into_raw(context);
        // SAFETY: ptr owns a stable context. No callback can run until armed.
        let wait = match unsafe { CreateThreadpoolWait(Some(on_submission_ready), Some(ptr.cast()), None) } {
            Ok(wait) => wait,
            Err(error) => {
                // SAFETY: No wait exists and ownership is still ours.
                drop(unsafe { Box::from_raw(ptr) });
                return Err(Error::Backend(error.to_string()));
            }
        };
        // SAFETY: The event and fence remain live in the context. The wait
        // has not yet been armed, so failure can clean both up synchronously.
        if let Err(error) = unsafe { fence.SetEventOnCompletion(value, event) } {
            unsafe {
                CloseThreadpoolWait(wait);
                drop(Box::from_raw(ptr));
            }
            return Err(Error::Backend(error.to_string()));
        }
        // SAFETY: A successful registration transfers the context to the
        // one-shot wait callback. Never access ptr or wait after arming.
        unsafe { SetThreadpoolWait(wait, Some(event), None) };
        Ok(signal)
    }

    pub(crate) fn arm(&self, callback: ReadyCallback) {
        let callback = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.ready { Some(callback) } else {
                state.callback = Some(callback);
                None
            }
        };
        if let Some(callback) = callback { callback(); }
    }

    fn complete(&self) {
        let callback = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.ready = true;
            state.callback.take()
        };
        if let Some(callback) = callback {
            if catch_unwind(AssertUnwindSafe(callback)).is_err() {
                log::error!("DX11 submission-ready notification panicked");
            }
        }
    }
}

struct SubmissionWaitContext {
    signal: Arc<SubmissionWake>,
    event: HANDLE,
    _fence: ID3D11Fence,
}

impl Drop for SubmissionWaitContext {
    fn drop(&mut self) {
        // SAFETY: unique private event, no further GPU signal is pending
        // after successful completion (or registration was never accepted).
        let _ = unsafe { CloseHandle(self.event) };
    }
}

unsafe extern "system" fn on_submission_ready(
    _instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    wait: PTP_WAIT,
    _result: u32,
) {
    // SAFETY: Only one native callback can run: no timeout and no re-arm.
    // Closing a wait with an outstanding callback defers its destruction
    // until the callback returns. Do not wait for this callback from itself.
    let context = unsafe { Box::from_raw(context.cast::<SubmissionWaitContext>()) };
    unsafe {
        SetThreadpoolWait(wait, None, None);
        CloseThreadpoolWait(wait);
    }
    context.signal.complete();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{CreateEventW, SetEvent},
    };

    struct Event(HANDLE);

    impl Event {
        fn new() -> Self {
            // SAFETY: unnamed auto-reset event, owned until Drop.
            Self(unsafe { CreateEventW(None, false, false, None) }.unwrap())
        }

        fn signal(&self) {
            // SAFETY: the event remains live.
            unsafe { SetEvent(self.0) }.unwrap();
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: tests drop their waiter before this event.
            unsafe { CloseHandle(self.0) }.unwrap();
        }
    }

    #[test]
    fn forced_readiness_releases_one_stalled_credit_until_present_consumes_it() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        pacing.force_ready();
        assert!(receiver.try_recv().is_err());
        assert!(pacing.ready(event.0).unwrap());
        pacing.consume_ready();
        assert!(!pacing.ready(event.0).unwrap());
    }

    #[test]
    fn signal_is_consumed_once_and_credit_survives_until_present() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        let (sender, receiver) = mpsc::channel();
        assert!(!pacing.ready(event.0).unwrap());
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        assert!(!pacing.ready(event.0).unwrap());
        event.signal();
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pacing.ready(event.0).unwrap());
        assert!(pacing.ready(event.0).unwrap());
        // SAFETY: live auto-reset event; the registered wait consumed its signal.
        assert_eq!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_TIMEOUT);
        pacing.consume_ready();
        assert!(!pacing.ready(event.0).unwrap());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn missing_native_signal_wakes_owner_without_inventing_credit() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        for _ in 0..3 {
            let (sender, receiver) = mpsc::channel();
            pacing
                .arm(event.0, Box::new(move || sender.send(()).unwrap()))
                .unwrap();

            // A missing DXGI signal must not strand the GPU owner in waiting=true.
            receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(!pacing.ready(event.0).unwrap());
            assert!(receiver.try_recv().is_err());
        }

        // Recovery must not steal the next real auto-reset signal.
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        event.signal();
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pacing.ready(event.0).unwrap());
        pacing.consume_ready();
        assert!(!pacing.ready(event.0).unwrap());
    }

    #[test]
    fn live_resize_must_preserve_first_present_ready_credit() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        // Auto-reset DXGI readiness can be consumed by a native async wait
        // BEFORE ResizeBuffers. The resized HWND must retain that credit for its
        // first real Present, which itself may be required to signal again.
        event.signal();
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pacing.ready(event.0).unwrap());

        // This models the pre-ResizeBuffers cancel: queued callbacks drain, but
        // any ready credit acquired from the OS remains valid.
        pacing.cancel();
        assert!(pacing.ready(event.0).unwrap());
        assert_eq!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_TIMEOUT);
        // Only a successful Present is allowed to consume the credit.
        pacing.consume_ready();
        assert!(!pacing.ready(event.0).unwrap());
    }

    #[test]
    fn cancellation_does_not_lose_a_signal_already_consumed_by_the_native_wait() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        for _ in 0..128 {
            pacing.arm(event.0, Box::new(|| {})).unwrap();
            event.signal();
            pacing.cancel();
            assert!(pacing.ready(event.0).unwrap());
            pacing.consume_ready();
        }
    }

    #[test]
    fn replacement_reset_and_drop_cancel_pending_callbacks() {
        let event = Event::new();
        let mut pacing = FrameLatencyWait::default();
        let (old_sender, old_receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || old_sender.send(()).unwrap()))
            .unwrap();
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        event.signal();
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            old_receiver
                .recv_timeout(Duration::from_millis(20))
                .is_err()
        );
        pacing.reset();
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        pacing.reset();
        event.signal();
        assert!(receiver.recv_timeout(Duration::from_millis(20)).is_err());
        assert!(pacing.ready(event.0).unwrap());
        pacing.consume_ready();
        let (sender, receiver) = mpsc::channel();
        pacing
            .arm(event.0, Box::new(move || sender.send(()).unwrap()))
            .unwrap();
        drop(pacing);
        event.signal();
        assert!(receiver.recv_timeout(Duration::from_millis(20)).is_err());
    }
}
