//! Immutable, UI-thread-owned element-state access pages. State values
//! remain in the window's state store; only access records are shared.
use crate::GlobalElementId;
use std::{any::TypeId, mem, ops::Range, rc::Rc, sync::atomic::{AtomicU64, Ordering}};

type Key = (GlobalElementId, TypeId);
type Page = Rc<Vec<Option<Key>>>;

mod directory;
use directory::Directory;

// Bound the amount of unrelated ownership retained by a shared subrange.
const PAGE_LEN: usize = 64;
// Small fragments stay in the existing packed leaf writer. Larger
// intervals can amortize a logical subtree overlay without key copies.
const SUBTREE_ADOPTION_MIN: usize = PAGE_LEN * 2;

static NEXT_ACCESS_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Logical occurrence, independent of shared physical key pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::window) struct AccessIdentity {
    instance: u64,
    offset: usize,
}

impl AccessIdentity {
    fn advance(self, len: usize) -> Self {
        Self { offset: self.offset.checked_add(len).expect("state access offset exhausted"), ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct AccessSpan {
    first: AccessIdentity,
    last: AccessIdentity,
    len: usize,
}

/// Empty phase checkpoints have a distinct affinity. They follow the
/// preceding logical occurrence, or the fixed beginning of the stream.
/// A transaction may recapture them at its certified destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum StateBoundarySpan {
    Accesses(AccessSpan),
    EmptyAfter(Option<AccessIdentity>),
}

impl StateBoundarySpan {
    pub(in crate::window) fn capture(log: &StateAccessLog, range: Range<usize>) -> Option<Self> {
        if !log.contains(range.clone()) { return None; }
        if range.is_empty() {
            return Some(Self::EmptyAfter(match range.start.checked_sub(1) {
                Some(index) => Some(log.logical_identity(index)?),
                None => None,
            }));
        }
        Some(Self::Accesses(log.capture_span(range)?))
    }

    pub(in crate::window) fn resolve(self, log: &StateAccessLog) -> Option<Range<usize>> {
        match self {
            Self::Accesses(span) => log.resolve_span(span),
            Self::EmptyAfter(previous) => {
                let position = match previous {
                    Some(id) => log.resolve_identity(id)?.checked_add(1)?,
                    None => 0,
                };
                Some(position..position)
            }
        }
    }

    /// The splice planner has already certified ownership of the target
    /// range. Capture by forward rank rather than reverse-searching the
    /// old descriptor in the potentially interleaved candidate stream.
    pub(in crate::window) fn project(self, log: &StateAccessLog, range: Range<usize>) -> Option<Self> {
        Self::capture(log, range)
    }
}

#[derive(Clone)]
struct Block {
    page: Option<Page>,
    identity: AccessIdentity,
    start: usize,
    len: usize,
}

impl Block {
    fn slice(&self, range: Range<usize>) -> Self {
        debug_assert!(range.start < range.end && range.end <= self.len);
        Self { page: self.page.clone(), identity: self.identity.advance(range.start),
            start: self.start + range.start, len: range.len() }
    }

    fn keys(&self, range: Range<usize>) -> &[Option<Key>] {
        let Some(page) = &self.page else { return &[]; };
        &page[self.start + range.start..self.start + range.end]
    }

    fn physically_adjacent(&self, next: &Self) -> bool {
        match (&self.page, &next.page) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b) && self.start + self.len == next.start,
            (None, None) => true,
            _ => false,
        }
    }

    fn contiguous_with(&self, next: &Self) -> bool {
        self.identity.advance(self.len) == next.identity && self.physically_adjacent(next)
    }
}

/// Native replay provenance, only while a warm ordinary frame is being
/// built. Runs map surviving target occurrences to committed source
/// ranks, independently of physical packing and fresh logical IDs.
#[derive(Clone, Copy)]
struct ReplayRun {
    start: usize,
    end: usize,
    source: usize,
}

struct ReplayCoverage {
    source: *const StateAccessLog,
    first: Option<AccessIdentity>,
    source_len: usize,
    runs: smallvec::SmallVec<[ReplayRun; 2]>,
    edited: bool,
}

#[derive(Default)]
pub(in crate::window) struct ReplayAccessDelta {
    pub(in crate::window) removed: smallvec::SmallVec<[Range<usize>; 4]>,
    pub(in crate::window) inserted: smallvec::SmallVec<[Range<usize>; 4]>,
    /// Target occurrences not adopted from the committed source.
    /// Cancelled gaps contain tombstones and contribute no keys.
    pub(in crate::window) fresh: smallvec::SmallVec<[Range<usize>; 4]>,
    pub(in crate::window) initial_unedited: bool,
}

fn replay_work_budget(previous_len: usize) -> usize { 64.max(previous_len / 4) }

impl ReplayAccessDelta {
    /// Do not turn a full direct rebuild (which may need no ordinary
    /// liveness sweep) into two complete access-log scans. This is an
    /// admission bound, not a correctness requirement.
    pub(in crate::window) fn is_sparse(&self, previous_len: usize) -> bool {
        let budget = replay_work_budget(previous_len);
        let mut work = 0usize;
        for range in self.removed.iter().chain(&self.inserted).chain(&self.fresh) {
            work = work.saturating_add(range.len());
            if work > budget { return false; }
        }
        true
    }
}

impl ReplayCoverage {
    fn matches(&self, source: &StateAccessLog) -> bool {
        std::ptr::eq(self.source, source)
            && self.first == source.logical_identity(0) && self.source_len == source.len
    }

    fn append(&mut self, start: usize, source: Range<usize>) {
        if let Some(last) = self.runs.last_mut()
            && last.end == start && last.source + (last.end - last.start) == source.start
        {
            last.end += source.len();
        } else {
            self.runs.push(ReplayRun { start, end: start + source.len(), source: source.start });
        }
    }

    fn cancel(&mut self, range: Range<usize>) {
        self.edited = true;
        let first = self.runs.partition_point(|run| run.end <= range.start);
        let end = self.runs.partition_point(|run| run.start < range.end);
        if first >= end { return; }
        let left = self.runs[first];
        let right = self.runs[end - 1];
        self.runs.drain(first..end);
        if right.end > range.end {
            self.runs.insert(first, ReplayRun {
                start: range.end, end: right.end, source: right.source + (range.end - right.start),
            });
        }
        if left.start < range.start {
            self.runs.insert(first, ReplayRun { end: range.start, ..left });
        }
    }

