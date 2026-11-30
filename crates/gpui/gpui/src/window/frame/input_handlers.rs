//! Native IME slot ownership. A prepared boundary shares slot owners
//! rather than cloning or taking platform handlers. Ordinary replay
//! still transfers the unique value into a newly registered occurrence.
use super::RecordSplicePlan;
use crate::window::native_occurrences::{OccurrenceDirectory, OccurrenceId, OccurrencePage, OccurrenceSpan, OccurrenceWriter};
use std::{cell::RefCell, ops::Range, rc::Rc};

struct Slot<T> {
    id: OccurrenceId,
    value: Rc<RefCell<Option<T>>>,
}

impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self { Self { id: self.id, value: self.value.clone() } }
}

impl<T> OccurrencePage for Slot<T> {
    fn len(&self) -> usize { 1 }
    fn first(&self) -> OccurrenceId { self.id }
    fn slice(&self, range: Range<usize>) -> Self {
        debug_assert_eq!(range, 0..1);
        self.clone()
    }
}

pub(in crate::window) struct InputHandlerStore<T> {
    slots: OccurrenceDirectory<Slot<T>>,
    writer: OccurrenceWriter,
}

impl<T> Default for InputHandlerStore<T> {
    fn default() -> Self {
        Self { slots: OccurrenceDirectory::default(), writer: OccurrenceWriter::default() }
    }
}

impl<T> InputHandlerStore<T> {
    pub(in crate::window) fn len(&self) -> usize { self.slots.weight() }
    pub(in crate::window) fn is_empty(&self) -> bool { self.len() == 0 }
    pub(in crate::window) fn capacity(&self) -> usize { self.slots.capacity() }

    pub(in crate::window) fn push(&mut self, handler: Option<T>) {
        self.slots.push(Slot {
            id: self.writer.reserve(1), value: Rc::new(RefCell::new(handler)),
        });
    }

    pub(in crate::window) fn clear(&mut self) {
        self.slots.clear(drop);
        self.writer.clear();
    }

    // Immutable shared directories have no detached spare buffers.
    pub(in crate::window) fn shrink_to(&mut self, _floor: usize) {}

    pub(in crate::window) fn take(&self, index: usize) -> Option<T> {
        self.slots.locate(index)?.0.value.borrow_mut().take()
    }

    pub(in crate::window) fn take_last(&self) -> Option<T> {
        self.slots.range(0..self.len()).rev().find_map(|(_, slot)| slot.value.borrow_mut().take())
    }

    /// Restore the active platform handler to its original vacancy,
    /// preserving both the registered occurrence and its relative spans.
    pub(in crate::window) fn restore(&mut self, handler: T) -> usize {
        let vacant = self.slots.range(0..self.len()).rev()
            .find(|(_, slot)| slot.value.borrow().is_none()).map(|(index, _)| index);
        if let Some(index) = vacant {
            *self.slots.locate(index).expect("live IME vacancy").0.value.borrow_mut() = Some(handler);
            index
        } else {
            let index = self.len();
            self.push(Some(handler));
            index
        }
    }

    pub(in crate::window) fn capture_span(&self, range: Range<usize>) -> Option<OccurrenceSpan> {
        OccurrenceSpan::capture(self.len(), range, |index| self.slots.identity_at(index))
    }

    pub(in crate::window) fn resolve_span(&self, span: OccurrenceSpan) -> Option<Range<usize>> {
        span.resolve(|id| self.slots.resolve(id))
    }

    pub(in crate::window) fn with_spliced_records(&self, replacement: &Self, plan: &RecordSplicePlan) -> Option<Self> {
        if !plan.can_move_owners(self.len(), replacement.len()) { return None; }
        let mut next = Self::default();
        plan.visit_ranges(|source, range| {
            let source = match source {
                super::SpliceSource::Retained => self,
                super::SpliceSource::Replacement => replacement,
            };
            next.slots.append_slice(&source.slots, range);
        });
        (next.len() == plan.len()).then_some(next)
    }

    pub(in crate::window) fn rollback_replay(&self, candidate: &Self, transfers: &mut Vec<(usize, usize)>) -> usize {
        let mut restored = 0;
        for (from, to) in transfers.drain(..).rev() {
            let (Some((source, _)), Some((destination, _))) =
                (self.slots.locate(from), candidate.slots.locate(to)) else {
                debug_assert!(false, "IME replay transfer index");
                continue;
            };
            let mut value = source.value.borrow_mut();
            if value.is_none() {
                *value = destination.value.borrow_mut().take();
                restored += usize::from(value.is_some());
            }
        }
        restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Handler(Rc<Cell<usize>>, usize);
    impl Drop for Handler { fn drop(&mut self) { self.0.set(self.0.get() + 1); } }

    #[test]
    fn native_ime_splice_preserves_owner_and_cancel_does_not_take_values() {
        let drops = Rc::new(Cell::new(0));
        let mut old = InputHandlerStore::default();
        let mut fresh = InputHandlerStore::default();
        for index in 0..4096 { old.push(Some(Handler(drops.clone(), index))); }
        for index in 0..5 { fresh.push(Some(Handler(drops.clone(), 5000+index))); }
        let suffix = old.capture_span(100..4096).unwrap();
        let retired = old.capture_span(2..3).unwrap();
        let entered = fresh.capture_span(0..5).unwrap();
        let plan = RecordSplicePlan::new(4096, 5, &[(2..6, 0..5)]).unwrap();
        let candidate = old.with_spliced_records(&fresh, &plan).unwrap();
        assert_eq!(candidate.resolve_span(suffix), Some(101..4097));
        assert_eq!(candidate.resolve_span(entered), Some(2..7));
        assert!(candidate.resolve_span(retired).is_none());
        assert!(Rc::ptr_eq(&old.slots.locate(100).unwrap().0.value,
            &candidate.slots.locate(101).unwrap().0.value));
        drop(candidate);
        assert_eq!(drops.get(), 0);
        let next = old.with_spliced_records(&fresh, &plan).unwrap();
        let retired_store = std::mem::replace(&mut old, next);
        drop(fresh);
        assert_eq!(drops.get(), 0);
        drop(retired_store);
        assert_eq!(drops.get(), 4);
        let platform = old.take(101).unwrap();
        assert_eq!(platform.1, 100);
        assert_eq!(old.restore(platform), 101);
        drop(old);
        assert_eq!(drops.get(), 4101);
    }

    #[test]
    fn native_ime_ordinary_replay_rollback_preserves_unique_value() {
        let mut old = InputHandlerStore::default();
        old.push(Some(42));
        let id = old.capture_span(0..1).unwrap();
        let mut scratch = InputHandlerStore::default();
        scratch.push(old.take(0));
        assert!(scratch.resolve_span(id).is_none());
        assert!(old.take(0).is_none());
        assert_eq!(old.rollback_replay(&scratch, &mut vec![(0, 0)]), 1);
        assert_eq!(old.take(0), Some(42));
        assert!(scratch.take(0).is_none());
    }
}
