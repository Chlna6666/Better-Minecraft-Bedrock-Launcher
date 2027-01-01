use std::collections::VecDeque;

/// Payload retired until a GPU fence reaches `fence_value`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeferredFree<T> {
    /// Fence value that must complete before `payload` can be freed.
    pub fence_value: u64,
    /// Retired payload.
    pub payload: T,
}

/// FIFO queue for GPU resources that cannot be freed until a fence completes.
#[derive(Clone, Debug, Default)]
pub struct DeferredFreeQueue<T> {
    pending: VecDeque<DeferredFree<T>>,
    // Conservative: only a genuinely unordered insertion disables prefix retirement.
    out_of_order: bool,
}

impl<T> DeferredFreeQueue<T> {
    /// Creates an empty deferred-free queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            out_of_order: false,
        }
    }

    /// Retires `payload` until `fence_value` has completed.
    pub fn retire(&mut self, fence_value: u64, payload: T) {
        self.out_of_order |= self
            .pending
            .back()
            .is_some_and(|last| last.fence_value > fence_value);
        self.pending.push_back(DeferredFree {
            fence_value,
            payload,
        });
    }

    /// Removes and returns every payload whose fence has completed.
    #[must_use]
    pub fn collect_completed(&mut self, completed_fence: u64) -> Vec<T> {
        if self.out_of_order {
            return self.collect_ready(|fence_value, _payload| fence_value <= completed_fence);
        }
        if !self
            .pending
            .front()
            .is_some_and(|item| item.fence_value <= completed_fence)
        {
            return Vec::new();
        }
        let count = self
            .pending
            .partition_point(|item| item.fence_value <= completed_fence);
        self.pending
            .drain(..count)
            .map(|item| item.payload)
            .collect()
    }

    /// Removes and returns every payload accepted by `ready`.
    #[rustversion::attr(since(1.101), optimize(speed))]
    #[must_use]
    pub fn collect_ready(&mut self, mut ready: impl FnMut(u64, &T) -> bool) -> Vec<T> {
        // Inspect the leading unready items in place; avoid any moves when
        // the GPU has not yet finished a single payload.
        let Some(first_ready) = self
            .pending
            .iter()
            .position(|item| ready(item.fence_value, &item.payload))
        else {
            return Vec::new();
        };
        let remaining = self.pending.len() - first_ready - 1;
        let mut completed = Vec::new();
        // A panicking predicate can leave the suffix temporarily rotated.
        // Mark it unordered until a successful traversal restores the order.
        let was_out_of_order = self.out_of_order;
        self.out_of_order = true;
        self.pending.rotate_left(first_ready);
        completed.push(
            self.pending
                .pop_front()
                .expect("first ready item exists")
                .payload,
        );
        // The already-inspected prefix remains at the front after processing
        // the suffix; predicates are evaluated exactly once in queue order.
        for _ in 0..remaining {
            // Evaluate before removing the item, so a panic cannot drop an
            // unclassified resource that may still be in use by the GPU.
            let item = self.pending.front().expect("remaining item exists");
            let is_ready = ready(item.fence_value, &item.payload);
            let item = self.pending.pop_front().expect("remaining item exists");
            if is_ready {
                completed.push(item.payload);
            } else {
                self.pending.push_back(item);
            }
        }
        self.out_of_order = was_out_of_order && self.pending.len() >= 2;
        completed
    }

    /// Drains every pending payload regardless of fence value.
    #[must_use]
    pub fn drain_all(&mut self) -> Vec<T> {
        self.out_of_order = false;
        self.pending.drain(..).map(|item| item.payload).collect()
    }

    /// Returns the number of pending payloads.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Returns whether the queue is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Returns the sum of pending payload sizes.
    #[must_use]
    pub fn pending_bytes(&self, size: impl Fn(&T) -> u64) -> u64 {
        self.pending
            .iter()
            .fold(0, |total, item| total.saturating_add(size(&item.payload)))
    }

    /// Iterates over pending fence values.
    pub fn pending_fence_values(&self) -> impl Iterator<Item = u64> + '_ {
        self.pending.iter().map(|item| item.fence_value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_collects_only_completed_fences() {
        let mut queue = DeferredFreeQueue::new();
        queue.retire(2, "a");
        queue.retire(4, "b");
        queue.retire(3, "c");

        assert_eq!(queue.collect_completed(3), vec!["a", "c"]);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.collect_completed(4), vec!["b"]);
        assert!(queue.is_empty());
    }

    #[test]
    fn queue_drain_all_releases_shutdown_payloads() {
        let mut queue = DeferredFreeQueue::new();
        queue.retire(10, 4_u64);
        queue.retire(11, 8_u64);

        assert_eq!(queue.pending_bytes(|size| *size), 12);
        assert_eq!(queue.drain_all(), vec![4, 8]);
        assert!(queue.is_empty());
    }

    #[test]
    fn polling_reuses_pending_capacity_and_preserves_both_orders() {
        let mut queue = DeferredFreeQueue::new();
        for value in 0..129 {
            queue.retire(value, value);
        }
        let capacity = queue.pending.capacity();
        for _ in 0..16 {
            assert!(queue.collect_ready(|_, _| false).is_empty());
            assert_eq!(queue.pending.capacity(), capacity);
        }
        assert_eq!(
            queue.collect_ready(|fence, _| fence % 2 == 0),
            (0..129).step_by(2).collect::<Vec<_>>()
        );
        assert_eq!(queue.pending.capacity(), capacity);
        assert_eq!(queue.drain_all(), (1..129).step_by(2).collect::<Vec<_>>());
    }

    #[test]
    fn ordered_completion_preserves_pending_prefix_and_handles_unordered_insertions() {
        let mut queue = DeferredFreeQueue::new();
        for i in [1, 2, 2, 3, 5] {
            queue.retire(i, i);
        }
        assert!(queue.collect_completed(0).is_empty());
        assert_eq!(queue.collect_completed(2), vec![1, 2, 2]);
        queue.retire(1, 11);
        assert_eq!(queue.collect_completed(3), vec![3, 11]);
        assert_eq!(queue.collect_completed(4), Vec::<u64>::new());
        assert_eq!(queue.collect_completed(5), vec![5]);
        queue.retire(6, 6);
        assert_eq!(queue.collect_completed(6), vec![6]);
    }

    #[test]
    fn wrapped_queue_predicate_order_and_first_ready_after_prefix() {
        let mut queue = DeferredFreeQueue::new();
        for i in 0..64 {
            queue.retire(i, i);
        }
        assert_eq!(queue.collect_completed(31), (0..32).collect::<Vec<_>>());
        for i in 64..96 {
            queue.retire(i, i);
        }
        let mut seen = Vec::new();
        let complete = queue.collect_ready(|fence, payload| {
            seen.push((fence, *payload));
            fence >= 61 && fence % 3 == 0
        });
        assert_eq!(seen, (32..96).map(|i| (i, i)).collect::<Vec<_>>());
        assert_eq!(
            complete,
            (32..96)
                .filter(|i| *i >= 61 && *i % 3 == 0)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            queue.drain_all(),
            (32..96)
                .filter(|i| *i < 61 || *i % 3 != 0)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn panicking_predicate_does_not_mark_rotated_queue_ordered_or_drop_unready_payload() {
        let mut queue = DeferredFreeQueue::new();
        for i in 1..=5 {
            queue.retire(i, i);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = queue.collect_ready(|fence, _| {
                assert_ne!(fence, 4, "test predicate panic");
                fence == 3
            });
        }));
        assert!(result.is_err());
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.collect_completed(2), vec![1, 2]);
        assert_eq!(queue.collect_completed(3), Vec::<u64>::new());
        assert_eq!(queue.drain_all(), vec![4, 5]);
    }
}