    fn move_to_end(&mut self, range: Range<usize>, destination: usize) {
        let first = self.runs.partition_point(|run| run.end <= range.start);
        let end = self.runs.partition_point(|run| run.start < range.end);
        let mut moved = smallvec::SmallVec::<[ReplayRun; 4]>::new();
        for run in &self.runs[first..end] {
            let start = run.start.max(range.start);
            let end = run.end.min(range.end);
            moved.push(ReplayRun {
                start: destination + (start - range.start),
                end: destination + (end - range.start),
                source: run.source + (start - run.start),
            });
        }
        self.cancel(range);
        for run in moved {
            self.append(run.start, run.source..run.source + (run.end - run.start));
        }
    }

    fn truncate(&mut self, len: usize) {
        self.edited = true;
        let keep = self.runs.partition_point(|run| run.start < len);
        self.runs.truncate(keep);
        if let Some(last) = self.runs.last_mut() { last.end = last.end.min(len); }
    }

    fn delta(self, target_len: usize) -> ReplayAccessDelta {
        // Fresh writes need no second provenance directory: they occupy
        // the complement of the surviving native replay runs.
        let mut delta = ReplayAccessDelta {
            initial_unedited: self.source_len == 0 && !self.edited && self.runs.is_empty(),
            ..Default::default()
        };
        let mut target = 0;
        for run in &self.runs {
            if target < run.start { delta.fresh.push(target..run.start); }
            target = run.end;
        }
        if target < target_len { delta.fresh.push(target..target_len); }
        // A complete source interval contributes no reference delta,
        // even when fresh occurrences surround it.
        if self.runs.len() == 1 && self.runs[0].source == 0
            && self.runs[0].end - self.runs[0].start == self.source_len
        { return delta; }

        // Sweep source intervals, not access records. The previous
        // stream owns each source occurrence once. Reordered and repeated
        // replays contribute their actual logical multiplicity.
        let mut events = smallvec::SmallVec::<[(usize, bool); 8]>::new();
        for run in self.runs {
            events.push((run.source, true));
            events.push((run.source + (run.end - run.start), false));
        }
        events.sort_unstable_by_key(|event| event.0);
        let mut cursor = 0;
        let mut count = 0usize;
        let mut emit = |end: usize, count: usize| {
            if cursor < end {
                if count == 0 { delta.removed.push(cursor..end); }
                else {
                    for _ in 1..count { delta.inserted.push(cursor..end); }
                }
            }
            cursor = end;
        };
        for (position, entered) in events {
            emit(position, count);
            if entered { count += 1; }
            else { count -= 1; }
        }
        debug_assert_eq!(count, 0);
        emit(self.source_len, count);
        delta
    }
}

#[derive(Default)]
pub(in crate::window) struct StateAccessLog {
    blocks: Directory,
    pending: Vec<Option<Key>>,
    pending_identity: Option<AccessIdentity>,
    // One allocation per fresh writer; offsets are never rewound on truncate.
    next_identity: Option<AccessIdentity>,
    len: usize,
    replay_coverage: Option<ReplayCoverage>,
}

impl StateAccessLog {
    pub(in crate::window) fn len(&self) -> usize { self.len }

    /// Only enabled when the state store already owns authenticated
    /// reference counts. Cold frames do not build another access index.
    pub(in crate::window) fn begin_replay(&mut self, source: &Self) {
        debug_assert_eq!(self.len, 0);
        self.replay_coverage = Some(ReplayCoverage {
            source, first: source.logical_identity(0), source_len: source.len,
            runs: Default::default(), edited: false,
        });
    }

    pub(in crate::window) fn finish_sparse_replay_delta(&mut self, source: &Self) -> Option<ReplayAccessDelta> {
        let coverage = self.replay_coverage.take()?;
        if !coverage.matches(source) { return None; }
        if source.len == 0 {
            // Initial direct stores have already counted inline; no
            // fresh range enumeration or event sort is necessary.
            return Some(ReplayAccessDelta {
                initial_unedited: !coverage.edited && coverage.runs.is_empty(),
                ..Default::default()
            });
        }
        let budget = replay_work_budget(source.len);
        if coverage.runs.len() > budget { return None; }
        let replayed = coverage.runs.iter().map(|run| run.end - run.start).sum::<usize>();
        let fresh = self.len.checked_sub(replayed)?;
        // Lower bound on the exact reference delta. Reject a dense
        // rebuild before allocating/sorting source events.
        if fresh.saturating_add(source.len.abs_diff(replayed)) > budget { return None; }
        let delta = coverage.delta(self.len);
        delta.is_sparse(source.len).then_some(delta)
    }

    #[cfg(test)]
    fn finish_replay_delta(&mut self, source: &Self) -> Option<ReplayAccessDelta> {
        let coverage = self.replay_coverage.take()?;
        if !coverage.matches(source) { return None; }
        Some(coverage.delta(self.len))
    }

    #[cfg(test)]
    fn finish_replay(&mut self, source: &Self) -> bool {
        self.finish_replay_delta(source).is_some_and(|delta|
            delta.removed.is_empty() && delta.inserted.is_empty()
                && delta.fresh.into_iter().all(|range| self.keys(range).next().is_none()))
    }

    pub(in crate::window) fn contains(&self, range: Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
    }

