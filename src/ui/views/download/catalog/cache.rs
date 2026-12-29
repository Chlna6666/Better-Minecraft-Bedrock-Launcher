use std::{collections::HashMap, hash::Hash, time::{Duration, Instant}};

/// Catalog entry/activation is the revalidation trigger, not rendering. The
/// small minimum interval also prevents request storms following an error.
#[derive(Default)]
pub(crate) struct RefreshClock {
    attempt: Option<Instant>,
    generation: u64,
}

impl RefreshClock {
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.attempt.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(15))
    }

    pub(crate) fn begin(&mut self, now: Instant) -> u64 {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.generation = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.attempt = Some(now);
        self.generation
    }

    pub(crate) fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub(crate) fn complete(&mut self, generation: u64, now: Instant) {
        if self.accepts(generation) { self.attempt = Some(now); }
    }

    pub(crate) fn invalidate(&mut self) {
        self.attempt = None;
        self.generation = 0;
    }
}

/// Keep equal rows and their owned allocations across insertions, deletions
/// and moves. Full-index sources apply local queries to the same committed list.
pub(crate) fn reconcile<T: PartialEq, K: Eq + Hash>(
    rows: &mut Vec<T>, mut next: Vec<T>, id: impl Fn(&T) -> K,
) -> bool {
    let mut seen = std::collections::HashSet::new();
    next.retain(|row| seen.insert(id(row)));
    if *rows == next { return false; }
    let mut previous = rows.drain(..)
        .map(|row| (id(&row), row)).collect::<HashMap<_, _>>();
    rows.extend(next.into_iter().map(|row| match previous.remove(&id(&row)) {
        Some(old) if old == row => old,
        _ => row,
    }));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn entry_revalidation_is_throttled_even_after_failure() {
        let now = Instant::now();
        let mut clock = RefreshClock::default();
        assert!(clock.due(now));
        clock.begin(now);
        assert!(!clock.due(now));
        assert!(!clock.due(now + Duration::from_secs(14)));
        assert!(clock.due(now + Duration::from_secs(15)));
        clock.invalidate();
        assert!(clock.due(now));
    }
    #[test]
    fn keyed_changes_preserve_owned_rows_and_drop_duplicates() {
        let mut rows = vec![(1, String::from("a")), (2, String::from("b")), (3, String::from("c"))];
        let ptr = rows[1].1.as_ptr();
        let same = rows.clone();
        let id = |r: &(i32,String)| r.0;
        assert!(!reconcile(&mut rows, same, id));
        assert!(reconcile(&mut rows, vec![(2,"b".into()),(3,"changed".into()),(4,"new".into()),(4,"ignored".into())], id));
        assert_eq!(rows[0].1.as_ptr(), ptr);
        assert_eq!(rows.len(), 3);
    }
}
