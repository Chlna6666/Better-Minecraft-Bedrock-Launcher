//! Immutable callback pages. Callbacks retain their existing interior
//! mutability; a page never needs to be copied for event dispatch.
use crate::{MouseMoveEvent, window::hitbox::MouseListener};
use std::{any::TypeId, num::NonZeroU64, ops::Range, rc::Rc, sync::atomic::{AtomicU64, Ordering}};

const PAGE_SIZE: usize = 64;
static NEXT_MOUSE_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Logical callback occurrence, not the address of a shared closure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct MouseIdentity {
    instance: NonZeroU64,
    offset: usize,
}

impl MouseIdentity {
    fn advance(self, len: usize) -> Self {
        Self { offset: self.offset.checked_add(len).expect("mouse identity exhausted"), ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) struct MouseSpan {
    first: Option<MouseIdentity>,
    last: Option<MouseIdentity>,
    len: usize,
}

impl MouseSpan {
    pub(in crate::window) fn is_empty(self) -> bool { self.len == 0 }
}

struct Page {
    items: Rc<Vec<MouseListener>>,
    identity: MouseIdentity,
    end: usize,
    continuous_move: bool,
}

impl Page {
    fn start(&self) -> usize { self.end - self.items.len() }
    fn slice(&self, range: Range<usize>) -> &[MouseListener] {
        let start = self.start();
        &self.items[range.start.max(start) - start..range.end.min(self.end) - start]
    }
}

#[derive(Default)]
pub(crate) struct MouseListenerStore {
    pages: Vec<Page>,
    pending: Vec<MouseListener>,
    next_identity: Option<MouseIdentity>,
    // Ordinary replay writes a single monotonic run. Structural adoption
    // can interleave runs and must not use the ordered binary search then.
    unordered: bool,
    sealed_continuous_move: bool,
    len: usize,
}

impl MouseListenerStore {
    pub(crate) fn len(&self) -> usize { self.len }
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }

    pub(crate) fn contains(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
    }

    fn allocate(&mut self, len: usize) -> MouseIdentity {
        let first = *self.next_identity.get_or_insert_with(|| {
            let instance = NEXT_MOUSE_INSTANCE.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |value| value.checked_add(1)).expect("mouse instance exhausted");
            MouseIdentity { instance: NonZeroU64::new(instance).expect("nonzero mouse instance"), offset: 0 }
        });
        self.next_identity = Some(first.advance(len));
        first
    }

    fn pending_identity(&self) -> Option<MouseIdentity> {
        if self.pending.is_empty() { return None; }
        let next = self.next_identity?;
        Some(MouseIdentity { offset: next.offset.checked_sub(self.pending.len())?, ..next })
    }

    // Ordered pages from one instance with no holes can resolve by
    // arithmetic. The first/last page already provide the proof.
    fn dense_sealed_start(&self) -> Option<MouseIdentity> {
        if self.unordered { return None; }
        let first = self.pages.first()?.identity;
        let last = self.pages.last()?;
        let len = self.len - self.pending.len();
        (first.instance == last.identity.instance
            && last.identity.offset.checked_sub(first.offset)?.checked_add(last.items.len())? == len)
            .then_some(first)
    }

    fn identity_at(&self, index: usize) -> Option<MouseIdentity> {
        if index >= self.len { return None; }
        let pending_start = self.len - self.pending.len();
        if index >= pending_start {
            return Some(self.pending_identity()?.advance(index - pending_start));
        }
        if let Some(first) = self.dense_sealed_start() { return Some(first.advance(index)); }
        let page = self.pages.get(self.pages.partition_point(|page| page.end <= index))?;
        Some(page.identity.advance(index - page.start()))
    }

    fn resolve_identity(&self, id: MouseIdentity) -> Option<usize> {
        let local = |first: MouseIdentity, len: usize| {
            if first.instance != id.instance { return None; }
            id.offset.checked_sub(first.offset).filter(|offset| *offset < len)
        };
        if let Some(first) = self.pending_identity()
            && let Some(offset) = local(first, self.pending.len())
        {
            return Some(self.len - self.pending.len() + offset);
        }
        if let Some(first) = self.dense_sealed_start() {
            return local(first, self.len - self.pending.len());
        }
        let resolve = |page: &Page| Some(page.start() + local(page.identity, page.items.len())?);
        if self.unordered {
            self.pages.iter().find_map(resolve)
        } else {
            let index = self.pages.partition_point(|page| page.identity <= id);
            self.pages.get(index.checked_sub(1)?).and_then(resolve)
        }
    }

    pub(in crate::window) fn capture_span(&self, range: Range<usize>) -> Option<MouseSpan> {
        if !self.contains(&range) { return None; }
        if range.is_empty() {
            let first = match range.start.checked_sub(1) {
                Some(index) => Some(self.identity_at(index)?),
                None => None,
            };
            return Some(MouseSpan { first, last: None, len: 0 });
        }
        let first = self.identity_at(range.start)?;
        let last = if range.len() == 1 { first } else { self.identity_at(range.end - 1)? };
        Some(MouseSpan { first: Some(first), last: Some(last), len: range.len() })
    }

