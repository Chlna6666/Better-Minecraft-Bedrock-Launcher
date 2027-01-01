use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const LARGE_BITMAP_BUCKET_GRANULARITY: usize = 64 * 1024;
const VERY_LARGE_BITMAP_THRESHOLD: usize = 4 * 1024 * 1024;
const VERY_LARGE_BITMAP_BUCKET_GRANULARITY: usize = 1024 * 1024;
const HUGE_BITMAP_THRESHOLD: usize = 32 * 1024 * 1024;
const HUGE_BITMAP_BUCKET_GRANULARITY: usize = 4 * 1024 * 1024;
const SMALL_REUSE_CLASS_LIMIT: usize = 1024 * 1024;
const MEDIUM_REUSE_CLASS_LIMIT: usize = 8 * 1024 * 1024;
const LARGE_REUSE_CLASS_LIMIT: usize = 32 * 1024 * 1024;
const MAX_BUCKET_REUSE_MULTIPLIER: usize = 2;
const MAX_OVERSIZED_IDLE_REUSE_MULTIPLIER: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BitmapPoolSnapshot {
    pub retained_bytes: usize,
    pub free_buffers: usize,
    pub max_bytes: usize,
}

struct BitmapPoolState {
    free: BTreeMap<usize, Vec<Vec<u8>>>,
    free_buffers: usize,
    retained_bytes: usize,
    activity_generation: u64,
}

pub(crate) struct BitmapPool {
    state: Mutex<BitmapPoolState>,
    max_bytes: AtomicUsize,
}

