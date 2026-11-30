//! Physical ownership of unique Frame records. Logical indices are projected
//! through a page-length aggregate directory; moving a descriptor never moves its records.
use super::{RecordSplicePlan, SpliceSource};
use collections::FxHashMap;
use std::{ops::{Index, IndexMut, Range}, sync::atomic::{AtomicU64, Ordering}};

const PAGE_BITS: u32 = 5;
const PAGE_SIZE: usize = 1 << PAGE_BITS;
const SLOT_MASK: u64 = (PAGE_SIZE - 1) as u64;
static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

fn next_page_id() -> u64 {
    let id = NEXT_PAGE.fetch_add(1, Ordering::Relaxed);
    assert!(id < (u64::MAX >> PAGE_BITS), "native record page identity exhausted");
    id
}

/// A slot in an owning page, not an absolute frame coordinate. Identities
/// are internal to the live record store; a replaced slot is re-registered
/// by its owner even when an equal-length edit preserves the allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RecordId(std::num::NonZeroU64);

impl RecordId {
    pub(crate) const AMBIGUOUS: Self = Self(std::num::NonZeroU64::MAX);

    fn new(page: u64, offset: usize) -> Self {
        debug_assert!(offset < PAGE_SIZE);
        Self(std::num::NonZeroU64::new((page << PAGE_BITS) | offset as u64).expect("nonzero page identity"))
    }
}

struct Page<T> {
    id: u64,
    records: Vec<T>,
}

/// Fenwick page-length aggregates. Each entry owns the length of its
/// canonical binary interval, never a page's absolute end coordinate.
/// Page count/order and identity remain in the unique native directory.
/// Appending or resizing the final page never writes an existing prefix.
#[derive(Default)]
struct PageLengths {
    sums: Vec<usize>,
}

impl PageLengths {
    fn prefix(&self, mut count: usize) -> usize {
        debug_assert!(count <= self.sums.len());
        let mut len = 0;
        while count != 0 {
            len += self.sums[count - 1];
            count &= count - 1;
        }
        len
    }

    fn push(&mut self, len: usize) {
        let count = self.sums.len();
        let next = count + 1;
        let base = next & (next - 1);
        let inherited = if base == count { 0 } else { self.prefix(count) - self.prefix(base) };
        self.sums.push(inherited + len);
    }

    fn extend_last(&mut self, count: usize) {
        *self.sums.last_mut().expect("live tail page") += count;
    }

    fn shrink_last(&mut self, count: usize) {
        *self.sums.last_mut().expect("live tail page") -= count;
    }

    fn truncate(&mut self, count: usize) {
        self.sums.truncate(count);
    }

    /// Number and total length of whole pages at or before a logical
    /// checkpoint. Binary lifting visits at most one node per tree level.
    fn seek(&self, index: usize) -> (usize, usize) {
        let n = self.sums.len();
        if n == 0 { return (0, 0); }
        let mut step = 1usize << (usize::BITS - 1 - n.leading_zeros());
        let mut count = 0;
        let mut prefix = 0;
        while step != 0 {
            let next = count + step;
            if next <= n && self.sums[next - 1] <= index - prefix {
                prefix += self.sums[next - 1];
                count = next;
            }
            step >>= 1;
        }
        (count, prefix)
    }
}

pub(crate) struct RecordPages<T> {
    pages: Vec<Page<T>>,
    lengths: PageLengths,
    // Native directory, one entry per owning page, never one per record.
    directory: FxHashMap<u64, usize>,
    spare: Vec<Vec<T>>,
    len: usize,
    live_capacity: usize,
    spare_capacity: usize,
}

impl<T> Default for RecordPages<T> {
    fn default() -> Self {
        Self {
            pages: Vec::new(), lengths: PageLengths::default(), directory: FxHashMap::default(), spare: Vec::new(),
            len: 0, live_capacity: 0, spare_capacity: 0,
        }
    }
}