    pub(in crate::window) fn resolve_span(&self, span: MouseSpan) -> Option<Range<usize>> {
        if span.is_empty() {
            let index = match span.first {
                Some(id) => self.resolve_identity(id)?.checked_add(1)?,
                None => 0,
            };
            return Some(index..index);
        }
        let first = span.first?;
        let last = span.last?;
        let start = self.resolve_identity(first)?;
        let end = (if first == last { start } else { self.resolve_identity(last)? }).checked_add(1)?;
        (end.checked_sub(start)? == span.len).then_some(start..end)
    }

    fn append_page(&mut self, items: Rc<Vec<MouseListener>>, identity: MouseIdentity, continuous_move: bool) {
        debug_assert!(!items.is_empty() && self.pending.is_empty());
        if let Some(last) = self.pages.last()
            && last.identity.advance(last.items.len()) > identity
        {
            self.unordered = true;
        }
        self.len += items.len();
        self.sealed_continuous_move |= continuous_move;
        self.pages.push(Page { items, identity, end: self.len, continuous_move });
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &MouseListener> + '_ {
        self.pages.iter().flat_map(|page| page.items.iter()).chain(self.pending.iter())
    }

    fn pages_in(&self, range: &Range<usize>) -> &[Page] {
        let start = self.pages.partition_point(|page| page.end <= range.start);
        let end = self.pages.partition_point(|page| page.start() < range.end);
        &self.pages[start..end.max(start)]
    }