impl BitmapPool {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(BitmapPoolState {
                free: BTreeMap::new(),
                free_buffers: 0,
                retained_bytes: 0,
                activity_generation: 0,
            }),
            max_bytes: AtomicUsize::new(max_bytes),
        }
    }

    fn bucket_capacity(&self, requested: usize) -> usize {
        let requested = requested.max(1);
        if requested <= LARGE_BITMAP_BUCKET_GRANULARITY {
            requested.next_power_of_two()
        } else if requested <= VERY_LARGE_BITMAP_THRESHOLD {
            requested
                .div_ceil(LARGE_BITMAP_BUCKET_GRANULARITY)
                .saturating_mul(LARGE_BITMAP_BUCKET_GRANULARITY)
        } else if requested <= HUGE_BITMAP_THRESHOLD {
            requested
                .div_ceil(VERY_LARGE_BITMAP_BUCKET_GRANULARITY)
                .saturating_mul(VERY_LARGE_BITMAP_BUCKET_GRANULARITY)
        } else {
            requested
                .div_ceil(HUGE_BITMAP_BUCKET_GRANULARITY)
                .saturating_mul(HUGE_BITMAP_BUCKET_GRANULARITY)
        }
    }

    fn reuse_class(capacity: usize) -> u8 {
        if capacity <= SMALL_REUSE_CLASS_LIMIT {
            0
        } else if capacity <= MEDIUM_REUSE_CLASS_LIMIT {
            1
        } else if capacity <= LARGE_REUSE_CLASS_LIMIT {
            2
        } else {
            3
        }
    }

    /// Returns an empty buffer with at least `capacity` spare capacity, without zero-filling.
    ///
    /// Callers that need an initialized prefix should use [`Self::acquire`] or resize the
    /// returned buffer themselves; skipping the fill here avoids a redundant memset for
    /// callers that overwrite the whole buffer anyway.
    /// Retained buffers are reused only within the same size class and at most twice the
    /// rounded request bucket; exact-capacity decoder outputs are reusable as well. Larger
    /// idle buffers remain available for larger requests.
    fn acquire_capacity(&self, capacity: usize) -> Vec<u8> {
        if capacity == 0 {
            return Vec::new();
        }

        let bucket = self.bucket_capacity(capacity);
        let mut state = self.state.lock();
        state.activity_generation = state.activity_generation.wrapping_add(1);
        let available_capacity = state
            .free
            .range(capacity..)
            .next()
            // Capacity and class increase together; if the smallest candidate cannot fit,
            // later entries cannot fit either. Avoid scanning larger, unrelated classes.
            .filter(|(available_capacity, _)| {
                **available_capacity <= bucket.saturating_mul(MAX_BUCKET_REUSE_MULTIPLIER)
                    && Self::reuse_class(**available_capacity) == Self::reuse_class(bucket)
            })
            .map(|(&available_capacity, _)| available_capacity);
        let Some(available_capacity) = available_capacity else {
            // Allocator work must not serialize unrelated image requests behind the pool lock.
            drop(state);
            return Vec::with_capacity(bucket);
        };
        let buffers = state
            .free
            .get_mut(&available_capacity)
            .expect("the selected bitmap capacity exists");
        let mut buffer = buffers
            .pop()
            .expect("a retained bitmap capacity has at least one buffer");
        if buffers.is_empty() {
            state.free.remove(&available_capacity);
        }
        state.free_buffers = state.free_buffers.saturating_sub(1);
        state.retained_bytes = state.retained_bytes.saturating_sub(buffer.capacity());
        buffer.clear();
        buffer
    }

    fn acquire(&self, length: usize) -> Vec<u8> {
        let mut buffer = self.acquire_capacity(length);
        buffer.resize(length, 0);
        buffer
    }

    fn evict_capacity(state: &mut BitmapPoolState, capacity: usize) -> bool {
        let Some(buffers) = state.free.get_mut(&capacity) else {
            return false;
        };
        let buffer = buffers
            .pop()
            .expect("a retained bitmap capacity has at least one buffer");
        if buffers.is_empty() {
            state.free.remove(&capacity);
        }
        state.free_buffers = state.free_buffers.saturating_sub(1);
        state.retained_bytes = state.retained_bytes.saturating_sub(buffer.capacity());
        true
    }

    fn evict_largest_free_buffer(state: &mut BitmapPoolState) -> bool {
        let Some(largest_capacity) = state.free.last_key_value().map(|(&capacity, _)| capacity)
        else {
            return false;
        };
        Self::evict_capacity(state, largest_capacity)
    }

    fn evict_largest_free_buffer_in_class(state: &mut BitmapPoolState, class: u8) -> bool {
        let capacity = state
            .free
            .keys()
            .rev()
            .copied()
            .find(|capacity| Self::reuse_class(*capacity) == class);
        capacity.is_some_and(|capacity| Self::evict_capacity(state, capacity))
    }

    fn release(&self, mut buffer: Vec<u8>) {
        let capacity = buffer.capacity();
        if capacity == 0 {
            return;
        }

        buffer.clear();
        let max_bytes = self.max_bytes.load(Ordering::Relaxed);
        // Active image allocations are intentionally unbounded by this pool policy. Once a
        // decode buffer becomes idle, retaining a one-off allocation many times larger than the
        // normal reuse working set turns a transient large image into persistent RSS. Keep
        // moderately oversized hot buffers reusable, but return extreme spikes to the allocator.
        if capacity > max_bytes.saturating_mul(MAX_OVERSIZED_IDLE_REUSE_MULTIPLIER) {
            return;
        }
        let class = Self::reuse_class(capacity);
        let mut state = self.state.lock();
        state.activity_generation = state.activity_generation.wrapping_add(1);

        // Keep resize/decode reuse local to a broad size class. In particular a returned 4K
        // buffer should replace stale 4K-class buffers before it evicts the small allocations
        // used by normal UI. This reduces allocator churn and cross-workload fragmentation.
        if capacity > max_bytes {
            while Self::evict_largest_free_buffer_in_class(&mut state, class) {}
            // One oversized hot buffer is still allowed, but preserve a small quarter-budget
            // working set for unrelated UI instead of flushing the entire pool.
            let protected_other_bytes = max_bytes / 4;
            while state.retained_bytes > protected_other_bytes {
                if !Self::evict_largest_free_buffer(&mut state) {
                    break;
                }
            }
        } else {
            while state.retained_bytes.saturating_add(capacity) > max_bytes {
                if Self::evict_largest_free_buffer_in_class(&mut state, class) {
                    continue;
                }
                if !Self::evict_largest_free_buffer(&mut state) {
                    break;
                }
            }
        }

        state.retained_bytes = state.retained_bytes.saturating_add(capacity);
        state.free_buffers = state.free_buffers.saturating_add(1);
        state.free.entry(capacity).or_default().push(buffer);
    }

    pub(crate) fn trim_to(&self, max_bytes: usize) {
        let mut state = self.state.lock();
        let retired = Self::detach_free_buffers(&mut state, max_bytes);
        drop(state);
        // Freeing large backing allocations can enter the OS allocator. Do
        // not make a concurrent image decode wait for those releases.
        drop(retired);
    }

    #[cold]
    fn detach_free_buffers(
        state: &mut BitmapPoolState,
        max_bytes: usize,
    ) -> BTreeMap<usize, Vec<Vec<u8>>> {
        if max_bytes == 0 {
            state.retained_bytes = 0;
            state.free_buffers = 0;
            return std::mem::take(&mut state.free);
        }
        let mut retired = BTreeMap::<usize, Vec<Vec<u8>>>::new();
        while state.retained_bytes > max_bytes {
            let Some((&capacity, buffers)) = state.free.last_key_value() else {
                break;
            };
            let count = (state.retained_bytes - max_bytes)
                .div_ceil(capacity)
                .min(buffers.len());
            if count == buffers.len() {
                let (_, buffers) = state.free.pop_last().unwrap();
                retired.insert(capacity, buffers);
            } else {
                let buffers = state.free.get_mut(&capacity).unwrap();
                let removed = buffers.split_off(buffers.len() - count);
                retired.insert(capacity, removed);
            }
            state.free_buffers -= count;
            state.retained_bytes -= capacity * count;
        }
        retired
    }

    fn trim_when_idle(&self, idle: &mut IdleBitmapTrim) -> usize {
        let mut state = self.state.lock();
        let Some(target) = idle.observe(
            state.activity_generation,
            self.max_bytes.load(Ordering::Relaxed),
        ) else {
            return 0;
        };
        let before = state.retained_bytes;
        if before <= target {
            return 0;
        }
        let retired = Self::detach_free_buffers(&mut state, target);
        let reclaimed = before - state.retained_bytes;
        drop(state);
        drop(retired);
        reclaimed
    }

    pub(crate) fn snapshot(&self) -> BitmapPoolSnapshot {
        let state = self.state.lock();
        BitmapPoolSnapshot {
            retained_bytes: state.retained_bytes,
            free_buffers: state.free_buffers,
            max_bytes: self.max_bytes.load(Ordering::Relaxed),
        }
    }
}