impl<T> RecordPages<T> {
    pub(crate) fn len(&self) -> usize { self.len }
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }

    fn locate(&self, index: usize) -> Option<(usize, usize)> {
        if index >= self.len { return None; }
        let (page, start) = self.lengths.seek(index);
        Some((page, index - start))
    }

    pub(crate) fn identity(&self, index: usize) -> Option<RecordId> {
        let (page, offset) = self.locate(index)?;
        Some(RecordId::new(self.pages[page].id, offset))
    }

    pub(crate) fn resolve(&self, identity: RecordId) -> Option<(usize, &T)> {
        if identity == RecordId::AMBIGUOUS { return None; }
        let bits = identity.0.get();
        let index = *self.directory.get(&(bits >> PAGE_BITS))?;
        let page = self.pages.get(index)?;
        let offset = (bits & SLOT_MASK) as usize;
        let record = page.records.get(offset)?;
        Some((self.lengths.prefix(index) + offset, record))
    }

    pub(crate) fn position(&self, identity: RecordId) -> Option<usize> {
        self.resolve(identity).map(|(position, _)| position)
    }

    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        let (page, offset) = self.locate(index)?;
        self.pages[page].records.get(offset)
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        let (page, offset) = self.locate(index)?;
        self.pages[page].records.get_mut(offset)
    }

    pub(crate) fn contains_range(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
    }

    pub(crate) fn range(&self, range: Range<usize>) -> impl Iterator<Item = &T> {
        assert!(self.contains_range(&range));
        let (first, mut start) = self.lengths.seek(range.start);
        let end = if range.is_empty() { first } else { self.lengths.seek(range.end - 1).0 + 1 };
        self.pages[first..end].iter().flat_map(move |page| {
            let page_start = start;
            start += page.records.len();
            let local_start = range.start.saturating_sub(page_start);
            let local_end = range.end.min(start) - page_start;
            page.records[local_start..local_end].iter()
        })
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.pages.iter().flat_map(|page| page.records.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.pages.iter_mut().flat_map(|page| page.records.iter_mut())
    }

    fn push_page(&mut self, page: Page<T>) {
        if page.records.is_empty() { return; }
        self.len += page.records.len();
        self.live_capacity += page.records.capacity();
        self.lengths.push(page.records.len());
        let previous = self.directory.insert(page.id, self.pages.len());
        debug_assert!(previous.is_none());
        self.pages.push(page);
    }

    pub(crate) fn push(&mut self, record: T) {
        if let Some(page) = self.pages.last_mut()
            && page.records.len() < PAGE_SIZE
            && page.records.len() < page.records.capacity()
        {
            page.records.push(record);
            self.len += 1;
            self.lengths.extend_last(1);
            return;
        }
        let mut records = match self.spare.pop() {
            Some(records) => {
                self.spare_capacity -= records.capacity();
                records
            }
            None => Vec::with_capacity(PAGE_SIZE),
        };
        records.push(record);
        self.push_page(Page { id: next_page_id(), records });
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.len { return; }
        while self.pages.last().is_some_and(|page| self.len - page.records.len() >= len) {
            let page = self.pages.pop().unwrap();
            self.len -= page.records.len();
            self.lengths.truncate(self.pages.len());
            self.directory.remove(&page.id);
            let mut records = page.records;
            self.live_capacity -= records.capacity();
            records.clear();
            // Cut pages are exact-sized. Recycling tiny fragments as
            // construction pages would permanently fragment the next frame.
            if records.capacity() >= PAGE_SIZE {
                self.spare_capacity += records.capacity();
                self.spare.push(records);
            }
        }
        if let Some(page) = self.pages.last_mut() {
            let removed = self.len - len;
            page.records.truncate(page.records.len() - removed);
            self.lengths.shrink_last(removed);
        }
        self.len = len;
    }

    pub(crate) fn clear(&mut self) { self.truncate(0); }

    pub(crate) fn capacity(&self) -> usize {
        self.live_capacity + self.spare_capacity
    }

    pub(super) fn retained_inline_bytes(&self) -> usize {
        self.capacity().saturating_mul(std::mem::size_of::<T>())
            .saturating_add(self.pages.capacity().saturating_mul(std::mem::size_of::<Page<T>>()))
            .saturating_add(self.lengths.sums.capacity().saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(self.spare.capacity().saturating_mul(std::mem::size_of::<Vec<T>>()))
            .saturating_add(self.directory.capacity().saturating_mul(std::mem::size_of::<(u64, usize)>()))
    }

    // Only unused construction allocations may be released here. Shrinking
    // a live page would invalidate its physical identity.
    pub(crate) fn shrink_to(&mut self, floor: usize) {
        let mut capacity = self.capacity();
        while let Some(last) = self.spare.last() {
            if capacity.saturating_sub(last.capacity()) < floor { break; }
            let released = self.spare.pop().unwrap().capacity();
            self.spare_capacity -= released;
            capacity -= released;
        }
        self.pages.shrink_to_fit();
        self.lengths.sums.shrink_to_fit();
        self.directory.shrink_to_fit();
        self.spare.shrink_to_fit();
    }

    pub(crate) fn trim(&mut self, floor: usize, multiplier: usize) {
        let target = floor.max(self.len);
        if self.capacity() > target.saturating_mul(multiplier) {
            self.shrink_to(target);
        }
    }
}

impl<T> Index<usize> for RecordPages<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T { self.get(index).expect("native record index") }
}