    pub(crate) fn range(&self, range: Range<usize>) -> impl Iterator<Item = &MouseListener> + '_ {
        assert!(self.contains(&range));
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)];
        self.pages_in(&range).iter().flat_map(move |page| page.slice(range.clone())).chain(tail.iter())
    }

    pub(crate) fn push(&mut self, listener: MouseListener) {
        self.allocate(1);
        self.pending.push(listener);
        self.len += 1;
        if self.pending.len() >= PAGE_SIZE { self.freeze(); }
    }

    pub(crate) fn freeze(&mut self) {
        if self.pending.is_empty() { return; }
        let identity = self.pending_identity().expect("pending mouse identity");
        let items = Rc::new(std::mem::take(&mut self.pending));
        let continuous_move = items.iter().any(|listener|
            listener.handles(TypeId::of::<MouseMoveEvent>(), true));
        self.len -= items.len();
        self.append_page(items, identity, continuous_move);
    }

    pub(crate) fn share(&mut self, source: &Self, range: Range<usize>) {
        self.share_pages(source, range, false);
    }

    /// Structural adoption must keep even short, complete native pages.
    /// Only an actually cut page clones bounded surviving callback handles.
    pub(in crate::window) fn share_boundary(&mut self, source: &Self, range: Range<usize>) {
        assert!(source.contains(&range));
        if range.is_empty() { return; }
        self.freeze();
        for page in source.pages_in(&range) {
            let start = range.start.max(page.start());
            let end = range.end.min(page.end);
            if start >= end { continue; }
            let identity = page.identity.advance(start - page.start());
            if start == page.start() && end == page.end {
                self.append_page(Rc::clone(&page.items), identity, page.continuous_move);
            } else {
                self.append_retained_cut(page.slice(start..end), identity);
            }
        }
        let pending_start = source.len - source.pending.len();
        let start = range.start.max(pending_start);
        if start < range.end {
            let local = start - pending_start;
            self.append_retained_cut(&source.pending[local..range.end - pending_start],
                source.pending_identity().expect("retained pending identity").advance(local));
        }
    }

    fn append_retained_cut(&mut self, listeners: &[MouseListener], identity: MouseIdentity) {
        let continuous_move = listeners.iter().any(|listener|
            listener.handles(TypeId::of::<MouseMoveEvent>(), true));
        self.append_page(Rc::new(listeners.to_vec()), identity, continuous_move);
    }

    /// Entering callbacks are new occurrences, even if their closure
    /// payload is shared with a retained source or repeated replacement.
    pub(in crate::window) fn share_boundary_replacement(&mut self, source: &Self, range: Range<usize>) {
        self.share_pages(source, range, true);
    }

    fn share_pages(&mut self, source: &Self, range: Range<usize>, preserve_complete: bool) {
        assert!(source.contains(&range));
        if range.is_empty() { return; }
        for page in source.pages_in(&range) {
            if range.start <= page.start() && range.end >= page.end
                && (preserve_complete || page.items.len() >= PAGE_SIZE / 2)
            {
                self.freeze();
                let identity = self.allocate(page.items.len());
                self.append_page(Rc::clone(&page.items), identity, page.continuous_move);
            } else {
                // Partial pages must not retain the retired callbacks in
                // the complement. Copy only the bounded survivor handles.
                for listener in page.slice(range.clone()) { self.push(listener.clone()); }
            }
        }
        let pending_start = source.len - source.pending.len();
        for listener in &source.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)] {
            self.push(listener.clone());
        }
    }

    pub(crate) fn has_continuous_move(&self) -> bool {
        self.sealed_continuous_move
            || self.pending.iter().any(|listener| listener.handles(TypeId::of::<MouseMoveEvent>(), true))
    }

    pub(crate) fn clear(&mut self) {
        self.pages.clear();
        self.pending.clear();
        self.next_identity = None;
        self.unordered = false;
        self.sealed_continuous_move = false;
        self.len = 0;
    }

    pub(crate) fn capacity(&self) -> usize {
        // Match the previous diagnostic's listener-record units.
        self.pending.capacity() + self.pages.iter().map(|page| page.items.capacity()).sum::<usize>()
    }

    pub(crate) fn shrink_to(&mut self, floor: usize) {
        self.pages.shrink_to(floor.div_ceil(PAGE_SIZE));
        self.pending.shrink_to(floor.min(PAGE_SIZE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MouseDownEvent;

    #[test]
    fn mouse_occurrences_survive_cuts_and_pending_sealing_but_not_replay() {
        let mut old = MouseListenerStore::default();
        for _ in 0..PAGE_SIZE * 2 + 3 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        let retained = old.capture_span(60..70).unwrap();
        let pending = old.capture_span(128..131).unwrap();
        let retired = old.capture_span(2..3).unwrap();
        let first = Rc::downgrade(&old.pages[0].items);
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..2);
        next.share_boundary_replacement(&old, 0..5);
        next.share_boundary(&old, 3..old.len());
        next.freeze();
        assert_eq!(next.resolve_span(retained), Some(64..74));
        assert_eq!(next.resolve_span(pending), Some(132..135));
        assert!(next.resolve_span(retired).is_none());
        assert_ne!(next.capture_span(2..7), old.capture_span(0..5));
        for index in 0..next.len() {
            assert_eq!(next.resolve_identity(next.identity_at(index).unwrap()), Some(index));
        }
        drop(old);
        assert!(first.upgrade().is_none());
        let before = next.capture_span(0..1).unwrap();
        next.clear();
        next.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        assert!(next.resolve_span(before).is_none());
    }

    #[test]
    fn dense_mouse_identity_resolution_does_not_accept_retired_gaps() {
        let mut old = MouseListenerStore::default();
        for _ in 0..PAGE_SIZE * 3 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        assert!(old.dense_sealed_start().is_some());
        let deleted = old.capture_span(60..61).unwrap();
        let retained = old.capture_span(70..80).unwrap();
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..60);
        next.share_boundary(&old, 61..old.len());
        assert!(!next.unordered);
        assert!(next.dense_sealed_start().is_none());
        assert!(next.resolve_span(deleted).is_none());
        assert_eq!(next.resolve_span(retained), Some(69..79));
    }

    #[test]
    fn mouse_empty_boundary_keeps_affinity_and_reanchors_after_insertion() {
        let mut old = MouseListenerStore::default();
        for _ in 0..8 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        let anchor = old.capture_span(3..3).unwrap();
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..3);
        next.share_boundary_replacement(&old, 0..2);
        next.share_boundary(&old, 3..8);
        assert_eq!(next.resolve_span(anchor), Some(3..3));
        let after = next.capture_span(5..5).unwrap();
        assert_ne!(anchor, after);
        assert_eq!(next.resolve_span(after), Some(5..5));
    }

    #[test]
    fn structural_mouse_adoption_preserves_short_complete_pages() {
        let mut old = MouseListenerStore::default();
        for _ in 0..3 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        let original = Rc::clone(&old.pages[0].items);
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..3);
        next.freeze();
        assert_eq!(next.len(), 3);
        assert!(Rc::ptr_eq(&next.pages[0].items, &original));
    }

    #[test]
    fn mouse_boundary_shares_full_pages_and_releases_partial_retirements() {
        let mut old = MouseListenerStore::default();
        for _ in 0..PAGE_SIZE * 3 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        let middle = Rc::clone(&old.pages[1].items);
        let first = Rc::downgrade(&old.pages[0].items);
        let mut next = MouseListenerStore::default();
        next.share(&old, 1..PAGE_SIZE * 3);
        next.freeze();
        assert_eq!(next.len(), PAGE_SIZE * 3 - 1);
        assert!(next.pages.iter().any(|page| Rc::ptr_eq(&page.items, &middle)));
        assert_eq!(next.iter().rev().count(), next.len());
        assert_eq!(next.range(0..1).count(), 1);
        drop(old);
        assert!(first.upgrade().is_none(), "partial page must not pin retired callback handles");
    }
}