// A generation sampled once per maintenance interval avoids a wall-clock
// call on every image decode. An entire interval with no acquire/release
// is required before shrinking; any activity restarts the grace period.
#[derive(Default)]
struct IdleBitmapTrim {
    observed: Option<u64>,
    intervals: u8,
}

impl IdleBitmapTrim {
    fn observe(&mut self, generation: u64, budget: usize) -> Option<usize> {
        if self.observed != Some(generation) {
            self.observed = Some(generation);
            self.intervals = 0;
            None
        } else {
            self.intervals = self.intervals.saturating_add(1);
            Some(if self.intervals == 1 { budget / 4 } else { 0 })
        }
    }
}

/// Maintain only the global free bitmap buffers, never live image leases or
/// GPU resources. The caller owns the task and cancels it on app shutdown.
/// No foreground event, frame request, or forced allocator/working-set trim.
pub(crate) async fn maintain_idle_bitmap_pool(executor: crate::BackgroundExecutor) {
    let mut idle = IdleBitmapTrim::default();
    loop {
        executor.timer(std::time::Duration::from_secs(30)).await;
        global_bitmap_pool().trim_when_idle(&mut idle);
    }
}

static GLOBAL_BITMAP_POOL: OnceLock<Arc<BitmapPool>> = OnceLock::new();

pub(crate) fn global_bitmap_pool() -> &'static Arc<BitmapPool> {
    GLOBAL_BITMAP_POOL.get_or_init(|| Arc::new(BitmapPool::new(64 * 1024 * 1024)))
}

pub(crate) fn configure_global_bitmap_pool(max_bytes: usize) {
    let pool = global_bitmap_pool();
    pool.max_bytes.store(max_bytes, Ordering::Relaxed);
    pool.trim_to(max_bytes);
}

pub(crate) fn trim_global_bitmap_pool(level: crate::GpuiMemoryTrimLevel) {
    let pool = global_bitmap_pool();
    let max_bytes = match level {
        crate::GpuiMemoryTrimLevel::Light => pool.snapshot().max_bytes.saturating_mul(3) / 4,
        crate::GpuiMemoryTrimLevel::Moderate => 0,
        crate::GpuiMemoryTrimLevel::Aggressive => 0,
    };
    pool.trim_to(max_bytes);
}

pub(crate) fn trim_global_bitmap_pool_to(max_bytes: usize) {
    global_bitmap_pool().trim_to(max_bytes);
}

pub(crate) fn acquire_bitmap_buffer(length: usize) -> Vec<u8> {
    global_bitmap_pool().acquire(length)
}