impl<T> IndexMut<usize> for RecordPages<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.get_mut(index).expect("native record index")
    }
}

impl<T> Extend<T> for RecordPages<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for record in iter { self.push(record); }
    }
}

impl<T> FromIterator<T> for RecordPages<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut result = Self::default();
        result.extend(iter);
        result
    }
}

struct Transfer<T> {
    replacement: bool,
    retired: bool,
    source_start: usize,
    len: usize,
    // None transfers the entire original page allocation.
    cut: Option<Vec<T>>,
}

#[derive(Default)]
struct Position { page: usize, offset: usize, logical: usize }

impl Position {
    fn prepare<T>(
        &mut self, source: &RecordPages<T>, end: usize, replacement: bool,
        retired: bool, transfers: &mut Vec<Transfer<T>>,
    ) -> Option<()> {
        if end < self.logical || end > source.len { return None; }
        while self.logical < end {
            let page = source.pages.get(self.page)?;
            let available = page.records.len().checked_sub(self.offset)?;
            let len = available.min(end - self.logical);
            let cut = if self.offset == 0 && len == available {
                None
            } else {
                let mut records = Vec::new();
                records.try_reserve_exact(len).ok()?;
                Some(records)
            };
            transfers.try_reserve(1).ok()?;
            transfers.push(Transfer { replacement, retired, source_start: self.logical, len, cut });
            self.logical += len;
            self.offset += len;
            if self.offset == page.records.len() {
                self.page += 1;
                self.offset = 0;
            }
        }
        Some(())
    }
}

struct Source<T> {
    pages: std::vec::IntoIter<Page<T>>,
    cut: Option<std::vec::IntoIter<T>>,
}

impl<T> Source<T> {
    fn take(source: &mut RecordPages<T>) -> Self {
        source.len = 0;
        source.live_capacity = 0;
        source.directory.clear();
        source.lengths.truncate(0);
        Self { pages: std::mem::take(&mut source.pages).into_iter(), cut: None }
    }

    /// Detach only descriptors at or after the first edited page. The
    /// stable prefix keeps its native directory entries and allocations.
    fn take_suffix(source: &mut RecordPages<T>, prefix_pages: usize, mut scratch: Vec<Page<T>>) -> Self {
        debug_assert!(scratch.is_empty() && scratch.capacity() >= source.pages.len() - prefix_pages);
        for page in source.pages.drain(prefix_pages..) {
            let removed = source.directory.remove(&page.id);
            debug_assert!(removed.is_some());
            source.live_capacity -= page.records.capacity();
            scratch.push(page);
        }
        source.lengths.truncate(prefix_pages);
        source.len = source.lengths.prefix(prefix_pages);
        Self { pages: scratch.into_iter(), cut: None }
    }

