//! Immutable callback pages. Callbacks retain their existing interior
//! mutability; a page never needs to be copied for event dispatch.
use crate::{App, DispatchPhase, MouseMoveEvent, ScrollWheelEvent, Window, window::hitbox::{HitTest, MouseListener}};
use std::{any::TypeId, num::NonZeroU64, ops::Range, rc::Rc, sync::atomic::{AtomicU64, Ordering}};

mod directory;
use directory::Directory;

const PAGE_SIZE: usize = 64;
// A zero filter admits every page (including custom event types).
// Summaries live on the existing immutable page/directory, not a second index.
const MOVE: u8 = 1;
const CONTINUOUS_MOVE: u8 = 2;
const WHEEL: u8 = 4;
const BUBBLE_MOVE: u8 = 8;

/// Native target coverage for capture. The empty interval is min > max.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HoverCoverage {
    min: u64,
    max: u64,
    always: bool,
}

impl Default for HoverCoverage {
    fn default() -> Self { Self { min: u64::MAX, max: 0, always: false } }
}

impl HoverCoverage {
    fn merge(self, other: Self) -> Self {
        Self { min: self.min.min(other.min), max: self.max.max(other.max),
            always: self.always || other.always }
    }

    #[inline]
    fn may_visit(self, hit_test: &HitTest) -> bool {
        self.always || (self.min <= self.max
            && hit_test.ids.iter().take(hit_test.hover_hitbox_count)
                .any(|id| self.min <= id.0 && id.0 <= self.max))
    }
}

fn summarize(listeners: &[MouseListener]) -> (u8, HoverCoverage) {
    let move_type = TypeId::of::<MouseMoveEvent>();
    let wheel_type = TypeId::of::<ScrollWheelEvent>();
    let mut mask = 0;
    let mut hover = HoverCoverage::default();
    for listener in listeners {
        if listener.handles(move_type, false) {
            mask |= MOVE;
            if let Some(target) = listener.inactive_hover_target() {
                hover.min = hover.min.min(target.0);
                hover.max = hover.max.max(target.0);
            } else {
                hover.always = true;
            }
            if listener.accepts_phase(DispatchPhase::Bubble) { mask |= BUBBLE_MOVE; }
            if listener.handles(move_type, true) { mask |= CONTINUOUS_MOVE; }
        } else if listener.handles(wheel_type, false) {
            mask |= WHEEL;
        }
    }
    (mask, hover)
}

#[inline]
fn event_filter(event: TypeId, unchanged: bool, phase: DispatchPhase) -> u8 {
    if event == TypeId::of::<MouseMoveEvent>() {
        if unchanged { CONTINUOUS_MOVE } else if phase == DispatchPhase::Bubble { BUBBLE_MOVE } else { MOVE }
    } else if event == TypeId::of::<ScrollWheelEvent>() {
        WHEEL
    } else {
        0
    }
}
static NEXT_MOUSE_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Logical callback occurrence, not the address of a shared closure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::window) struct MouseIdentity {
    instance: NonZeroU64,
    offset: usize,
}