pub(crate) fn acquire_bitmap_buffer_capacity(capacity: usize) -> Vec<u8> {
    global_bitmap_pool().acquire_capacity(capacity)
}

pub(crate) fn release_bitmap_buffer(buffer: Vec<u8>) {
    global_bitmap_pool().release(buffer);
}

pub(crate) struct BitmapBytes {
    storage: BitmapStorage,
}

enum BitmapStorage {
    Pooled(Option<Vec<u8>>),
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl BitmapBytes {
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            storage: BitmapStorage::Pooled(Some(bytes)),
        })
    }

    pub(crate) fn from_shared(bytes: Arc<[u8]>) -> Arc<Self> {
        Arc::new(Self {
            storage: BitmapStorage::Shared(bytes),
        })
    }

    pub(crate) fn from_owned(bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            storage: BitmapStorage::Owned(bytes),
        })
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        match &self.storage {
            BitmapStorage::Pooled(Some(bytes)) => bytes.as_slice(),
            BitmapStorage::Pooled(None) => &[],
            BitmapStorage::Owned(bytes) => bytes.as_slice(),
            BitmapStorage::Shared(bytes) => bytes.as_ref(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub(crate) fn retained_capacity(&self) -> usize {
        match &self.storage {
            BitmapStorage::Pooled(Some(bytes)) => bytes.capacity(),
            BitmapStorage::Pooled(None) => 0,
            BitmapStorage::Owned(bytes) => bytes.capacity(),
            BitmapStorage::Shared(bytes) => bytes.len(),
        }
    }
}

impl Drop for BitmapBytes {
    fn drop(&mut self) {
        if let BitmapStorage::Pooled(bytes) = &mut self.storage
            && let Some(bytes) = bytes.take()
        {
            global_bitmap_pool().release(bytes);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod idle_tests {
    use super::*;

    #[test]
    fn idle_maintenance_reclaims_only_free_buffers_in_two_stages() {
        let pool = BitmapPool::new(16 * 1024);
        let active = pool.acquire(8192);
        for size in [1024, 2048, 4096, 8192] {
            pool.release(vec![7; size]);
        }
        assert_eq!(pool.snapshot().retained_bytes, 15360);
        let mut idle = IdleBitmapTrim::default();
        assert_eq!(pool.trim_when_idle(&mut idle), 0);
        assert_eq!(pool.trim_when_idle(&mut idle), 12288);
        assert_eq!(pool.snapshot().retained_bytes, 3072);
        assert_eq!(pool.trim_when_idle(&mut idle), 3072);
        assert_eq!(pool.snapshot().retained_bytes, 0);
        assert_eq!(active.len(), 8192);
        assert!(active.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn activity_cancels_pending_idle_trim_and_partial_bucket_keeps_smallest() {
        let pool = BitmapPool::new(8192);
        for _ in 0..8 {
            pool.release(Vec::with_capacity(1024));
        }
        let mut idle = IdleBitmapTrim::default();
        pool.trim_when_idle(&mut idle);
        let buffer = pool.acquire(1024);
        pool.release(buffer);
        assert_eq!(pool.trim_when_idle(&mut idle), 0);
        assert_eq!(pool.snapshot().retained_bytes, 8192);
        assert_eq!(pool.trim_when_idle(&mut idle), 6144);
        assert_eq!(pool.snapshot().free_buffers, 2);
        pool.trim_to(1024);
        assert_eq!(pool.snapshot().free_buffers, 1);
        assert_eq!(pool.acquire(512).capacity(), 1024);
    }

    #[test]
    fn batch_trim_matches_previous_largest_first_eviction() {
        for limit in [0, 1, 1024, 2049, 4096, 12_288, 24_000] {
            let old = BitmapPool::new(64 * 1024);
            let new = BitmapPool::new(64 * 1024);
            for size in [1024, 1024, 1024, 2048, 2048, 4096, 8192] {
                old.release(Vec::with_capacity(size));
                new.release(Vec::with_capacity(size));
            }
            {
                let mut state = old.state.lock();
                while state.retained_bytes > limit {
                    if !BitmapPool::evict_largest_free_buffer(&mut state) {
                        break;
                    }
                }
            }
            new.trim_to(limit);
            assert_eq!(old.snapshot(), new.snapshot());
            let keys = |pool: &BitmapPool| {
                pool.state
                    .lock()
                    .free
                    .iter()
                    .map(|(k, v)| (*k, v.len()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(keys(&old), keys(&new));
        }
    }
}