    fn transfer(&mut self, transfer: Transfer<T>) -> Page<T> {
        if let Some(mut records) = transfer.cut {
            if self.cut.is_none() {
                self.cut = Some(self.pages.next().expect("prepared page").records.into_iter());
            }
            let source = self.cut.as_mut().unwrap();
            records.extend(source.by_ref().take(transfer.len));
            assert_eq!(records.len(), transfer.len);
            if source.len() == 0 { self.cut = None; }
            Page { id: next_page_id(), records }
        } else {
            assert!(self.cut.is_none());
            let page = self.pages.next().expect("prepared whole page");
            assert_eq!(page.records.len(), transfer.len);
            page
        }
    }
}

/// Prepared native adoption. The committed owner is never mutated during
/// admission, and all cut-page and descriptor allocations precede the
/// publication lease. Retirement stays in the same owning page format.
pub(in crate::window) struct RecordOwnerSplice<'a, T> {
    plan: &'a RecordSplicePlan,
    in_place: bool,
    transfers: Vec<Transfer<T>>,
    // Whole pages strictly before the first edit need no transfer or
    // directory publication. Scratch holds only detached suffix descriptors.
    prefix_pages: usize,
    suffix_scratch: Vec<Page<T>>,
    // Only surviving pieces of physically cut old pages need new slot IDs.
    relocated: Vec<Range<usize>>,
    destination: RecordPages<T>,
    retired: RecordPages<T>,
}

impl<'a, T> RecordOwnerSplice<'a, T> {
    pub(in crate::window) fn prepare(
        plan: &'a RecordSplicePlan, old: &mut RecordPages<T>, replacement: &RecordPages<T>,
    ) -> Option<Self> {
        if !plan.can_move_owners(old.len(), replacement.len()) { return None; }
        // Unique replacement ownership was certified above. Even when
        // scratch contains unused records, equal-length edits can exchange
        // just their selected slots; the remaining scratch owners retire
        // with the replaced owners. No committed page changes identity.
        let in_place = plan.edits.iter().all(|edit|
            edit.old.len() == edit.replacement.len()
        );
        let mut result = Self {
            plan, in_place, transfers: Vec::new(), prefix_pages: 0,
            suffix_scratch: Vec::new(), relocated: Vec::new(),
            destination: RecordPages::default(), retired: RecordPages::default(),
        };
        if in_place || plan.edits.is_empty() { return Some(result); }
        let first_edit = plan.edits.first()?.old.start;
        let (prefix_pages, prefix_len) = old.lengths.seek(first_edit);
        result.prefix_pages = prefix_pages;
        let mut old_position = Position { page: prefix_pages, offset: 0, logical: prefix_len };
        let mut new_position = Position::default();
        let mut valid = Some(());
        plan.visit_ranges(|source, range| {
            if valid.is_none() { return; }
            let (position, store, replacement, range) = match source {
                SpliceSource::Retained => (
                    &mut old_position, &*old, false,
                    range.start.max(prefix_len)..range.end.max(prefix_len),
                ),
                SpliceSource::Replacement => (&mut new_position, replacement, true, range),
            };
            valid = position.prepare(store, range.start, replacement, true, &mut result.transfers)
                .and_then(|_| position.prepare(store, range.end, replacement, false, &mut result.transfers));
        });
        valid?;
        old_position.prepare(old, old.len(), false, true, &mut result.transfers)?;
        new_position.prepare(replacement, replacement.len(), true, true, &mut result.transfers)?;
        let retired_count = result.transfers.iter().filter(|transfer| transfer.retired).count();
        let adopted_count = result.transfers.len() - retired_count;
        if prefix_pages == 0 {
            result.destination.pages.try_reserve_exact(adopted_count).ok()?;
            result.destination.lengths.sums.try_reserve_exact(adopted_count).ok()?;
            result.destination.directory.try_reserve(adopted_count).ok()?;
        } else {
            // Reserve before publication. The old directory is retained;
            // allow for every suffix insertion even if removals leave
            // tombstones. No allocation is required for the detached pages.
            result.suffix_scratch.try_reserve_exact(old.pages.len() - prefix_pages).ok()?;
            let final_pages = prefix_pages.checked_add(adopted_count)?;
            old.pages.try_reserve(final_pages.saturating_sub(old.pages.len())).ok()?;
            old.lengths.sums.try_reserve(final_pages.saturating_sub(old.lengths.sums.len())).ok()?;
            old.directory.try_reserve(adopted_count).ok()?;
        }
        result.retired.pages.try_reserve_exact(retired_count).ok()?;
        result.retired.lengths.sums.try_reserve_exact(retired_count).ok()?;
        result.retired.directory.try_reserve(retired_count).ok()?;
        for transfer in &result.transfers {
            if !transfer.replacement && !transfer.retired && transfer.cut.is_some() {
                result.relocated.try_reserve(1).ok()?;
                result.relocated.push(transfer.source_start..transfer.source_start + transfer.len);
            }
        }
        Some(result)
    }

