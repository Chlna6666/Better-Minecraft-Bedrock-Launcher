//! Physical ownership of unique Frame records. Logical indices are projected
//! through page ends; moving a page descriptor never moves its records.
use super::{RecordSplicePlan, SpliceSource};
use std::ops::{Index, IndexMut, Range};

const PAGE_SIZE: usize = 32;

struct Page<T> {
    end: usize,
    records: Vec<T>,
}

pub(crate) struct RecordPages<T> {
    pages: Vec<Page<T>>,
    spare: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for RecordPages<T> {
    fn default() -> Self {
        Self { pages: Vec::new(), spare: Vec::new(), len: 0 }
    }
}

impl<T> RecordPages<T> {
    pub(crate) fn len(&self) -> usize { self.len }
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }

    fn locate(&self, index: usize) -> Option<(usize, usize)> {
        if index >= self.len { return None; }
        let page = self.pages.partition_point(|page| page.end <= index);
        let start = self.pages[page].end - self.pages[page].records.len();
        Some((page, index - start))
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
        let first = self.pages.partition_point(|page| page.end <= range.start);
        let last = self.pages.partition_point(|page| page.end < range.end);
        let end = if range.is_empty() { first } else { last + 1 };
        self.pages[first..end].iter().flat_map(move |page| {
            let start = page.end - page.records.len();
            let local_start = range.start.saturating_sub(start);
            let local_end = range.end.min(page.end) - start;
            page.records[local_start..local_end].iter()
        })
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.pages.iter().flat_map(|page| page.records.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.pages.iter_mut().flat_map(|page| page.records.iter_mut())
    }

    fn push_page(&mut self, records: Vec<T>) {
        if records.is_empty() { return; }
        self.len += records.len();
        self.pages.push(Page { end: self.len, records });
    }

    pub(crate) fn push(&mut self, record: T) {
        if let Some(page) = self.pages.last_mut()
            && page.records.len() < PAGE_SIZE
            && page.records.len() < page.records.capacity()
        {
            page.records.push(record);
            self.len += 1;
            page.end = self.len;
            return;
        }
        let mut records = self.spare.pop().unwrap_or_else(|| Vec::with_capacity(PAGE_SIZE));
        records.push(record);
        self.push_page(records);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.len { return; }
        while self.pages.last().is_some_and(|page| page.end - page.records.len() >= len) {
            let mut records = self.pages.pop().unwrap().records;
            records.clear();
            // Cut pages are exact-sized. Recycling tiny fragments as
            // construction pages would permanently fragment the next frame.
            if records.capacity() >= PAGE_SIZE {
                self.spare.push(records);
            }
        }
        if let Some(page) = self.pages.last_mut() {
            let start = page.end - page.records.len();
            page.records.truncate(len - start);
            page.end = len;
        }
        self.len = len;
    }

    pub(crate) fn clear(&mut self) { self.truncate(0); }

    pub(crate) fn capacity(&self) -> usize {
        self.pages.iter().map(|page| page.records.capacity())
            .chain(self.spare.iter().map(Vec::capacity)).sum()
    }

    pub(super) fn retained_inline_bytes(&self) -> usize {
        self.capacity().saturating_mul(std::mem::size_of::<T>())
            .saturating_add(self.pages.capacity().saturating_mul(std::mem::size_of::<Page<T>>()))
            .saturating_add(self.spare.capacity().saturating_mul(std::mem::size_of::<Vec<T>>()))
    }

    // Only unused construction allocations may be released here. Shrinking
    // a live page would invalidate its physical identity.
    pub(crate) fn shrink_to(&mut self, floor: usize) {
        let mut capacity = self.capacity();
        while let Some(last) = self.spare.last() {
            if capacity.saturating_sub(last.capacity()) < floor { break; }
            capacity -= self.spare.pop().unwrap().capacity();
        }
        self.pages.shrink_to_fit();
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
            transfers.push(Transfer { replacement, retired, len, cut });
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
        Self { pages: std::mem::take(&mut source.pages).into_iter(), cut: None }
    }

    fn transfer(&mut self, transfer: Transfer<T>) -> Vec<T> {
        if let Some(mut records) = transfer.cut {
            if self.cut.is_none() {
                self.cut = Some(self.pages.next().expect("prepared page").records.into_iter());
            }
            let source = self.cut.as_mut().unwrap();
            records.extend(source.by_ref().take(transfer.len));
            assert_eq!(records.len(), transfer.len);
            if source.len() == 0 { self.cut = None; }
            records
        } else {
            assert!(self.cut.is_none());
            let records = self.pages.next().expect("prepared whole page").records;
            assert_eq!(records.len(), transfer.len);
            records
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
    destination: RecordPages<T>,
    retired: RecordPages<T>,
}

impl<'a, T> RecordOwnerSplice<'a, T> {
    pub(in crate::window) fn prepare(
        plan: &'a RecordSplicePlan, old: &RecordPages<T>, replacement: &RecordPages<T>,
    ) -> Option<Self> {
        if !plan.can_move_owners(old.len(), replacement.len()) { return None; }
        let mut consumed = 0;
        let in_place = plan.edits.iter().all(|edit| {
            if edit.old.len() != edit.replacement.len() || edit.replacement.start != consumed {
                return false;
            }
            consumed = edit.replacement.end;
            true
        }) && consumed == replacement.len();
        let mut result = Self {
            plan, in_place, transfers: Vec::new(),
            destination: RecordPages::default(), retired: RecordPages::default(),
        };
        if in_place || plan.edits.is_empty() { return Some(result); }
        let mut old_position = Position::default();
        let mut new_position = Position::default();
        let mut valid = Some(());
        plan.visit_ranges(|source, range| {
            if valid.is_none() { return; }
            let (position, store, replacement) = match source {
                SpliceSource::Retained => (&mut old_position, old, false),
                SpliceSource::Replacement => (&mut new_position, replacement, true),
            };
            valid = position.prepare(store, range.start, replacement, true, &mut result.transfers)
                .and_then(|_| position.prepare(store, range.end, replacement, false, &mut result.transfers));
        });
        valid?;
        old_position.prepare(old, old.len(), false, true, &mut result.transfers)?;
        new_position.prepare(replacement, replacement.len(), true, true, &mut result.transfers)?;
        let retired_count = result.transfers.iter().filter(|transfer| transfer.retired).count();
        result.destination.pages.try_reserve_exact(result.transfers.len() - retired_count).ok()?;
        result.retired.pages.try_reserve_exact(retired_count).ok()?;
        Some(result)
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
        let mut old_source = Source::take(old);
        let mut new_source = Source::take(replacement);
        for transfer in self.transfers {
            let source = if transfer.replacement { &mut new_source } else { &mut old_source };
            let destination = if transfer.retired { &mut self.retired } else { &mut self.destination };
            destination.push_page(source.transfer(transfer));
        }
        assert!(old_source.cut.is_none() && old_source.pages.len() == 0);
        assert!(new_source.cut.is_none() && new_source.pages.len() == 0);
        debug_assert_eq!(self.destination.len(), self.plan.len());
        old.pages = self.destination.pages;
        old.len = self.destination.len;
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

    #[test]
    fn variable_edits_move_only_cut_pages_and_defer_all_retirement() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..160).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (200..240).map(|i| Owner(i, drops.clone())).collect();
        let prefix = &old[0] as *const Owner;
        let suffix = &old[128] as *const Owner;
        let plan = RecordSplicePlan::new(160, 40, &[(33..35, 2..7), (96..99, 8..9)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &old, &new).unwrap();
        drop(candidate);
        assert_eq!(drops.get(), 0);
        assert_eq!(old.len(), 160);
        let retired = RecordOwnerSplice::prepare(&plan, &old, &new).unwrap().adopt(&mut old, &mut new);
        let expected: Vec<_> = (0..33).chain(202..207).chain(35..96).chain(208..209).chain(99..160).collect();
        assert_eq!(old.iter().map(|owner| owner.0).collect::<Vec<_>>(), expected);
        assert_eq!(&old[0] as *const Owner, prefix);
        assert_eq!(&old[129] as *const Owner, suffix);
        assert!(new.is_empty());
        assert_eq!(retired.len(), 39);
        assert_eq!(drops.get(), 0);
        drop(retired);
        assert_eq!(drops.get(), 39);
        drop(old);
        assert_eq!(drops.get(), 200);
    }

    #[test]
    fn range_and_truncate_cross_page_boundaries() {
        let mut records: RecordPages<_> = (0..100).collect();
        assert_eq!(records.range(30..66).copied().collect::<Vec<_>>(), (30..66).collect::<Vec<_>>());
        assert_eq!(records.range(32..32).count(), 0);
        assert_eq!(records.range(100..100).count(), 0);
        let first = &records[0] as *const i32;
        records.truncate(35);
        records.extend(35..70);
        assert_eq!(&records[0] as *const i32, first);
        assert_eq!(records.iter().copied().collect::<Vec<_>>(), (0..70).collect::<Vec<_>>());
        records.clear();
        assert!(records.is_empty());
        records.shrink_to(0);
        assert_eq!(records.capacity(), 0);
    }

    #[test]
    fn rejects_duplicate_replacement_and_keeps_equal_edit_addresses() {
        let mut old: RecordPages<_> = (0..80).collect();
        let mut new: RecordPages<_> = (100..104).collect();
        let invalid = RecordSplicePlan::new(80, 4, &[(1..2, 0..2), (3..4, 1..3)]).unwrap();
        assert!(RecordOwnerSplice::prepare(&invalid, &old, &new).is_none());
        let before = &old[64] as *const i32;
        let plan = RecordSplicePlan::new(80, 4, &[(1..3, 0..2), (40..42, 2..4)]).unwrap();
        let retired = RecordOwnerSplice::prepare(&plan, &old, &new).unwrap().adopt(&mut old, &mut new);
        assert_eq!(&old[64] as *const i32, before);
        assert_eq!(retired.iter().copied().collect::<Vec<_>>(), vec![1, 2, 40, 41]);
        assert_eq!(old[1], 100);
        assert_eq!(old[41], 103);
    }
}