impl MouseIdentity {
    pub(in crate::window) fn advance(self, len: usize) -> Self {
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

#[derive(Clone)]
struct Page {
    items: Rc<Vec<MouseListener>>,
    identity: MouseIdentity,
    events: u8,
    hover: HoverCoverage,
}

impl Page {
    fn len(&self) -> usize { self.items.len() }

    fn slice(&self, range: Range<usize>) -> Self {
        debug_assert!(!range.is_empty() && range.end <= self.len());
        if range.start == 0 && range.end == self.len() { return self.clone(); }
        let items = Rc::new(self.items[range.clone()].to_vec());
        let (events, hover) = summarize(&items);
        Self { items, identity: self.identity.advance(range.start), events, hover }
    }

    fn listeners(&self, start: usize, range: Range<usize>) -> &[MouseListener] {
        &self.items[range.start.saturating_sub(start)..(range.end - start).min(self.len())]
    }
}

/// Identity of a replayed run. A repeated or out-of-order source run
/// cannot claim the same logical callbacks a second time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum ReplayMouseIdentity {
    Retained,
    Fresh(MouseIdentity),
}

#[derive(Default)]
pub(crate) struct MouseListenerStore {
    pages: Directory,
    pending: Vec<MouseListener>,
    next_identity: Option<MouseIdentity>,
    // Ordered retained ranges from the single committed source frame.
    // A fresh replay never extends this frontier.
    replay_frontier: usize,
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
            let instance = NEXT_MOUSE_INSTANCE.try_update(Ordering::Relaxed, Ordering::Relaxed,
                |value| value.checked_add(1)).expect("mouse instance exhausted");
            MouseIdentity { instance: NonZeroU64::new(instance).expect("nonzero mouse instance"), offset: 0 }
        });
        self.next_identity = Some(first.advance(len));
        first
    }

    /// Watchers register immediately before the callback is pushed. All
    /// watches for that callback share its next native occurrence.
    pub(in crate::window) fn next_occurrence(&mut self) -> MouseIdentity {
        self.allocate(0)
    }

    fn pending_identity(&self) -> Option<MouseIdentity> {
        if self.pending.is_empty() { return None; }
        let next = self.next_identity?;
        Some(MouseIdentity { offset: next.offset.checked_sub(self.pending.len())?, ..next })
    }

    #[cfg(test)]
    fn dense_sealed_start(&self) -> Option<MouseIdentity> { self.pages.dense_start() }

    pub(in crate::window) fn identity_at(&self, index: usize) -> Option<MouseIdentity> {
        if index >= self.len { return None; }
        let pending_start = self.len - self.pending.len();
        if index >= pending_start {
            return Some(self.pending_identity()?.advance(index - pending_start));
        }
        self.pages.identity_at(index)
    }

    pub(in crate::window) fn resolve_identity(&self, id: MouseIdentity) -> Option<usize> {
        if let Some(first) = self.pending_identity()
            && first.instance == id.instance
            && let Some(offset) = id.offset.checked_sub(first.offset)
            && offset < self.pending.len()
        {
            return Some(self.len - self.pending.len() + offset);
        }
        self.pages.resolve(id)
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

    fn append_page(&mut self, items: Rc<Vec<MouseListener>>, identity: MouseIdentity, events: u8, hover: HoverCoverage) {
        debug_assert!(!items.is_empty() && self.pending.is_empty());
        self.len += items.len();
        self.pages.push(Page { items, identity, events, hover });
    }

    #[allow(dead_code)] // Full-order diagnostic and differential-test oracle.
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &MouseListener> + '_ {
        self.pages.range(0..self.pages.len()).flat_map(|(_, page)| page.items.iter()).chain(self.pending.iter())
    }

    /// Traverse only relevant native pages, preserving capture/bubble order.
    /// The exact listener predicate remains authoritative within admitted pages.
    pub(in crate::window) fn matching(
        &self, event: TypeId, unchanged: bool, phase: DispatchPhase,
    ) -> impl DoubleEndedIterator<Item = &MouseListener> + '_ {
        let filter = event_filter(event, unchanged, phase);
        self.pages.range_matching(0..self.pages.len(), filter)
            .flat_map(|(_, page)| page.items.iter())
            .chain(self.pending.iter())
            .filter(move |listener| listener.handles(event, unchanged) && listener.accepts_phase(phase))
    }

    /// Use the live hit test at every directory step. A preceding dynamic
    /// callback may change it, so never prune against an event-wide snapshot.
    pub(in crate::window) fn visit_move_capture(
        &self, window: &mut Window, cx: &mut App,
        mut visit: impl FnMut(&MouseListener, &mut Window, &mut App) -> bool,
    ) {
        let event_type = TypeId::of::<MouseMoveEvent>();
        let mut cursor = self.pages.move_capture_cursor();
        while let Some((_, page)) = cursor.next_hover(&window.mouse_hit_test) {
            for listener in page.items.iter() {
                if listener.handles(event_type, false) && !visit(listener, window, cx) {
                    return;
                }
            }
        }
        for listener in &self.pending {
            if listener.handles(event_type, false) && !visit(listener, window, cx) {
                return;
            }
        }
    }

    pub(crate) fn range(&self, range: Range<usize>) -> impl Iterator<Item = &MouseListener> + '_ {
        assert!(self.contains(&range));
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)];
        self.pages.range(range.clone()).flat_map(move |(start, page)| page.listeners(start, range.clone())).chain(tail.iter())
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
        let (events, hover) = summarize(&items);
        self.len -= items.len();
        self.append_page(items, identity, events, hover);
    }

    pub(crate) fn share(&mut self, source: &Self, range: Range<usize>) {
        self.share_pages(source, range, false);
    }

    /// Normal Frame replay has one committed source. Retain identities
    /// only for an ordered disjoint subsequence; ambiguous or repeated
    /// ranges use the ordinary fresh occurrence allocation. This proof
    /// costs one checkpoint, not a per-callback identity set.
    pub(in crate::window) fn share_replay(
        &mut self, source: &Self, range: Range<usize>,
    ) -> ReplayMouseIdentity {
        assert!(source.contains(&range));
        if range.is_empty() { return ReplayMouseIdentity::Retained; }
        if range.start >= self.replay_frontier {
            self.replay_frontier = range.end;
            self.share_boundary(source, range);
            ReplayMouseIdentity::Retained
        } else {
            let first = self.next_occurrence();
            self.share(source, range);
            ReplayMouseIdentity::Fresh(first)
        }
    }

    /// Structural adoption must keep even short, complete native pages.
    /// Only an actually cut page clones bounded surviving callback handles.
    pub(in crate::window) fn share_boundary(&mut self, source: &Self, range: Range<usize>) {
        assert!(source.contains(&range));
        if range.is_empty() { return; }
        self.freeze();
        let sealed_end = range.end.min(source.pages.len());
        if range.start < sealed_end {
            self.pages.append_slice(&source.pages, range.start..sealed_end);
            self.len += sealed_end - range.start;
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
        let (events, hover) = summarize(listeners);
        self.append_page(Rc::new(listeners.to_vec()), identity, events, hover);
    }

    /// Entering callbacks are new occurrences, even if their closure
    /// payload is shared with a retained source or repeated replacement.
    pub(in crate::window) fn share_boundary_replacement(&mut self, source: &Self, range: Range<usize>) {
        self.share_pages(source, range, true);
    }

    fn share_pages(&mut self, source: &Self, range: Range<usize>, preserve_complete: bool) {
        assert!(source.contains(&range));
        if range.is_empty() { return; }
        for (start, page) in source.pages.range(range.clone()) {
            if range.start <= start && range.end >= start + page.len()
                && (preserve_complete || page.len() >= PAGE_SIZE / 2)
            {
                self.freeze();
                let identity = self.allocate(page.items.len());
                self.append_page(Rc::clone(&page.items), identity, page.events, page.hover);
            } else {
                // Partial pages must not retain the retired callbacks in
                // the complement. Copy only the bounded survivor handles.
                for listener in page.listeners(start, range.clone()) { self.push(listener.clone()); }
            }
        }
        let pending_start = source.len - source.pending.len();
        for listener in &source.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)] {
            self.push(listener.clone());
        }
    }

    pub(crate) fn has_continuous_move(&self) -> bool {
        self.pages.has_events(CONTINUOUS_MOVE)
            || self.pending.iter().any(|listener| listener.handles(TypeId::of::<MouseMoveEvent>(), true))
    }

    pub(in crate::window) fn has_mouse_move(&self) -> bool {
        self.pages.has_events(MOVE)
            || self
                .pending
                .iter()
                .any(|listener| listener.handles(TypeId::of::<MouseMoveEvent>(), false))
    }

    pub(crate) fn clear(&mut self) {
        self.pages.clear();
        self.pending.clear();
        self.next_identity = None;
        self.replay_frontier = 0;
        self.len = 0;
    }

    pub(crate) fn capacity(&self) -> usize {
        // Match the previous diagnostic's listener-record units.
        self.pending.capacity() + self.pages.capacity()
    }

    pub(crate) fn shrink_to(&mut self, floor: usize) {
        // Sealed nodes own bounded immutable pages and no spare directory slots.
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
        let first = Rc::downgrade(&old.pages.range(0..old.len()).next().unwrap().1.items);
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
    fn ordered_mouse_replay_preserves_occurrences_but_duplicates_are_fresh() {
        let mut old = MouseListenerStore::default();
        for _ in 0..PAGE_SIZE * 5 + 7 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        let mut next = MouseListenerStore::default();
        let mut expected = Vec::new();
        for (range, retain) in [(1..65, true), (100..150, true), (45..110, false),
            (65..75, false), (150..320, true), (320..327, true), (0..0, true)]
        {
            // Fresh app callbacks interleaved with retained/replayed ones.
            let fresh = next.next_occurrence();
            next.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
            expected.push(fresh);
            let identity = next.share_replay(&old, range.clone());
            assert_eq!(matches!(identity, ReplayMouseIdentity::Retained), retain);
            match identity {
                ReplayMouseIdentity::Retained => expected.extend(range.map(|i| old.identity_at(i).unwrap())),
                ReplayMouseIdentity::Fresh(first) => {
                    for (offset, i) in range.enumerate() {
                        let id = first.advance(offset);
                        assert_ne!(old.identity_at(i), Some(id));
                        expected.push(id);
                    }
                }
            }
        }
        next.freeze();
        next.pages.validate();
        assert_eq!(next.len(), expected.len());
        let unique = expected.iter().copied().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), expected.len());
        for (rank, id) in expected.into_iter().enumerate() {
            assert_eq!(next.identity_at(rank), Some(id));
            assert_eq!(next.resolve_identity(id), Some(rank));
        }
        next.clear();
        assert_eq!(next.share_replay(&old, 0..1), ReplayMouseIdentity::Retained);
        assert_eq!(next.identity_at(0), old.identity_at(0));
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
        let original = Rc::clone(&old.pages.range(0..old.len()).next().unwrap().1.items);
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..3);
        next.freeze();
        assert_eq!(next.len(), 3);
        assert!(Rc::ptr_eq(&next.pages.range(0..next.len()).next().unwrap().1.items, &original));
    }

    #[test]
    fn mouse_boundary_shares_full_pages_and_releases_partial_retirements() {
        let mut old = MouseListenerStore::default();
        for _ in 0..PAGE_SIZE * 3 {
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        let middle = Rc::clone(&old.pages.range(0..old.len()).nth(1).unwrap().1.items);
        let first = Rc::downgrade(&old.pages.range(0..old.len()).next().unwrap().1.items);
        let mut next = MouseListenerStore::default();
        next.share(&old, 1..PAGE_SIZE * 3);
        next.freeze();
        assert_eq!(next.len(), PAGE_SIZE * 3 - 1);
        assert!(next.pages.range(0..next.len()).any(|(_, page)| Rc::ptr_eq(&page.items, &middle)));
        assert_eq!(next.iter().rev().count(), next.len());
        assert_eq!(next.range(0..1).count(), 1);
        drop(old);
        assert!(first.upgrade().is_none(), "partial page must not pin retired callback handles");
    }

    #[test]
    fn persistent_mouse_directory_shares_stable_subtrees_and_releases_closures() {
        let mut old = MouseListenerStore::default();
        let mut retired = None;
        for index in 0..PAGE_SIZE * 128 {
            let owner = Rc::new(index);
            if index == PAGE_SIZE + 1 { retired = Some(Rc::downgrade(&owner)); }
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(move |_, _, _, _| {
                let _ = &owner;
            })));
        }
        old.freeze();
        let cut = PAGE_SIZE + 1;
        let retained = old.capture_span(cut + 1..cut + 2).unwrap();
        let deleted = old.capture_span(cut..cut + 1).unwrap();
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..cut);
        next.share_boundary_replacement(&old, 0..3);
        next.share_boundary(&old, cut + 1..old.len());
        next.freeze();
        old.pages.validate();
        next.pages.validate();
        assert!(next.pages.shared_nodes(&old.pages) >= 4);
        assert_eq!(next.resolve_span(retained), Some(cut + 3..cut + 4));
        assert!(next.resolve_span(deleted).is_none());
        assert_eq!(next.len(), old.len() + 2);
        let expected = next.iter().map(|item| item as *const _).collect::<Vec<_>>();
        let mut iter = next.iter();
        let (mut a, mut b) = (0, expected.len());
        while a < b {
            assert_eq!(iter.next().map(|item| item as *const _), Some(expected[a]));
            a += 1;
            if a < b {
                b -= 1;
                assert_eq!(iter.next_back().map(|item| item as *const _), Some(expected[b]));
            }
        }
        assert!(iter.next().is_none() && iter.next_back().is_none());
        drop(iter);
        for index in 0..next.len() {
            assert_eq!(next.resolve_identity(next.identity_at(index).unwrap()), Some(index));
        }
        for range in [0..0, cut..cut, cut - 1..cut + 5, next.len() - 1..next.len()] {
            assert_eq!(next.range(range.clone()).map(|item| item as *const _).collect::<Vec<_>>(),
                expected[range].to_vec());
        }
        drop(old);
        assert!(retired.unwrap().upgrade().is_none());
    }

    #[test]
    fn filtered_dispatch_matches_full_order_after_page_adoption() {
        let mut old = MouseListenerStore::default();
        for page in 0..40 {
            for _ in 0..PAGE_SIZE {
                let listener = match page % 6 {
                    0 => MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})),
                    1 => MouseListener::new::<ScrollWheelEvent>(Box::new(|_, _, _, _| {})),
                    2 => MouseListener::new::<MouseMoveEvent>(Box::new(|_, _, _, _| {})),
                    3 => MouseListener::new_hit_test_transition::<MouseMoveEvent>(Box::new(|_, _, _, _| {})),
                    4 => MouseListener::new_hover_style(
                        crate::HitboxId::for_test(1), false, None, crate::Bounds::default(), true,
                    ),
                    _ => MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})),
                };
                old.push(listener);
            }
        }
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 13..PAGE_SIZE * 18 + 5);
        next.share_boundary_replacement(&old, PAGE_SIZE * 30..old.len() - 3);
        next.push(MouseListener::new::<ScrollWheelEvent>(Box::new(|_, _, _, _| {})));
        for store in [&old, &next] {
            for event in [TypeId::of::<MouseMoveEvent>(), TypeId::of::<ScrollWheelEvent>(), TypeId::of::<MouseDownEvent>()] {
                for unchanged in [false, true] {
                    for phase in [DispatchPhase::Capture, DispatchPhase::Bubble] {
                        let expected: Vec<_> = store.iter().filter(|listener|
                            listener.handles(event, unchanged) && listener.accepts_phase(phase))
                            .map(std::ptr::from_ref).collect();
                        let actual: Vec<_> = store.matching(event, unchanged, phase).map(std::ptr::from_ref).collect();
                        assert_eq!(actual, expected);
                        let reverse: Vec<_> = store.matching(event, unchanged, phase).rev().map(std::ptr::from_ref).collect();
                        assert_eq!(reverse, expected.into_iter().rev().collect::<Vec<_>>());
                    }
                }
            }
            store.pages.validate();
        }
    }

    #[test]
    fn native_hover_coverage_prunes_unpainted_targets_but_keeps_leaves_and_dynamic_moves() {
        let mut store = MouseListenerStore::default();
        for page in 0..40 {
            for local in 0..PAGE_SIZE {
                let id = crate::HitboxId::for_test((page * PAGE_SIZE + local) as u64);
                let listener = if page == 25 && local == 0 {
                    MouseListener::new::<MouseMoveEvent>(Box::new(|_, _, _, _| {}))
                } else {
                    MouseListener::new_hover_style(
                        id, page == 30 && local == 0, None, crate::Bounds::default(), true,
                    )
                };
                store.push(listener);
            }
        }
        let mut next = MouseListenerStore::default();
        next.share_boundary(&store, 1..store.len() - 2);
        next.freeze();
        next.pages.validate();
        let mut hit = HitTest::default();
        hit.ids.push(crate::HitboxId::for_test((PAGE_SIZE * 3 + 7) as u64));
        hit.hover_hitbox_count = 1;
        // A scroll-only hit must not activate a native hover target.
        hit.ids.push(crate::HitboxId::for_test((PAGE_SIZE * 17 + 4) as u64));
        let mut cursor = next.pages.move_capture_cursor();
        let mut pages = Vec::new();
        while let Some((_, page)) = cursor.next_hover(&hit) {
            pages.push(page);
        }
        assert_eq!(pages.len(), 3);
        assert!(pages.iter().all(|page| page.hover.may_visit(&hit)));
        assert!(pages.iter().any(|page| page.hover.always));
        // Re-sample after the first admitted page: later callbacks may change
        // the live hit-test set during capture.
        let mut cursor = next.pages.move_capture_cursor();
        assert!(cursor.next_hover(&hit).is_some());
        hit.ids[0] = crate::HitboxId::for_test((PAGE_SIZE * 20 + 1) as u64);
        let (_, page) = cursor.next_hover(&hit).unwrap();
        assert!(!page.hover.always);
        assert!(page.hover.may_visit(&hit));
    }

    #[test]
    fn mouse_directory_preserves_continuous_move_summary_across_cut() {
        let mut old = MouseListenerStore::default();
        old.push(MouseListener::new::<MouseMoveEvent>(Box::new(|_, _, _, _| {})));
        for _ in 1..PAGE_SIZE {
            old.push(MouseListener::new_hit_test_transition::<MouseMoveEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        assert!(old.has_continuous_move());
        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 1..PAGE_SIZE);
        assert!(!next.has_continuous_move());
        assert_eq!(next.capacity(), next.pages.capacity());
        next.pages.validate();
        next.share_boundary(&old, 0..1);
        assert!(next.has_continuous_move());
        next.clear();
        assert!(!next.has_continuous_move());
    }
}
