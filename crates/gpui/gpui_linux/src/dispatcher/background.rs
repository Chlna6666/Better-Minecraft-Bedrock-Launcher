//! Demand-driven GPUI background workers; the native timer remains independent.
use async_task::Runnable;
use parking_lot::Mutex;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

const SATURATED: usize = usize::MAX;

struct Demand {
    /// Counts queued and currently polled runnables, not async Tasks. Once all
    /// workers exist this becomes a permanent sentinel: the hot path no longer
    /// contends on a shared read-modify-write counter.
    outstanding: AtomicUsize,
    started: AtomicUsize,
}

impl Demand {
    #[inline]
    fn reserve(&self) -> Option<usize> {
        self.outstanding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count != SATURATED).then(|| {
                    count
                        .checked_add(1)
                        .filter(|&next| next != SATURATED)
                        .expect("background demand overflow")
                })
            })
            .ok()
            .map(|count| count + 1)
    }

    #[inline]
    fn complete(&self) {
        let _ = self
            .outstanding
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count != SATURATED)
                    .then(|| count.checked_sub(1).expect("untracked background runnable"))
            });
    }
}

// Complete accounting even when a runnable is cancelled or unwinds.
struct Completion<'a>(&'a Demand);
impl Drop for Completion<'_> {
    fn drop(&mut self) {
        self.0.complete();
    }
}

struct Workers {
    receiver: Option<flume::Receiver<Runnable>>,
    threads: Vec<thread::JoinHandle<()>>,
}

pub(super) struct BackgroundWorkers {
    sender: flume::Sender<Runnable>,
    state: Mutex<Workers>,
    demand: Arc<Demand>,
    maximum: usize,
}

impl BackgroundWorkers {
    pub(super) fn new(maximum: usize) -> Self {
        let (sender, receiver) = flume::unbounded();
        Self {
            sender,
            state: Mutex::new(Workers {
                receiver: Some(receiver),
                threads: Vec::new(),
            }),
            demand: Arc::new(Demand {
                outstanding: AtomicUsize::new(0),
                started: AtomicUsize::new(0),
            }),
            maximum: maximum.max(1),
        }
    }

    pub(super) fn dispatch(&self, runnable: Runnable) {
        // Reserve before publishing to the channel. Counting both queued
        // and in-flight polls avoids under-admitting a second worker when
        // a blocking job dispatches work needed for its own completion.
        let requested = self.demand.reserve();
        if let Err(error) = self.sender.send(runnable) {
            if requested.is_some() {
                self.demand.complete();
            }
            panic!("background dispatch failed: {error}");
        }
        if let Some(requested) = requested
            && self.demand.started.load(Ordering::Acquire) < requested.min(self.maximum)
        {
            self.grow();
        }
    }

    #[cold]
    #[optimize(size)]
    fn grow(&self) {
        let mut state = self.state.lock();
        loop {
            let demand = self.demand.outstanding.load(Ordering::Relaxed);
            if demand == SATURATED || state.threads.len() >= demand.min(self.maximum) {
                return;
            }
            let index = state.threads.len();
            let receiver = state
                .receiver
                .as_ref()
                .expect("unsaturated background workers")
                .clone();
            let worker_demand = self.demand.clone();
            let worker = thread::Builder::new()
                .name(format!("Worker-{index}"))
                .spawn(move || {
                    for runnable in receiver {
                        let _completion = Completion(&worker_demand);
                        // No wall-clock sample in regular production dispatch.
                        let started = log::log_enabled!(log::Level::Trace).then(Instant::now);
                        #[cfg(panic = "unwind")]
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runnable.run()))
                            .is_err()
                        {
                            // The panic hook and Task cancellation still report the
                            // failing task. A small lazy pool must not lose its only
                            // worker and strand otherwise unrelated runnables.
                            log::error!("background worker {index}: runnable panicked");
                        }
                        #[cfg(panic = "abort")]
                        runnable.run();
                        if let Some(started) = started {
                            log::trace!(
                                "background thread {index}: ran runnable. took: {:?}",
                                started.elapsed()
                            );
                        }
                    }
                })
                .expect("failed to start background worker");
            state.threads.push(worker);
            let count = state.threads.len();
            self.demand.started.store(count, Ordering::Release);
            if count == self.maximum {
                self.demand.outstanding.store(SATURATED, Ordering::Release);
                // After saturation, just the live workers own queue receiver
                // handles, matching the previous fixed-size executor.
                state.receiver.take();
                return;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn worker_count(&self) -> usize {
        self.demand.started.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Barrier, mpsc},
        time::Duration,
    };