    fn allocate(&mut self, len: usize) -> AccessIdentity {
        let first = *self.next_identity.get_or_insert_with(|| {
            let instance = NEXT_ACCESS_INSTANCE.try_update(
                Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1),
            ).expect("state access instance exhausted");
            AccessIdentity { instance, offset: 0 }
        });
        self.next_identity = Some(first.advance(len));
        first
    }

    pub(in crate::window) fn logical_identity(&self, index: usize) -> Option<AccessIdentity> {
        if index >= self.len { return None; }
        let pending_start = self.len - self.pending.len();
        if index >= pending_start {
            return Some(self.pending_identity?.advance(index - pending_start));
        }
        self.blocks.identity_at(index)
    }

    pub(in crate::window) fn resolve_identity(&self, identity: AccessIdentity) -> Option<usize> {
        let offset = |first: AccessIdentity, len: usize| {
            if first.instance != identity.instance { return None; }
            identity.offset.checked_sub(first.offset).filter(|&offset| offset < len)
        };
        if let Some(first) = self.pending_identity
            && let Some(local) = offset(first, self.pending.len())
        {
            return Some(self.len - self.pending.len() + local);
        }
        self.blocks.resolve(identity)
    }

    pub(in crate::window) fn capture_span(&self, range: Range<usize>) -> Option<AccessSpan> {
        if !self.contains(range.clone()) || range.is_empty() { return None; }
        let first = self.logical_identity(range.start)?;
        let last = if range.len() == 1 { first } else { self.logical_identity(range.end - 1)? };
        Some(AccessSpan { first, last, len: range.len() })
    }

    pub(in crate::window) fn resolve_span(&self, span: AccessSpan) -> Option<Range<usize>> {
        let start = self.resolve_identity(span.first)?;
        let last = if span.first == span.last { start } else { self.resolve_identity(span.last)? };
        let end = last.checked_add(1)?;
        (end.checked_sub(start)? == span.len && span.len != 0).then_some(start..end)
    }

    /// Compare at the already certified target position, without a reverse
    /// search of potentially interleaved writer instances.
    pub(in crate::window) fn span_matches(&self, span: AccessSpan, range: Range<usize>) -> bool {
        self.capture_span(range) == Some(span)
    }

    fn blocks_in(&self, range: Range<usize>) -> impl Iterator<Item = (usize, &Block)> {
        self.blocks.range(range)
    }

    pub(in crate::window) fn keys(&self, range: Range<usize>) -> impl Iterator<Item = &Key> {
        assert!(self.contains(range.clone()));
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)
            ..range.end.saturating_sub(pending_start)];
        self.blocks_in(range.clone())
            .flat_map(move |(start, block)| {
                block.keys(range.start.saturating_sub(start)..(range.end - start).min(block.len))
            })
            .chain(tail.iter()).flatten()
    }

    /// Search the clean complement of ordered, disjoint excluded spans.
    /// Traverse contiguous key slices rather than resolving every logical
    /// index through the page table (and searching gaps) independently.
    pub(in crate::window) fn any_keys_outside(
        &self, range: Range<usize>, excluded: &[Range<usize>],
        mut predicate: impl FnMut(&Key) -> bool,
    ) -> bool {
        assert!(self.contains(range.clone()));
        if range.is_empty() { return false; }
        let mut cursor = range.start;
        let first = excluded.partition_point(|gap| gap.end <= cursor);
        for gap in &excluded[first..] {
            if gap.start >= range.end { break; }
            let clean_end = gap.start.min(range.end);
            if cursor < clean_end && self.keys(cursor..clean_end).any(&mut predicate) {
                return true;
            }
            cursor = cursor.max(gap.end);
            if cursor >= range.end { return false; }
        }
        cursor < range.end && self.keys(cursor..range.end).any(predicate)
    }

    #[cfg(test)]
    pub(in crate::window) fn key(&self, index: usize) -> Option<&Key> {
        assert!(index < self.len);
        let pending_start = self.len - self.pending.len();
        if index >= pending_start { return self.pending[index - pending_start].as_ref(); }
        let (block, local) = self.blocks.locate(index)?;
        block.page.as_ref()?.get(block.start + local)?.as_ref()
    }

    pub(in crate::window) fn push(&mut self, key: Option<Key>) {
        // A fresh occurrence is the complement of native replay runs.
        // Packing changes physical pages, not its target rank.
        self.pack_sparse_tail();
        self.push_pending(key);
    }

    #[inline]
    fn push_pending(&mut self, key: Option<Key>) {
        let identity = self.allocate(1);
        if let Some(first) = self.pending_identity
            && first.advance(self.pending.len()) != identity
        {
            self.seal_pending();
        }
        if self.pending.is_empty() { self.pending_identity = Some(identity); }
        self.pending.push(key);
        self.len += 1;
        if self.pending.len() == PAGE_LEN { self.seal_pending(); }
    }

    fn pack_sparse_tail(&mut self) {
        if !self.pending.is_empty() { return; }
        let Some(last) = self.blocks.last() else { return; };
        let Some(page) = &last.page else { return; };
        if last.len * 4 >= page.len()
            || self.blocks.identity_at(self.blocks.len() - 1).map(|id| id.advance(1)) != self.next_identity { return; }
        let last = self.blocks.pop().unwrap();
        self.pending_identity = Some(last.identity);
        let page = last.page.unwrap();
        self.pending.extend_from_slice(&page[last.start..last.start + last.len]);
        // Existing logical entries: do not advance len.
    }

    pub(in crate::window) fn freeze(&mut self) {
        self.pack_sparse_tail();
        self.seal_pending();
    }

    fn seal_pending(&mut self) {
        if self.pending.is_empty() { return; }
        // A bounded page is cheaper than a shrink/reallocate on every short
        // fragment. Capacity is at most PAGE_LEN on the normal build path.
        let pending = mem::take(&mut self.pending);
        let len = pending.len();
        let identity = self.pending_identity.take().expect("nonempty pending access run");
        self.len -= len;
        self.append(Block { page: Some(Rc::new(pending)), identity, start: 0, len });
    }

    fn append(&mut self, block: Block) {
        self.len += block.len;
        self.blocks.push(block);
    }

    pub(in crate::window) fn share(&mut self, source: &Self, range: Range<usize>) {
        assert!(source.contains(range.clone()));
        if range.is_empty() { return; }
        // Sharing a pending tail may internally call push. Keep native
        // provenance outside the writer until the entire run is appended.
        let mut replay = self.replay_coverage.take().filter(|coverage| coverage.matches(source));
        if let Some(coverage) = &mut replay { coverage.append(self.len, range.clone()); }
        // Large sealed intervals adopt a native subtree instead of
        // constructing a Block for every shared physical page. Small
        // intervals retain the original bounded-page packing policy.
        if range.len() >= SUBTREE_ADOPTION_MIN && range.end <= source.blocks.len() {
            self.freeze();
            let first = self.allocate(range.len());
            self.len += range.len();
            self.blocks.append_rebased(&source.blocks, range, first);
            self.replay_coverage = replay;
            return;
        }
        for (start, block) in source.blocks_in(range.clone()) {
            let mut block = block.slice(range.start.saturating_sub(start)..(range.end - start).min(block.len));
            // A tiny fragment must not retain an almost entirely unused old
            // page. Pack it together with fresh accesses instead. Large or
            // contiguous fragments keep the zero-key-copy sharing path.
            let adjacent = self.pending.is_empty() && self.blocks.last().is_some_and(|last|
                last.physically_adjacent(&block));
            if adjacent {
                block.identity = self.allocate(block.len);
                self.append(block);
                continue;
            }
            self.pack_sparse_tail();
            if let Some(page) = &block.page
                && !self.pending.is_empty() && block.len * 4 < page.len()
            {
                for key in &page[block.start..block.start + block.len] {
                    self.push_pending(key.clone());
                }
            } else {
                self.seal_pending();
                block.identity = self.allocate(block.len);
                self.append(block);
            }
        }
        let pending_start = source.len - source.pending.len();
        for key in &source.pending[range.start.saturating_sub(pending_start)
            ..range.end.saturating_sub(pending_start)] {
            self.push(key.clone());
        }
        self.replay_coverage = replay;
    }

    /// Reference counts follow logical access multiplicity, not Rc page
    /// ownership. Cancel equal aligned physical slices in the edited
    /// domains before visiting their keys. Repeated replacement ranges
    /// remain distinct occurrences, and tombstones own no state.
    pub(in crate::window) fn edited_accesses(
        &self, replacement: &Self, plan: &super::RecordSplicePlan,
    ) -> Option<(smallvec::SmallVec<[Range<usize>; 4]>, smallvec::SmallVec<[Range<usize>; 4]>)> {
        if !self.pending.is_empty() || !replacement.pending.is_empty()
            || !plan.matches_sources(self.len, replacement.len)
        { return None; }
        let mut delta = directory::AccessDelta::default();
        for (old, fresh) in plan.edited_ranges(false).zip(plan.edited_ranges(true)) {
            self.blocks.edited_accesses(old, &replacement.blocks, fresh, &mut delta);
        }
        Some((delta.removed, delta.inserted))
    }

    /// Prepare a variable-length state access stream without cloning keys
    /// or compacting away tombstones. The bounded page owners are shared
    /// directly; actual state values remain in the Window state store.
    #[allow(dead_code)] // Adopted together with the complete Frame transaction.
    pub(in crate::window) fn with_spliced_records(
        &self, replacement: &Self, plan: &super::RecordSplicePlan,
    ) -> Option<Self> {
        if !self.pending.is_empty() || !replacement.pending.is_empty()
            || !plan.matches_sources(self.len, replacement.len)
        {
            return None;
        }
        let mut result = Self::default();
        plan.visit_ranges(|source, range| {
            match source {
                super::SpliceSource::Retained => {
                    result.blocks.append_slice(&self.blocks, range.clone());
                    result.len += range.len();
                }
                super::SpliceSource::Replacement => {
                    if range.len() >= SUBTREE_ADOPTION_MIN {
                        let first = result.allocate(range.len());
                        result.len += range.len();
                        result.blocks.append_rebased(&replacement.blocks, range, first);
                    } else {
                        for (start, block) in replacement.blocks_in(range.clone()) {
                            let mut block = block.slice(range.start.saturating_sub(start)..(range.end - start).min(block.len));
                            block.identity = result.allocate(block.len);
                            result.append(block);
                        }
                    }
                }
            }
        });
        debug_assert_eq!(result.len, plan.len());
        Some(result)
    }

    pub(in crate::window) fn cancel(&mut self, range: Range<usize>) {
        assert!(self.contains(range.clone()));
        if range.is_empty() { return; }
        if let Some(coverage) = &mut self.replay_coverage { coverage.cancel(range.clone()); }
        let pending_start = self.len - self.pending.len();
        if range.start >= pending_start {
            self.pending[range.start - pending_start..range.end - pending_start].fill(None);
            return;
        }
        self.freeze();
        self.blocks.cancel(range);
    }

    pub(in crate::window) fn move_to_end(&mut self, range: Range<usize>) {
        assert!(self.contains(range.clone()));
        if range.is_empty() { return; }
        // Transfer provenance before cancelling the original target
        // occurrences. Tombstone gaps stay gaps at their new ranks.
        let mut replay = self.replay_coverage.take();
        if let Some(coverage) = &mut replay {
            coverage.move_to_end(range.clone(), self.len);
        }
        self.freeze();
        let len = range.len();
        if len >= SUBTREE_ADOPTION_MIN {
            let first = self.allocate(len);
            let moved = self.blocks.rebased_slice(range.clone(), first);
            self.cancel(range);
            // Retire original occurrences to tombstones and append the
            // same physical subtree under a distinct logical interval.
            self.blocks.append_directory(moved);
            self.len += len;
        } else {
            let blocks: smallvec::SmallVec<[Block; 4]> = self.blocks_in(range.clone())
                .map(|(start, block)| block.slice(range.start.saturating_sub(start)..(range.end - start).min(block.len)))
                .collect();
            self.cancel(range);
            for mut block in blocks {
                block.identity = self.allocate(block.len);
                self.append(block);
            }
        }
        self.replay_coverage = replay;
    }

    pub(in crate::window) fn truncate(&mut self, len: usize) {
        if len >= self.len { return; }
        if let Some(coverage) = &mut self.replay_coverage { coverage.truncate(len); }
        let pending_start = self.len - self.pending.len();
        if len >= pending_start {
            self.pending.truncate(len - pending_start);
            if self.pending.is_empty() { self.pending_identity = None; }
        } else {
            self.pending.clear();
            self.pending_identity = None;
            self.blocks.truncate(len);
        }
        self.len = len;
    }

    pub(in crate::window) fn clear(&mut self) {
        self.replay_coverage = None;
        self.pending.clear();
        self.pending_identity = None;
        self.next_identity = None;
        self.blocks.clear(&mut self.pending);
        self.len = 0;
    }

    // Capacity diagnostics are in backing-storage slots, not logical records.
    // Shared payloads are deliberately not counted twice here.
    pub(in crate::window) fn capacity(&self) -> usize {
        self.blocks.capacity() + self.pending.capacity()
    }

    pub(in crate::window) fn trim(&mut self, force: bool) {
        // Leaf slack is bounded; do not detach shared directories merely
        // to trim them. Clear releases the native tree without a spare Vec.
        if force { self.pending.shrink_to_fit(); }
    }

    pub(in crate::window) fn trim_for_reuse(&mut self, _current: &Self) {
        if self.pending.capacity() > PAGE_LEN { self.pending.shrink_to(PAGE_LEN); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(i: usize) -> Key {
        (GlobalElementId::from_path(&[crate::ElementId::Integer(i as u64)]), TypeId::of::<u64>())
    }

    #[test]
    fn exact_replay_prefix_preserves_multiplicity_and_rejects_mutations() {
        let mut source = StateAccessLog::default();
        for i in 0..130 { source.push(Some(key(i % 11))); }
        source.freeze();
        source.cancel(15..29);

        let mut next = StateAccessLog::default();
        next.begin_replay(&source);
        next.share(&source, 0..64);
        next.truncate(41);
        next.share(&source, 41..130);
        next.freeze();
        assert!(next.finish_replay(&source));
        assert_eq!(next.keys(0..130).collect::<Vec<_>>(), source.keys(0..130).collect::<Vec<_>>());

        for mutation in 0..4 {
            next.clear();
            next.begin_replay(&source);
            match mutation {
                0 => { next.share(&source, 0..65); next.share(&source, 0..65); }
                1 => { next.share(&source, 0..130); next.cancel(15..16); }
                2 => { next.share(&source, 0..129); next.push(Some(key(8))); }
                _ => { next.share(&source, 0..130); next.move_to_end(0..1); next.truncate(130); }
            }
            assert!(!next.finish_replay(&source));
        }

        next.clear();
        next.begin_replay(&source);
        let mut other = StateAccessLog::default();
        other.share(&source, 0..130);
        next.share(&other, 0..130);
        assert!(!next.finish_replay(&source));
    }

    #[test]
    fn replay_delta_tracks_reordered_duplicate_cancelled_and_truncated_runs() {
        let mut old = StateAccessLog::default();
        for i in 0..130 { old.push(Some(key(i % 13))); }
        old.freeze();
        old.cancel(8..18);
        let mut next = StateAccessLog::default();
        next.begin_replay(&old);
        next.share(&old, 64..130);
        next.share(&old, 0..64);
        assert!(next.finish_replay(&old));

        next.clear();
        next.begin_replay(&old);
        next.share(&old, 30..100);
        next.share(&old, 0..50);
        next.cancel(10..20);
        next.cancel(65..80);
        next.cancel(15..18); // repeated cancellation must not retire twice
        next.truncate(105);
        next.share(&old, 110..130);
        next.move_to_end(5..35);
        next.cancel(130..140);
        next.truncate(148);
        let delta = next.finish_replay_delta(&old).unwrap();
        let mut counts = std::collections::HashMap::<Key, isize>::new();
        for k in old.keys(0..old.len()) { *counts.entry(k.clone()).or_default() += 1; }
        for k in delta.removed.into_iter().flat_map(|r| old.keys(r)) { *counts.entry(k.clone()).or_default() -= 1; }
        for k in delta.inserted.into_iter().flat_map(|r| old.keys(r)) { *counts.entry(k.clone()).or_default() += 1; }
        for k in next.keys(0..next.len()) { *counts.entry(k.clone()).or_default() -= 1; }
        assert!(counts.values().all(|&count| count == 0));
    }

    #[test]
    fn initial_direct_log_authentication_rejects_speculative_edits() {
        let source = StateAccessLog::default();
        let mut next = StateAccessLog::default();
        next.begin_replay(&source);
        next.push(Some(key(1)));
        next.push(Some(key(1)));
        next.freeze();
        assert!(next.finish_replay_delta(&source).unwrap().initial_unedited);
        next.clear();
        next.begin_replay(&source);
        next.push(Some(key(1)));
        next.cancel(0..1);
        assert!(!next.finish_replay_delta(&source).unwrap().initial_unedited);
        next.clear();
        next.begin_replay(&source);
        next.push(Some(key(1)));
        next.truncate(0);
        next.push(Some(key(2)));
        assert!(!next.finish_replay_delta(&source).unwrap().initial_unedited);
        let mut old = StateAccessLog::default();
        for i in 0..1024 { old.push(Some(key(i))); }
        old.freeze();
        next.clear();
        next.begin_replay(&old);
        for i in 0..1024 { next.push(Some(key(i))); }
        assert!(next.finish_sparse_replay_delta(&old).is_none());
    }

    #[test]
    fn mixed_replay_fresh_access_delta_matches_native_log_after_edits() {
        let mut old = StateAccessLog::default();
        for i in 0..130 { old.push(Some(key(i % 13))); }
        old.freeze();
        old.cancel(8..18);
        let mut next = StateAccessLog::default();
        next.begin_replay(&old);
        next.push(Some(key(111)));
        next.share(&old, 30..100);
        next.push(Some(key(112)));
        next.share(&old, 0..50);
        next.push(Some(key(113)));
        next.cancel(0..4);
        next.cancel(69..74);
        next.move_to_end(65..80);
        next.truncate(130);
        next.push(Some(key(114)));
        next.freeze();
        let delta = next.finish_replay_delta(&old).unwrap();
        let mut counts = std::collections::HashMap::<Key, isize>::new();
        for k in old.keys(0..old.len()) { *counts.entry(k.clone()).or_default() += 1; }
        for k in delta.removed.into_iter().flat_map(|r| old.keys(r)) { *counts.entry(k.clone()).or_default() -= 1; }
        for k in delta.inserted.into_iter().flat_map(|r| old.keys(r)) { *counts.entry(k.clone()).or_default() += 1; }
        for k in delta.fresh.into_iter().flat_map(|r| next.keys(r)) { *counts.entry(k.clone()).or_default() += 1; }
        for k in next.keys(0..next.len()) { *counts.entry(k.clone()).or_default() -= 1; }
        assert!(counts.values().all(|&count| count == 0));
    }

    #[test]
    fn consecutive_frame_replays_do_not_stack_root_identity_overlays() {
        let mut original = StateAccessLog::default();
        for i in 0..PAGE_LEN * 64 { original.push(Some(key(i))); }
        original.freeze();
        let len = original.len();
        let mut current = StateAccessLog::default();
        current.share(&original, 0..len);
        let capacity = current.blocks.capacity();
        for _ in 0..64 {
            let mut next = StateAccessLog::default();
            next.share(&current, 0..len);
            next.freeze();
            assert_eq!(next.blocks.capacity(), capacity);
            assert!(next.blocks.shared_nodes(&original.blocks) > 0);
            assert_ne!(next.logical_identity(0), current.logical_identity(0));
            assert!(next.resolve_identity(current.logical_identity(0).unwrap()).is_none());
            next.blocks.validate();
            current = next;
        }
    }

    #[test]
    fn replay_and_replacement_adopt_physical_subtrees_with_unique_logical_ids() {
        const N: usize = PAGE_LEN * 1024;
        let mut old = StateAccessLog::default();
        for i in 0..N { old.push(Some(key(i % 19))); }
        old.freeze();
        let mut next = StateAccessLog::default();
        next.share(&old, 0..N);
        next.share(&old, 0..N);
        assert!(next.blocks.shared_nodes(&old.blocks) > 32);
        let mut delta = directory::AccessDelta::default();
        old.blocks.edited_accesses(0..N, &next.blocks, N..2 * N, &mut delta);
        assert!(delta.removed.is_empty() && delta.inserted.is_empty());
        assert_eq!(delta.block_pairs, 0);
        assert!(delta.shared_subtrees > 0);
        let first = next.logical_identity(0).unwrap();
        let second = next.logical_identity(N).unwrap();
        assert_ne!(first, second);
        assert_ne!(first, old.logical_identity(0).unwrap());
        let cut = N / 2 + 1;
        let saved = next.logical_identity(cut).unwrap();
        next.cancel(cut..cut + 2);
        next.truncate(N + 13);
        next.push(Some(key(999)));
        next.freeze();
        assert_eq!(next.resolve_identity(saved), Some(cut));
        assert!(next.key(cut).is_none());
        assert_eq!(next.resolve_identity(second), Some(N));
        assert_eq!(next.key(N + 13), Some(&key(999)));
        next.blocks.validate();
        for i in 0..next.len() {
            assert_eq!(next.resolve_identity(next.logical_identity(i).unwrap()), Some(i));
        }

        let plan = super::super::RecordSplicePlan::new(N, next.len(),
            &[(0..0, 0..N), (N..N, 0..N)]).unwrap();
        let mut adopted = old.with_spliced_records(&next, &plan).unwrap();
        assert!(adopted.blocks.shared_nodes(&old.blocks) > 32);
        assert_eq!(adopted.resolve_identity(old.logical_identity(0).unwrap()), Some(N));
        let before = adopted.logical_identity(0).unwrap();
        adopted.move_to_end(0..N);
        assert_eq!(adopted.resolve_identity(before), Some(0));
        assert!(adopted.key(0).is_none());
        assert_ne!(adopted.logical_identity(3 * N), Some(before));
        assert_eq!(adopted.key(3 * N), next.key(0));
        adopted.blocks.validate();
    }

    #[test]
    fn native_access_delta_skips_shared_subtrees_after_rank_relocation() {
        let mut old = StateAccessLog::default();
        const N: usize = PAGE_LEN * 1024;
        for i in 0..N { old.push(Some(key(i % 17))); }
        old.freeze();
        let mut fresh = StateAccessLog::default();
        for i in 0..7 { fresh.push(Some(key(i))); }
        fresh.freeze();
        // Share real directory nodes, not merely key-page allocations.
        fresh.blocks.append_slice(&old.blocks, 0..N);
        fresh.len += N;
        let mut delta = directory::AccessDelta::default();
        old.blocks.edited_accesses(0..N, &fresh.blocks, 7..N + 7, &mut delta);
        assert!(delta.removed.is_empty() && delta.inserted.is_empty());
        assert!(delta.shared_subtrees > 0);
        assert_eq!(delta.block_pairs, 0);

        let cut = N / 2 + 3;
        fresh.cancel(cut + 7..cut + 9);
        let mut delta = directory::AccessDelta::default();
        old.blocks.edited_accesses(0..N, &fresh.blocks, 7..N + 7, &mut delta);
        assert_eq!(delta.removed.as_slice(), &[cut..cut + 2]);
        assert!(delta.inserted.is_empty());
        assert!(delta.shared_subtrees > 0);
        assert!(delta.block_pairs < 64, "stable directory leaves were traversed");

        // Same subtree with a different local offset must not be
        // cancelled by pointer identity alone.
        let mut delta = directory::AccessDelta::default();
        old.blocks.edited_accesses(0..63, &old.blocks, 1..64, &mut delta);
        assert_eq!(delta.removed.as_slice(), &[0..63]);
        assert_eq!(delta.inserted.as_slice(), &[1..64]);
    }

    #[test]
    fn access_delta_skips_shared_slices_without_losing_multiplicity() {
        let mut old = StateAccessLog::default();
        for i in 0..130 { old.push(Some(key(i % 11))); }
        old.freeze();
        old.cancel(64..80);
        let mut fresh = StateAccessLog::default();
        fresh.share(&old, 0..130);
        fresh.freeze();
        fresh.cancel(8..12);

        let plan = super::super::RecordSplicePlan::new(130, 130, &[(0..130, 0..130)]).unwrap();
        let (removed, inserted) = old.edited_accesses(&fresh, &plan).unwrap();
        assert_eq!(removed.as_slice(), &[8..12]);
        assert!(inserted.is_empty());

        // A repeated physical page in two replacement edits must count
        // twice; a shared allocation is not a shared logical occurrence.
        let plan = super::super::RecordSplicePlan::new(130, 130,
            &[(0..10, 16..37), (48..70, 16..37), (90..92, 100..100)]).unwrap();
        let (removed, inserted) = old.edited_accesses(&fresh, &plan).unwrap();
        let next = old.with_spliced_records(&fresh, &plan).unwrap();
        let mut counts = std::collections::HashMap::<Key, isize>::new();
        for k in old.keys(0..old.len()) { *counts.entry(k.clone()).or_default() += 1; }
        for k in removed.into_iter().flat_map(|r| old.keys(r)) { *counts.entry(k.clone()).or_default() -= 1; }
        for k in inserted.into_iter().flat_map(|r| fresh.keys(r)) { *counts.entry(k.clone()).or_default() += 1; }
        for k in next.keys(0..next.len()) { *counts.entry(k.clone()).or_default() -= 1; }
        assert!(counts.values().all(|&count| count == 0));
    }

    #[test]
    fn variable_state_access_splice_preserves_tombstones_and_page_identity() {
        let mut old = StateAccessLog::default();
        for i in 0..130 { old.push(Some(key(i))); }
        old.freeze();
        old.cancel(20..40);
        let mut replacement = StateAccessLog::default();
        for i in 200..206 { replacement.push(Some(key(i))); }
        replacement.freeze();
        replacement.cancel(2..4);
        let plan = super::super::RecordSplicePlan::new(old.len(), replacement.len(), &[
            (5..5, 0..2), (22..30, 2..5), (70..75, 5..5),
        ]).unwrap();
        let expected = (0..5).map(|i| old.key(i).cloned())
            .chain((0..2).map(|i| replacement.key(i).cloned()))
            .chain((5..22).map(|i| old.key(i).cloned()))
            .chain((2..5).map(|i| replacement.key(i).cloned()))
            .chain((30..70).map(|i| old.key(i).cloned()))
            .chain((75..130).map(|i| old.key(i).cloned()))
            .collect::<Vec<_>>();
        let mut next = old.with_spliced_records(&replacement, &plan).unwrap();
        assert_eq!(next.len(), expected.len());
        assert!(next.pending.is_empty());
        assert!(next.blocks_in(0..next.len()).all(|(_, block)| block.page.as_ref().is_none_or(|page|
            old.blocks_in(0..old.len()).chain(replacement.blocks_in(0..replacement.len()))
                .any(|(_, source)| source.page.as_ref().is_some_and(|source| Rc::ptr_eq(page, source))))));
        for (index, expected) in expected.iter().enumerate() {
            assert_eq!(next.key(index), expected.as_ref());
        }
        next.cancel(0..1);
        assert_eq!(old.key(0), Some(&key(0)));
        old.clear();
        replacement.clear();
        for (index, expected) in expected.iter().enumerate().skip(1) {
            assert_eq!(next.key(index), expected.as_ref());
        }
        assert!(old.with_spliced_records(&replacement, &plan).is_none());
    }

    #[test]
    fn replay_shares_bounded_pages_and_cancel_does_not_edit_source() {
        let mut source = StateAccessLog::default();
        for i in 0..130 { source.push(Some(key(i))); }
        source.freeze();
        let mut candidate = StateAccessLog::default();
        candidate.share(&source, 10..120);
        assert!(Rc::ptr_eq(source.blocks.locate(0).unwrap().0.page.as_ref().unwrap(), candidate.blocks.locate(0).unwrap().0.page.as_ref().unwrap()));
        assert_eq!(candidate.keys(0..110).cloned().collect::<Vec<_>>(), (10..120).map(key).collect::<Vec<_>>());
        candidate.cancel(20..90);
        assert_eq!(candidate.len(), 110);
        assert!(candidate.key(20).is_none());
        assert_eq!(candidate.key(90), Some(&key(100)));
        assert_eq!(source.key(30), Some(&key(30)));
        candidate.move_to_end(10..30);
        assert_eq!(candidate.len(), 130);
        assert!(candidate.key(10).is_none());
        assert_eq!(candidate.key(110), Some(&key(20)));
        assert!(candidate.key(129).is_none());
        candidate.truncate(115);
        assert_eq!(candidate.keys(110..115).cloned().collect::<Vec<_>>(), (20..25).map(key).collect::<Vec<_>>());
        source.clear();
        assert_eq!(candidate.key(114), Some(&key(24)));
    }

    #[test]
    fn clean_complement_search_matches_per_index_reference() {
        let mut source = StateAccessLog::default();
        for i in 0..150 { source.push(Some(key(i % 37))); }
        source.cancel(20..25);
        source.cancel(65..90);
        let excluded = [0..8, 10..22, 40..65, 90..100, 128..150];
        for start in [0, 1, 8, 20, 63, 64, 90, 100, 149, 150] {
            for end in [start, (start+1).min(150), 150] {
                for needle in 0..37 {
                    let expected = (start..end).any(|index| {
                        !excluded.iter().any(|gap| gap.contains(&index))
                            && source.key(index) == Some(&key(needle))
                    });
                    assert_eq!(source.any_keys_outside(start..end, &excluded, |value| *value == key(needle)), expected);
                }
            }
        }
    }

    #[test]
    fn adjacent_single_access_replays_share_one_page() {
        let mut source = StateAccessLog::default();
        for i in 0..PAGE_LEN { source.push(Some(key(i))); }
        source.freeze();
        let mut target = StateAccessLog::default();
        for i in 0..PAGE_LEN {
            target.share(&source, i..i+1);
            assert_eq!(target.len(), i+1);
        }
        target.freeze();
        assert_eq!(target.blocks_in(0..target.len()).count(), 1);
        assert!(Rc::ptr_eq(source.blocks.locate(0).unwrap().0.page.as_ref().unwrap(), target.blocks.locate(0).unwrap().0.page.as_ref().unwrap()));
        assert_eq!(target.keys(0..PAGE_LEN).cloned().collect::<Vec<_>>(), (0..PAGE_LEN).map(key).collect::<Vec<_>>());
        target.cancel(3..5);
        assert_eq!(source.key(3), Some(&key(3)));
        assert!(target.key(3).is_none());
        target.move_to_end(0..6);
        assert_eq!(target.key(PAGE_LEN), Some(&key(0)));
        assert!(target.key(PAGE_LEN+3).is_none());
    }

    #[test]
    fn sparse_replay_packs_small_fragments_instead_of_pinning_old_pages() {
        let mut source = StateAccessLog::default();
        for i in 0..PAGE_LEN * 8 { source.push(Some(key(i))); }
        source.freeze();
        let mut target = StateAccessLog::default();
        for i in 0..8 {
            target.share(&source, i * PAGE_LEN..i * PAGE_LEN + 1);
        }
        target.freeze();
        assert_eq!(target.blocks_in(0..target.len()).count(), 1);
        assert_eq!(target.blocks.locate(0).unwrap().0.page.as_ref().unwrap().len(), 8);
        assert!(source.blocks_in(0..source.len()).all(|(_, block)| Rc::strong_count(block.page.as_ref().unwrap()) == 1));
        assert_eq!(target.keys(0..8).cloned().collect::<Vec<_>>(),
            (0..8).map(|i| key(i * PAGE_LEN)).collect::<Vec<_>>());
    }

    #[test]
    fn access_identity_survives_sealing_packing_and_cancellation() {
        let mut source = StateAccessLog::default();
        for i in 0..PAGE_LEN { source.push(Some(key(i))); }
        source.freeze();
        let mut target = StateAccessLog::default();
        target.share(&source, 4..5);
        let first = target.logical_identity(0).unwrap();
        assert_ne!(source.logical_identity(4), Some(first));
        target.push(Some(key(100)));
        assert_eq!(target.logical_identity(0), Some(first));
        let span = target.capture_span(0..2).unwrap();
        target.freeze();
        assert_eq!(target.resolve_span(span), Some(0..2));
        assert_eq!(target.blocks_in(0..target.len()).count(), 1);
        target.cancel(0..1);
        assert_eq!(target.resolve_identity(first), Some(0));
        assert!(target.key(0).is_none());
        target.move_to_end(0..2);
        assert_eq!(target.resolve_span(span), Some(0..2));
        assert_ne!(target.logical_identity(2), Some(first));
        let retired = target.logical_identity(3).unwrap();
        target.truncate(3);
        target.push(Some(key(200)));
        assert!(target.resolve_identity(retired).is_none());
        target.clear();
        target.push(Some(key(300)));
        assert!(target.resolve_identity(first).is_none());
    }

    #[test]
    fn splice_preserves_retained_accesses_but_not_repeated_replacement_occurrences() {
        let mut source = StateAccessLog::default();
        for i in 0..130 { source.push(Some(key(i))); }
        source.freeze();
        source.cancel(60..70);
        let stable = source.capture_span(64..80).unwrap();
        let retired = source.logical_identity(5).unwrap();
        let plan = super::super::RecordSplicePlan::new(130, 130, &[
            (5..6, 0..3), (20..20, 0..3),
        ]).unwrap();
        let mut next = source.with_spliced_records(&source, &plan).unwrap();
        assert_eq!(next.resolve_span(stable), Some(69..85));
        assert!(next.span_matches(stable, 69..85));
        assert!(next.resolve_identity(retired).is_none());
        assert_ne!(next.logical_identity(5), next.logical_identity(22));
        assert_ne!(next.logical_identity(5), source.logical_identity(0));
        for i in 0..next.len() {
            assert_eq!(next.resolve_identity(next.logical_identity(i).unwrap()), Some(i));
        }
        let last = next.logical_identity(next.len() - 1).unwrap();
        next.push(Some(key(500)));
        next.freeze();
        assert_eq!(next.resolve_identity(last), Some(134));
    }

    #[test]
    fn phase_boundary_anchors_follow_retained_accesses_and_reanchor_at_insertions() {
        let mut old = StateAccessLog::default();
        for i in 0..16 { old.push(Some(key(i))); }
        let start = StateBoundarySpan::capture(&old, 0..0).unwrap();
        let empty = StateBoundarySpan::capture(&old, 6..6).unwrap();
        let span = StateBoundarySpan::capture(&old, 6..9).unwrap();
        old.freeze();
        let mut replacement = StateAccessLog::default();
        replacement.push(None);
        replacement.push(None);
        replacement.freeze();
        let plan = super::super::RecordSplicePlan::new(16, 2, &[(6..6, 0..2)]).unwrap();
        let next = old.with_spliced_records(&replacement, &plan).unwrap();
        assert_eq!(start.resolve(&next), Some(0..0));
        assert_eq!(empty.resolve(&next), Some(6..6));
        assert_eq!(span.resolve(&next), Some(8..11));
        assert_eq!(span.project(&next, 8..11), Some(span));
        let after = empty.project(&next, 8..8).unwrap();
        assert_ne!(empty, after);
        assert_eq!(after.resolve(&next), Some(8..8));
        let plan = super::super::RecordSplicePlan::new(16, 2, &[(5..6, 0..0)]).unwrap();
        let next = old.with_spliced_records(&replacement, &plan).unwrap();
        assert!(empty.resolve(&next).is_none());
        assert_eq!(empty.project(&next, 5..5).unwrap().resolve(&next), Some(5..5));
    }

    #[test]
    fn dense_identity_subtree_cancels_to_one_tombstone_without_retiring_ids() {
        let mut source = StateAccessLog::default();
        for _ in 0..PAGE_LEN * 128 { source.push(None); }
        source.freeze();
        let span = source.capture_span(0..source.len()).unwrap();
        let last = source.logical_identity(source.len() - 1).unwrap();
        source.cancel(0..source.len());
        source.blocks.validate();
        assert_eq!(source.blocks_in(0..source.len()).count(), 1);
        assert!(source.blocks.locate(0).unwrap().0.page.is_none());
        assert_eq!(source.resolve_span(span), Some(0..source.len()));
        assert_eq!(source.resolve_identity(last), Some(source.len() - 1));
    }

    #[test]
    fn persistent_directory_splices_share_stable_subtrees_and_prune_retired_identities() {
        let mut old = StateAccessLog::default();
        for i in 0..PAGE_LEN * 512 { old.push(Some(key(i))); }
        old.freeze();
        old.blocks.validate();
        let stable = old.capture_span(20000..20080).unwrap();
        let removed = old.logical_identity(17).unwrap();
        let mut replacement = StateAccessLog::default();
        for i in 0..5 { replacement.push(Some(key(40000+i))); }
        replacement.freeze();
        let plan = super::super::RecordSplicePlan::new(old.len(), 5, &[(16..19, 0..5)]).unwrap();
        let mut next = old.with_spliced_records(&replacement, &plan).unwrap();
        next.blocks.validate();
        assert!(next.blocks.shared_nodes(&old.blocks) >= 32);
        assert_eq!(next.resolve_span(stable), Some(20002..20082));
        assert!(next.resolve_identity(removed).is_none());
        assert_eq!(next.key(20002), Some(&key(20000)));
        next.cancel(300..400);
        next.blocks.validate();
        assert!(next.blocks.shared_nodes(&old.blocks) >= 24);
        assert_eq!(old.key(300), Some(&key(300)));
        assert!(next.key(300).is_none());
        next.truncate(21000);
        next.blocks.validate();
        assert_eq!(next.resolve_span(stable), Some(20002..20082));
        old.clear();
        assert_eq!(next.key(20002), Some(&key(20000)));
    }

    #[test]
    fn pending_tail_and_empty_ranges_keep_exact_offsets() {
        let mut source = StateAccessLog::default();
        for i in 0..70 { source.push(Some(key(i))); }
        let mut target = StateAccessLog::default();
        target.share(&source, 62..70);
        target.cancel(4..6);
        assert_eq!(target.key(0), Some(&key(62)));
        assert!(target.key(4).is_none());
        assert_eq!(target.key(7), Some(&key(69)));
        assert_eq!(target.keys(1..1).count(), 0);
        target.truncate(1);
        target.push(Some(key(100)));
        assert_eq!(target.keys(0..2).cloned().collect::<Vec<_>>(), vec![key(62), key(100)]);
    }
}
