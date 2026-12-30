#![expect(
    unsafe_code,
    reason = "local task scheduling enforces thread affinity around async-task internals"
)]

use async_task::Runnable;
use std::{
    future::Future,
    mem::ManuallyDrop,
    panic::Location,
    pin::Pin,
    task::{Context, Poll},
    thread::{self, ThreadId},
};

/// Variant of `async_task::spawn_local` that includes the source location of the spawn in panics.
///
/// Copy-modified from:
/// <https://github.com/smol-rs/async-task/blob/ca9dbe1db9c422fd765847fa91306e30a6bb58a9/src/runnable.rs#L405>
#[track_caller]
pub(super) fn spawn_local_tracked<Fut, S>(
    future: Fut,
    schedule: S,
) -> (Runnable<()>, async_task::Task<Fut::Output, ()>)
where
    Fut: Future + 'static,
    Fut::Output: 'static,
    S: async_task::Schedule<()> + Send + Sync + 'static,
{
    #[inline]
    fn thread_id() -> ThreadId {
        std::thread_local! {
            static ID: ThreadId = thread::current().id();
        }
        ID.try_with(|id| *id)
            .unwrap_or_else(|_| thread::current().id())
    }

    struct Checked<F> {
        id: ThreadId,
        inner: ManuallyDrop<F>,
        location: &'static Location<'static>,
    }

    impl<F> Drop for Checked<F> {
        fn drop(&mut self) {
            assert!(
                self.id == thread_id(),
                "local task dropped by a thread that didn't spawn it. Task spawned at {}",
                self.location
            );
            unsafe { ManuallyDrop::drop(&mut self.inner) };
        }
    }

    impl<F: Future> Future for Checked<F> {
        type Output = F::Output;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            #[cfg(feature = "profiler")]
            let mut _profile = None;
            // Project first: Pin::deref would borrow the whole suspended future
            // before projecting its inner field. See async-task #113.
            let inner = unsafe {
                self.map_unchecked_mut(|this| {
                    assert!(
                        this.id == thread_id(),
                        "local task polled by a thread that didn't spawn it. Task spawned at {}",
                        this.location
                    );
                    #[cfg(feature = "profiler")]
                    {
                        _profile = Some(
                            crate::diagnostics::foreground_profiler::ForegroundWorkSpan::task_poll(
                                this.location,
                            ),
                        );
                    }
                    &mut *this.inner
                })
            };
            inner.poll(cx)
        }
    }

    // Wrap the future into one that checks which thread it's on.
    let future = Checked {
        id: thread_id(),
        inner: ManuallyDrop::new(future),
        location: Location::caller(),
    };

    unsafe { async_task::spawn_unchecked(future, schedule) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::poll_fn, sync::mpsc};

    #[test]
    fn local_task_mutable_borrow_survives_yield() {
        let (sender, receiver) = mpsc::channel();
        let (runnable, task) = spawn_local_tracked(
            async {
                let mut value = 1;
                let borrowed = &mut value;
                let mut yielded = false;
                poll_fn(move |cx| {
                    if yielded {
                        Poll::Ready(())
                    } else {
                        yielded = true;
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                })
                .await;
                *borrowed += 1;
                value
            },
            move |runnable| sender.send(runnable).expect("schedule local task"),
        );

        assert!(runnable.run());
        assert!(!receiver.try_recv().expect("reschedule local task").run());
        assert_eq!(futures::executor::block_on(task), 2);
    }

    #[test]
    fn local_task_cloned_waker_keeps_identity() {
        let (sender, receiver) = mpsc::channel();
        let mut previous: Option<std::task::Waker> = None;
        let (runnable, task) = spawn_local_tracked(
            poll_fn(move |cx| {
                let cloned = cx.waker().clone();
                assert!(cx.waker().will_wake(&cloned));
                if let Some(previous) = previous.take() {
                    assert!(cx.waker().will_wake(&previous));
                    Poll::Ready(())
                } else {
                    previous = Some(cloned);
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            }),
            move |runnable| sender.send(runnable).expect("schedule local task"),
        );

        assert!(runnable.run());
        assert!(!receiver.try_recv().expect("reschedule local task").run());
        futures::executor::block_on(task);
    }
}