    pub(in crate::window) fn relocates_identity(&self, old_position: usize) -> bool {
        let index = self.relocated.partition_point(|range| range.end <= old_position);
        self.relocated.get(index).is_some_and(|range| range.contains(&old_position))
    }

    pub(in crate::window) fn adopt(
        mut self, old: &mut RecordPages<T>, replacement: &mut RecordPages<T>,
    ) -> RecordPages<T> {
        assert!(self.plan.can_move_owners(old.len(), replacement.len()));
        if self.in_place || self.plan.edits.is_empty() {
            for edit in &self.plan.edits {
                for (old_index, new_index) in edit.old.clone().zip(edit.replacement.clone()) {
                    std::mem::swap(&mut old[old_index], &mut replacement[new_index]);
                }
            }
            return std::mem::take(replacement);
        }
        let mut old_source = if self.prefix_pages == 0 {
            Source::take(old)
        } else {
            Source::take_suffix(old, self.prefix_pages, std::mem::take(&mut self.suffix_scratch))
        };
        let mut new_source = Source::take(replacement);
        for transfer in self.transfers {
            let source = if transfer.replacement { &mut new_source } else { &mut old_source };
            let destination = if transfer.retired {
                &mut self.retired
            } else if self.prefix_pages == 0 {
                &mut self.destination
            } else {
                &mut *old
            };
            destination.push_page(source.transfer(transfer));
        }
        assert!(old_source.cut.is_none() && old_source.pages.len() == 0);
        assert!(new_source.cut.is_none() && new_source.pages.len() == 0);
        if self.prefix_pages == 0 {
            old.pages = self.destination.pages;
            old.lengths = self.destination.lengths;
            old.directory = self.destination.directory;
            old.len = self.destination.len;
            old.live_capacity = self.destination.live_capacity;
        }
        debug_assert_eq!(old.len(), self.plan.len());
        self.retired
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Owner(usize, Rc<Cell<usize>>);
    impl Drop for Owner {
        fn drop(&mut self) { self.1.set(self.1.get() + 1); }
    }

    fn assert_capacity<T>(records: &RecordPages<T>) {
        assert_eq!(records.lengths.sums.len(), records.pages.len());
        let mut start = 0;
        for (index, page) in records.pages.iter().enumerate() {
            assert_eq!(records.lengths.prefix(index), start);
            assert_eq!(records.lengths.seek(start), (index, start));
            assert_eq!(records.lengths.seek(start + page.records.len() - 1), (index, start));
            start += page.records.len();
        }
        assert_eq!(records.lengths.prefix(records.pages.len()), records.len());
        assert_eq!(records.lengths.seek(records.len()), (records.pages.len(), records.len()));
        assert_eq!(records.capacity(), records.pages.iter()
            .map(|page| page.records.capacity()).chain(records.spare.iter().map(Vec::capacity))
            .sum::<usize>());
    }

    #[test]
    fn page_length_aggregates_match_every_checkpoint_and_keep_prefix_unchanged() {
        let mut tree = PageLengths::default();
        let mut sizes = Vec::new();
        for i in 0..130 {
            let size = (i * 17 % 32) + 1;
            let before = tree.sums.clone();
            tree.push(size);
            assert_eq!(&tree.sums[..i], before.as_slice());
            sizes.push(size);
            for count in 0..=sizes.len() {
                assert_eq!(tree.prefix(count), sizes[..count].iter().sum::<usize>());
            }
        }
        for (index, size) in sizes.iter().copied().enumerate() {
            let start = tree.prefix(index);
            for position in start..start + size {
                assert_eq!(tree.seek(position), (index, start));
            }
        }
        let count = sizes.len();
        let prefix = tree.sums[..count - 1].to_vec();
        tree.extend_last(7);
        assert_eq!(&tree.sums[..count - 1], prefix.as_slice());
        assert_eq!(tree.prefix(count), sizes.iter().sum::<usize>() + 7);
        tree.shrink_last(7);
        assert_eq!(tree.prefix(count), sizes.iter().sum::<usize>());
        tree.truncate(65);
        assert_eq!(tree.prefix(65), sizes[..65].iter().sum::<usize>());
        tree.push(13);
        assert_eq!(tree.prefix(66), sizes[..65].iter().sum::<usize>() + 13);
    }

    #[test]
    fn variable_edits_move_only_cut_pages_and_defer_all_retirement() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..160).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (200..240).map(|i| Owner(i, drops.clone())).collect();
        let prefix = &old[0] as *const Owner;
        let suffix = &old[128] as *const Owner;
        let prefix_id = old.identity(0).unwrap();
        let suffix_id = old.identity(128).unwrap();
        let cut_id = old.identity(35).unwrap();
        let plan = RecordSplicePlan::new(160, 40, &[(33..35, 2..7), (96..99, 8..9)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(!candidate.relocates_identity(0));
        assert!(candidate.relocates_identity(35));
        assert!(!candidate.relocates_identity(128));
        drop(candidate);
        assert_eq!(drops.get(), 0);
        assert_eq!(old.len(), 160);
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        let expected: Vec<_> = (0..33).chain(202..207).chain(35..96).chain(208..209).chain(99..160).collect();
        assert_eq!(old.iter().map(|owner| owner.0).collect::<Vec<_>>(), expected);
        assert_eq!(&old[0] as *const Owner, prefix);
        assert_eq!(&old[129] as *const Owner, suffix);
        assert_eq!(old.identity(129), Some(suffix_id));
        assert_eq!(old.position(suffix_id), Some(129));
        assert_eq!(old.position(prefix_id), Some(0));
        assert_eq!(old.position(cut_id), None);
        assert_eq!(old.identity(38).and_then(|id| old.position(id)), Some(38));
        assert!(new.is_empty());
        assert_eq!(retired.len(), 39);
        assert_capacity(&old);
        assert_capacity(&new);
        assert_capacity(&retired);
        assert_eq!(drops.get(), 0);
        drop(retired);
        assert_eq!(drops.get(), 39);
        drop(old);
        assert_eq!(drops.get(), 200);
    }

    #[test]
    fn variable_tail_edits_keep_prefix_out_of_transfers_and_directory_rebuild() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..1024).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (2000..2008).map(|i| Owner(i, drops.clone())).collect();
        let prefix: Vec<_> = (0..992).map(|index| (old.identity(index).unwrap(), &old[index] as *const Owner)).collect();
        let plan = RecordSplicePlan::new(1024, 8, &[(1000..1002, 1..6)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert_eq!(candidate.prefix_pages, 31);
        assert!(candidate.transfers.iter().filter(|transfer| !transfer.replacement)
            .all(|transfer| transfer.source_start >= 992));
        assert!(candidate.destination.pages.is_empty());
        drop(candidate);
        assert_eq!(old.len(), 1024);
        assert_eq!(drops.get(), 0);
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        assert_eq!(old.len(), 1027);
        for (index, (id, address)) in prefix.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
            assert_eq!(&old[index] as *const Owner, address);
        }
        assert_eq!(old.range(998..1008).map(|owner| owner.0).collect::<Vec<_>>(),
            vec![998, 999, 2001, 2002, 2003, 2004, 2005, 1002, 1003, 1004]);
        assert_eq!(retired.len(), 5);
        assert_capacity(&old);
        assert_capacity(&retired);
        assert_capacity(&new);
        assert_eq!(drops.get(), 0);
        drop(retired);
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn append_only_variable_edit_keeps_every_committed_page() {
        let mut old: RecordPages<_> = (0..67).collect();
        let mut new: RecordPages<_> = (100..105).collect();
        let ids: Vec<_> = (0..67).map(|i| old.identity(i).unwrap()).collect();
        let plan = RecordSplicePlan::new(67, 5, &[(67..67, 1..4)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert_eq!(candidate.prefix_pages, 3);
        assert!(candidate.transfers.iter().all(|transfer| transfer.replacement));
        let retired = candidate.adopt(&mut old, &mut new);
        assert_eq!(old.iter().copied().collect::<Vec<_>>(), (0..67).chain(101..104).collect::<Vec<_>>());
        assert_eq!(retired.iter().copied().collect::<Vec<_>>(), vec![100, 104]);
        for (index, id) in ids.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
        }
        assert_capacity(&old);
        assert_capacity(&retired);
    }

    #[test]
    fn range_and_truncate_cross_page_boundaries() {
        let mut records: RecordPages<_> = (0..100).collect();
        assert_eq!(records.range(30..66).copied().collect::<Vec<_>>(), (30..66).collect::<Vec<_>>());
        assert_eq!(records.range(32..32).count(), 0);
        assert_eq!(records.range(100..100).count(), 0);
        let first = &records[0] as *const i32;
        records.truncate(35);
        assert_capacity(&records);
        records.extend(35..70);
        assert_capacity(&records);
        assert_eq!(&records[0] as *const i32, first);
        assert_eq!(records.iter().copied().collect::<Vec<_>>(), (0..70).collect::<Vec<_>>());
        let old_id = records.identity(0).unwrap();
        records.clear();
        assert_eq!(records.position(old_id), None);
        records.push(0);
        assert_capacity(&records);
        assert_ne!(records.identity(0), Some(old_id));
        records.clear();
        assert!(records.is_empty());
        records.shrink_to(0);
        assert_eq!(records.capacity(), 0);
    }

    #[test]
    fn equal_edits_with_unused_scratch_keep_native_directory_and_defer_drops() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..160).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (200..212).map(|i| Owner(i, drops.clone())).collect();
        let ids: Vec<_> = (0..old.len()).map(|index| old.identity(index).unwrap()).collect();
        let addresses: Vec<_> = old.iter().map(|owner| owner as *const Owner).collect();
        let plan = RecordSplicePlan::new(160, 12, &[(31..33, 2..4), (100..102, 8..10)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(candidate.in_place);
        assert!(candidate.transfers.is_empty());
        let retired = candidate.adopt(&mut old, &mut new);
        assert!(new.is_empty());
        assert_eq!(retired.len(), 12);
        assert_eq!(drops.get(), 0);
        for (index, id) in ids.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
            assert_eq!(&old[index] as *const Owner, addresses[index]);
        }
        assert_eq!((old[31].0, old[32].0, old[100].0, old[101].0), (202, 203, 208, 209));
        assert_eq!(retired.iter().map(|owner| owner.0).collect::<Vec<_>>(),
            vec![200, 201, 31, 32, 204, 205, 206, 207, 100, 101, 210, 211]);
        assert_capacity(&old);
        assert_capacity(&retired);
        drop(retired);
        assert_eq!(drops.get(), 12);
        drop(old);
        assert_eq!(drops.get(), 172);
    }

    #[test]
    fn rejects_duplicate_replacement_and_keeps_equal_edit_addresses() {
        let mut old: RecordPages<_> = (0..80).collect();
        let mut new: RecordPages<_> = (100..104).collect();
        let invalid = RecordSplicePlan::new(80, 4, &[(1..2, 0..2), (3..4, 1..3)]).unwrap();
        assert!(RecordOwnerSplice::prepare(&invalid, &mut old, &new).is_none());
        let before = &old[64] as *const i32;
        let plan = RecordSplicePlan::new(80, 4, &[(1..3, 0..2), (40..42, 2..4)]).unwrap();
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        assert_eq!(&old[64] as *const i32, before);
        assert_eq!(retired.iter().copied().collect::<Vec<_>>(), vec![1, 2, 40, 41]);
        assert_eq!(old[1], 100);
        assert_eq!(old[41], 103);
    }
}