    fn submit(pool: &Arc<BackgroundWorkers>, f: impl FnOnce() + Send + 'static) {
        let copy = pool.clone();
        let (runnable, task) = async_task::spawn(async move { f() }, move |r| copy.dispatch(r));
        runnable.schedule();
        task.detach();
    }

    #[test]
    fn demand_scales_without_precreating_threads() {
        let pool = Arc::new(BackgroundWorkers::new(4));
        assert_eq!(pool.worker_count(), 0);
        let (sender, receiver) = mpsc::channel();
        submit(&pool, move || sender.send(()).unwrap());
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(pool.worker_count(), 1);

        let gate = Arc::new(Barrier::new(5));
        let (sender, receiver) = mpsc::channel();
        for index in 0..16 {
            let sender = sender.clone();
            let gate = gate.clone();
            submit(&pool, move || {
                sender.send(index).unwrap();
                if index < 4 {
                    gate.wait();
                }
            });
        }
        for _ in 0..4 {
            receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(pool.worker_count(), 4);
        gate.wait();
        for _ in 0..12 {
            receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(pool.worker_count(), 4);
        assert_eq!(pool.demand.outstanding.load(Ordering::Relaxed), SATURATED);
    }

    #[test]
    fn nested_blocking_dispatch_can_start_second_worker() {
        let pool = Arc::new(BackgroundWorkers::new(4));
        let nested_pool = pool.clone();
        let (completed, receiver) = mpsc::channel();
        submit(&pool, move || {
            let (wake, wait) = mpsc::channel();
            submit(&nested_pool, move || wake.send(42).unwrap());
            assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), 42);
            completed.send(()).unwrap();
        });
        receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(pool.worker_count() >= 2);
    }

    #[test]
    fn self_wake_and_cancellation_leave_pool_live() {
        use std::task::Poll;
        let pool = Arc::new(BackgroundWorkers::new(4));
        let scheduler = pool.clone();
        let (completed, receiver) = mpsc::channel();
        let mut polls = 0;
        let (runnable, task) = async_task::spawn(
            std::future::poll_fn(move |cx| {
                polls += 1;
                if polls < 1024 {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    completed.send(polls).unwrap();
                    Poll::Ready(())
                }
            }),
            move |r| scheduler.dispatch(r),
        );
        runnable.schedule();
        task.detach();
        assert_eq!(receiver.recv_timeout(Duration::from_secs(3)).unwrap(), 1024);

        let scheduler = pool.clone();
        let (runnable, task) =
            async_task::spawn(std::future::pending::<()>(), move |r| scheduler.dispatch(r));
        runnable.schedule();
        drop(task);
        let (completed, receiver) = mpsc::channel();
        submit(&pool, move || completed.send(()).unwrap());
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn panicking_runnable_does_not_strand_other_tasks() {
        let pool = Arc::new(BackgroundWorkers::new(2));
        let (started, receiver) = mpsc::channel();
        submit(&pool, move || {
            started.send(()).unwrap();
            panic!("isolated GPUI test task panic")
        });
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let (completed, receiver) = mpsc::channel();
        submit(&pool, move || completed.send(1).unwrap());
        assert_eq!(receiver.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    }

    #[test]
    fn concurrent_dispatch_preserves_cap_and_completes_every_task() {
        let pool = Arc::new(BackgroundWorkers::new(4));
        let (completed, receiver) = mpsc::channel();
        let producers: Vec<_> = (0..8)
            .map(|producer| {
                let pool = pool.clone();
                let completed = completed.clone();
                thread::spawn(move || {
                    for job in 0..512 {
                        let completed = completed.clone();
                        submit(&pool, move || completed.send(producer * 512 + job).unwrap());
                    }
                })
            })
            .collect();
        for producer in producers {
            producer.join().unwrap();
        }
        let mut values: Vec<_> = (0..4096)
            .map(|_| receiver.recv_timeout(Duration::from_secs(3)).unwrap())
            .collect();
        values.sort_unstable();
        assert_eq!(values, (0..4096).collect::<Vec<_>>());
        assert!(pool.worker_count() <= 4);
    }

    #[test]
    fn dropping_executor_releases_idle_workers() {
        let pool = Arc::new(BackgroundWorkers::new(4));
        let demand = pool.demand.clone();
        let (completed, receiver) = mpsc::channel();
        submit(&pool, move || completed.send(()).unwrap());
        receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(pool);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&demand) > 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(Arc::strong_count(&demand), 1);
    }
}
