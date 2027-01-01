//! Native occurrence identities and their physical payload directory.
//! No independent position index. Stable subtrees retain their original
//! pages while a candidate changes only the edited runs.
use super::NativeDirectoryNode;
use smallvec::SmallVec;
use std::{num::NonZeroU64, ops::Range, rc::Rc, sync::atomic::{AtomicU64, Ordering}};

const LEAF_LIMIT: usize = 16;
// Reserve identity blocks once per writer, not atomics per occurrence.
// Globally disjoint runs make the compact 64-bit ID independent of
// window, page, frame and physical payload aliasing. No fixed 32-bit
// frame-instance counter limits a long-running process.
const ID_BLOCK: usize = 64 * 1024;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OccurrenceId(NonZeroU64);

impl OccurrenceId {
    pub(crate) fn advance(self, len: usize) -> Self {
        Self(NonZeroU64::new(self.0.get().checked_add(u64::try_from(len).expect("native occurrence length"))
            .expect("native occurrence offset exhausted")).unwrap())
    }

    pub(crate) fn local(self, id: Self, len: usize) -> Option<usize> {
        usize::try_from(id.0.get().checked_sub(self.0.get())?).ok()
            .filter(|&offset| offset < len)
    }
}

#[derive(Default)]
pub(crate) struct OccurrenceWriter {
    next: Option<OccurrenceId>,
    remaining: usize,
}

impl OccurrenceWriter {
    pub(crate) fn can_append(&self, id: OccurrenceId, len: usize) -> bool {
        self.next == Some(id) && self.remaining >= len
    }

    pub(crate) fn reserve(&mut self, len: usize) -> OccurrenceId {
        debug_assert!(len != 0);
        if self.remaining < len {
            let count = ID_BLOCK.max(len);
            let start = NEXT_ID.try_update(Ordering::Relaxed, Ordering::Relaxed,
                |value| value.checked_add(u64::try_from(count).ok()?))
                .expect("native occurrence identity exhausted");
            self.next = Some(OccurrenceId(NonZeroU64::new(start).unwrap()));
            self.remaining = count;
        }
        let first = self.next.expect("native occurrence writer");
        self.next = Some(first.advance(len));
        self.remaining -= len;
        first
    }

    pub(crate) fn clear(&mut self) {
        self.next = None;
        self.remaining = 0;
    }
}

/// Endpoints and length are a boundary descriptor. A native splice plan
/// must additionally certify that its interior and empty affinity survive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OccurrenceSpan {
    NonEmpty { first: OccurrenceId, last: OccurrenceId, len: usize },
    EmptyAfter(Option<OccurrenceId>),
}

impl OccurrenceSpan {
    pub(crate) fn capture(len: usize, range: Range<usize>,
        at: impl Fn(usize) -> Option<OccurrenceId>) -> Option<Self> {
        if range.start > range.end || range.end > len { return None; }
        if range.is_empty() {
            return Some(Self::EmptyAfter(match range.start.checked_sub(1) {
                Some(index) => Some(at(index)?),
                None => None,
            }));
        }
        Some(Self::NonEmpty { first: at(range.start)?, last: at(range.end - 1)?, len: range.len() })
    }

    pub(crate) fn resolve(self, position: impl Fn(OccurrenceId) -> Option<usize>) -> Option<Range<usize>> {
        match self {
            Self::NonEmpty { first, last, len } => {
                let start = position(first)?;
                let end = position(last)?.checked_add(1)?;
                (end.checked_sub(start)? == len).then_some(start..end)
            }
            Self::EmptyAfter(previous) => {
                let index = match previous { Some(id) => position(id)?.checked_add(1)?, None => 0 };
                Some(index..index)
            }
        }
    }
}

pub(crate) trait OccurrencePage: Clone {
    fn len(&self) -> usize;
    fn first(&self) -> OccurrenceId;
    fn slice(&self, range: Range<usize>) -> Self;
}

type Tree<P> = Rc<Node<P>>;

#[derive(Clone)]
struct Node<P> {
    weight: usize,
    pages: usize,
    capacity: usize,
    height: u8,
    min: OccurrenceId,
    max: OccurrenceId,
    dense: bool,
    kind: Kind<P>,
}

#[derive(Clone)]
enum Kind<P> {
    Leaf(Vec<P>),
    Branch(Tree<P>, Tree<P>),
}

impl<P: OccurrencePage> Node<P> {
    fn leaf(items: Vec<P>) -> Tree<P> {
        debug_assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
        Rc::new(Self {
            weight: items.iter().map(P::len).sum(),
            pages: items.len(),
            capacity: items.capacity(),
            height: 1,
            min: items.iter().map(P::first).min().unwrap(),
            max: items.iter().map(|item| item.first().advance(item.len()-1)).max().unwrap(),
            dense: items.windows(2).all(|pair| pair[0].first().advance(pair[0].len()) == pair[1].first()),
            kind: Kind::Leaf(items),
        })
    }

    fn branch(left: Tree<P>, right: Tree<P>) -> Tree<P> {
        Rc::new(Self {
            weight: left.weight + right.weight,
            pages: left.pages + right.pages,
            capacity: left.capacity + right.capacity,
            height: 1 + left.height.max(right.height),
            min: left.min.min(right.min),
            max: left.max.max(right.max),
            dense: left.dense && right.dense && left.max.advance(1) == right.min,
            kind: Kind::Branch(left, right),
        })
    }

    fn refresh(&mut self) {
        match &self.kind {
            Kind::Leaf(items) => {
                self.weight = items.iter().map(P::len).sum();
                self.pages = items.len();
                self.capacity = items.capacity();
                self.min = items.iter().map(P::first).min().unwrap();
                self.max = items.iter().map(|item| item.first().advance(item.len()-1)).max().unwrap();
                self.dense = items.windows(2).all(|pair| pair[0].first().advance(pair[0].len()) == pair[1].first());
            }
            Kind::Branch(left, right) => {
                self.weight = left.weight + right.weight;
                self.pages = left.pages + right.pages;
                self.capacity = left.capacity + right.capacity;
                self.min = left.min.min(right.min);
                self.max = left.max.max(right.max);
                self.dense = left.dense && right.dense && left.max.advance(1) == right.min;
            }
        }
    }

    // Appending a page cannot change an earlier ID, density break or bound.
    // Update the existing summary without scanning the entire bounded leaf.
    fn push_tail(node: &mut Tree<P>, item: P) {
        let node = Rc::make_mut(node);
        match &mut node.kind {
            Kind::Leaf(items) => {
                let first = item.first();
                let len = item.len();
                node.dense = node.dense && node.max.advance(1) == first;
                node.weight += len;
                node.pages += 1;
                node.min = node.min.min(first);
                node.max = node.max.max(first.advance(len - 1));
                items.push(item);
                node.capacity = items.capacity();
            }
            Kind::Branch(_, right) => {
                Self::push_tail(right, item);
                node.refresh();
            }
        }
    }

    fn extend_tail(node: &mut Tree<P>, edit: impl FnOnce(&mut P)) {
        let node = Rc::make_mut(node);
        match &mut node.kind {
            Kind::Leaf(items) => {
                let last = items.last_mut().unwrap();
                let first = last.first();
                let len = last.len();
                edit(last);
                if last.first() == first && last.len() >= len {
                    // Only the right endpoint of this page grew.
                    // Adjacency to the preceding page is unchanged.
                    node.weight += last.len() - len;
                    node.max = node.max.max(first.advance(last.len() - 1));
                } else {
                    // Preserve the existing generic edit API's behavior.
                    node.refresh();
                }
            }
            Kind::Branch(_, right) => {
                Self::extend_tail(right, edit);
                node.refresh();
            }
        }
    }

    // The caller changes only a page's payload, never its identity or length.
    fn payload_mut(node: &mut Tree<P>, mut index: usize) -> Option<(&mut P, usize)> {
        if index >= node.weight { return None; }
        match &mut Rc::make_mut(node).kind {
            Kind::Leaf(items) => {
                for item in items {
                    if index < item.len() { return Some((item, index)); }
                    index -= item.len();
                }
                None
            }
            Kind::Branch(left, right) => {
                if index < left.weight { Self::payload_mut(left, index) }
                else { Self::payload_mut(right, index - left.weight) }
            }
        }
    }

    fn identity_at(&self, index: usize) -> Option<OccurrenceId> {
        if index >= self.weight { return None; }
        if self.dense { return Some(self.min.advance(index)); }
        let (page, offset) = self.locate(index)?;
        Some(page.first().advance(offset))
    }

    fn resolve(&self, id: OccurrenceId, base: usize) -> Option<usize> {
        if id < self.min || id > self.max { return None; }
        if self.dense { return Some(base + self.min.local(id, self.weight)?); }
        match &self.kind {
            Kind::Leaf(items) => {
                let mut start = base;
                for item in items {
                    if let Some(offset) = item.first().local(id, item.len()) { return Some(start + offset); }
                    start += item.len();
                }
                None
            }
            Kind::Branch(left, right) => left.resolve(id, base)
                .or_else(|| right.resolve(id, base + left.weight)),
        }
    }

    /// Mutate whole existing pages without rejoining the directory.
    /// The caller certifies page-aligned endpoints and edits payload only.
    fn map_aligned(node: &mut Tree<P>, range: Range<usize>, edit: &mut impl FnMut(&mut P)) {
        if range.is_empty() { return; }
        match &mut Rc::make_mut(node).kind {
            Kind::Leaf(items) => {
                let mut start = 0;
                for page in items {
                    let end = start + page.len();
                    if start >= range.end { break; }
                    if end > range.start {
                        debug_assert!(range.start <= start && end <= range.end);
                        edit(page);
                    }
                    start = end;
                }
            }
            Kind::Branch(left, right) => {
                let len = left.weight;
                if range.start < len {
                    Self::map_aligned(left, range.start..range.end.min(len), edit);
                }
                if range.end > len {
                    Self::map_aligned(right, range.start.saturating_sub(len)..range.end - len, edit);
                }
            }
        }
    }

    fn drain_unique(node: Tree<P>, visit: &mut impl FnMut(P)) {
        let Ok(node) = Rc::try_unwrap(node) else { return; };
        match node.kind {
            Kind::Leaf(items) => items.into_iter().for_each(visit),
            Kind::Branch(left, right) => {
                Self::drain_unique(left, visit);
                Self::drain_unique(right, visit);
            }
        }
    }

    fn account(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting,
        kind: crate::diagnostics::frame_storage::Kind, visit: &mut impl FnMut(&P, &mut crate::diagnostics::frame_storage::Accounting)) {
        if !accounting.add_allocation((self as *const Self).cast(), std::mem::size_of::<Self>(), kind) { return; }
        match &self.kind {
            Kind::Leaf(items) => {
                accounting.add(items, kind);
                for item in items { visit(item, accounting); }
            }
            Kind::Branch(left, right) => {
                left.account(accounting, kind, visit);
                right.account(accounting, kind, visit);
            }
        }
    }
}

impl<P: OccurrencePage> NativeDirectoryNode for Node<P> {
    type Entry = P;
    type Owner = Tree<P>;
    fn weight(&self) -> usize { self.weight }
    fn height(&self) -> u8 { self.height }
    fn entries(&self) -> Option<&[P]> {
        match &self.kind { Kind::Leaf(items) => Some(items), Kind::Branch(..) => None }
    }
    fn children(&self) -> (&Tree<P>, &Tree<P>) {
        match &self.kind { Kind::Branch(left, right) => (left, right), Kind::Leaf(_) => unreachable!("branch") }
    }
    fn leaf(entries: Vec<P>) -> Tree<P> { Node::leaf(entries) }
    fn branch(left: Tree<P>, right: Tree<P>) -> Tree<P> { Node::branch(left, right) }
    fn entry_len(entry: &P) -> usize { entry.len() }
    fn entry_slice(entry: &P, range: Range<usize>) -> P { entry.slice(range) }
}

pub(crate) struct OccurrenceDirectory<P>(Option<Tree<P>>);

impl<P> Default for OccurrenceDirectory<P> {
    fn default() -> Self { Self(None) }
}

impl<P: OccurrencePage> OccurrenceDirectory<P> {
    pub(crate) fn weight(&self) -> usize { self.0.as_ref().map_or(0, |node| node.weight) }
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.0.as_ref().map_or(0, |node| node.pages) }
    pub(crate) fn capacity(&self) -> usize { self.0.as_ref().map_or(0, |node| node.capacity) }
    pub(crate) fn locate(&self, index: usize) -> Option<(&P, usize)> { self.0.as_ref()?.locate(index) }
    pub(crate) fn payload_mut(&mut self, index: usize) -> Option<(&mut P, usize)> { Node::payload_mut(self.0.as_mut()?, index) }
    pub(crate) fn identity_at(&self, index: usize) -> Option<OccurrenceId> { self.0.as_ref()?.identity_at(index) }
    pub(crate) fn resolve(&self, id: OccurrenceId) -> Option<usize> { self.0.as_ref()?.resolve(id, 0) }

    pub(crate) fn last(&self) -> Option<&P> {
        Some(self.locate(self.weight().checked_sub(1)?)?.0)
    }

    pub(crate) fn extend_last(&mut self, edit: impl FnOnce(&mut P)) {
        Node::extend_tail(self.0.as_mut().expect("tail"), edit);
    }

    pub(crate) fn pop_last(&mut self) -> Option<P> {
        let item = self.last()?.clone();
        self.truncate(self.weight() - item.len());
        Some(item)
    }

    pub(crate) fn push(&mut self, item: P) {
        if let Some(root) = self.0.as_mut() {
            if root.tail_count() < LEAF_LIMIT {
                Node::push_tail(root, item);
                return;
            }
        }
        self.0 = Node::concat(self.0.take(), Some(Node::leaf(vec![item])));
    }

    pub(crate) fn append_slice(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(range.end <= source.weight());
        let selected = source.0.as_ref().and_then(|root| Node::slice(root, range));
        self.0 = Node::concat(self.0.take(), selected);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.weight() { return; }
        self.0 = self.0.as_ref().and_then(|root| Node::slice(root, 0..len));
    }

    pub(crate) fn map_range(&mut self, range: Range<usize>, mut edit: impl FnMut(&mut P)) {
        if range.is_empty() { return; }
        assert!(range.start <= range.end && range.end <= self.weight());
        let aligned = self.locate(range.start).is_some_and(|(_, offset)| offset == 0)
            && (range.end == self.weight() || self.locate(range.end).is_some_and(|(_, offset)| offset == 0));
        if aligned {
            Node::map_aligned(self.0.as_mut().expect("nonempty native range"), range, &mut edit);
            return;
        }
        let root = self.0.take().expect("nonempty native range");
        let left = Node::slice(&root, 0..range.start);
        let right = Node::slice(&root, range.end..root.weight);
        let mut middle = Node::slice(&root, range);
        drop(root);
        if let Some(node) = &mut middle {
            let weight = node.weight;
            Node::map_aligned(node, 0..weight, &mut edit);
        }
        self.0 = Node::concat(Node::concat(left, middle), right);
    }

    pub(crate) fn clear(&mut self, mut recycle: impl FnMut(P)) {
        if let Some(root) = self.0.take() { Node::drain_unique(root, &mut recycle); }
    }

    pub(crate) fn account(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting,
        kind: crate::diagnostics::frame_storage::Kind, mut visit: impl FnMut(&P, &mut crate::diagnostics::frame_storage::Accounting)) {
        if let Some(root) = &self.0 { root.account(accounting, kind, &mut visit); }
    }

    pub(crate) fn range(&self, range: Range<usize>) -> impl DoubleEndedIterator<Item = (usize, &P)> + '_ {
        let range = range.start.min(self.weight())..range.end.min(self.weight());
        PageRange {
            front: Cursor::new(self.0.as_deref(), range.clone(), false),
            back: Cursor::new(self.0.as_deref(), range.clone(), true),
            lower: range.start, upper: range.end,
        }
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &P> {
        self.range(0..self.weight()).map(|(_, page)| page)
    }

    #[cfg(test)]
    pub(crate) fn root_address(&self) -> Option<*const ()> {
        self.0.as_ref().map(|root| Rc::as_ptr(root).cast())
    }

    #[cfg(test)]
    pub(crate) fn shared_root(&self, other: &Self) -> bool {
        match (&self.0, &other.0) { (Some(a), Some(b)) => Rc::ptr_eq(a,b), _ => false }
    }
}

#[cfg(test)]
impl<P: OccurrencePage> std::ops::Index<usize> for OccurrenceDirectory<P> {
    type Output = P;
    fn index(&self, index: usize) -> &P { self.iter().nth(index).expect("page index") }
}

struct Cursor<'a, P> {
    stack: SmallVec<[(&'a Node<P>, usize); 12]>,
    leaf: std::slice::Iter<'a, P>,
    position: usize,
    range: Range<usize>,
    reverse: bool,
}

impl<'a, P: OccurrencePage> Cursor<'a, P> {
    fn new(root: Option<&'a Node<P>>, range: Range<usize>, reverse: bool) -> Self {
        let mut stack = SmallVec::new();
        if !range.is_empty() && let Some(root) = root { stack.push((root, 0)); }
        Self { stack, leaf: [].iter(), position: 0, range, reverse }
    }
    fn next(&mut self) -> Option<(usize, &'a P)> {
        loop {
            let item = if self.reverse { self.leaf.next_back() } else { self.leaf.next() };
            if let Some(page) = item {
                let start = if self.reverse {
                    self.position -= page.len(); self.position
                } else {
                    let start = self.position; self.position += page.len(); start
                };
                if start < self.range.end && self.range.start < start + page.len() { return Some((start, page)); }
                continue;
            }
            let (node, start) = self.stack.pop()?;
            if start >= self.range.end || start + node.weight <= self.range.start { continue; }
            match &node.kind {
                Kind::Leaf(items) => {
                    self.leaf = items.iter();
                    self.position = if self.reverse { start + node.weight } else { start };
                }
                Kind::Branch(left, right) => {
                    if self.reverse {
                        self.stack.push((left, start)); self.stack.push((right, start + left.weight));
                    } else {
                        self.stack.push((right, start + left.weight)); self.stack.push((left, start));
                    }
                }
            }
        }
    }
}

struct PageRange<'a, P> {
    front: Cursor<'a, P>,
    back: Cursor<'a, P>,
    lower: usize,
    upper: usize,
}
impl<'a, P: OccurrencePage> Iterator for PageRange<'a, P> {
    type Item = (usize, &'a P);
    fn next(&mut self) -> Option<Self::Item> {
        if self.lower >= self.upper { return None; }
        let (start, page) = self.front.next()?;
        if start >= self.upper { self.lower = self.upper; return None; }
        self.lower = start + page.len();
        Some((start, page))
    }
}
impl<P: OccurrencePage> DoubleEndedIterator for PageRange<'_, P> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.lower >= self.upper { return None; }
        let (start, page) = self.back.next()?;
        if start + page.len() <= self.lower { self.upper = self.lower; return None; }
        self.upper = start;
        Some((start, page))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct TestPage {
        first: OccurrenceId,
        len: usize,
    }

    impl OccurrencePage for TestPage {
        fn len(&self) -> usize { self.len }
        fn first(&self) -> OccurrenceId { self.first }
        fn slice(&self, range: Range<usize>) -> Self {
            Self { first: self.first.advance(range.start), len: range.len() }
        }
    }

    #[test]
    fn tail_edits_preserve_summaries_after_shared_slices_and_reordered_ids() {
        let mut writer = OccurrenceWriter::default();
        let first = writer.reserve(1024);
        let mut source = OccurrenceDirectory::default();
        for index in 0..48 {
            source.push(TestPage { first: first.advance(index * 8), len: 8 });
        }
        let mut target = OccurrenceDirectory::default();
        target.append_slice(&source, 8..376);
        target.extend_last(|last| last.len += 5);
        assert_eq!(target.weight(), 373);
        assert_eq!(source.weight(), 384);
        assert_eq!(source.identity_at(375), Some(first.advance(375)));
        assert_eq!(target.identity_at(372), Some(first.advance(380)));
        assert_eq!(target.resolve(first.advance(380)), Some(372));

        // The generic edit may also move or shorten the last descriptor.
        // Such edits must rebuild the bounded leaf summary, not retain
        // an obsolete maximum or dense-identity proof.
        target.extend_last(|last| {
            last.first = first.advance(9);
            last.len = 2;
        });
        assert_eq!(target.weight(), 362);
        assert_eq!(target.resolve(first.advance(9)), Some(1));
        assert_eq!(target.resolve(first.advance(380)), None);

        target.push(TestPage { first: first.advance(900), len: 3 });
        assert_eq!(target.identity_at(362), Some(first.advance(900)));
        target.extend_last(|last| last.len += 4);
        assert_eq!(target.resolve(first.advance(906)), Some(368));
        assert_eq!(target.identity_at(369), None);
        assert_eq!(source.resolve(first.advance(900)), None);
    }

    #[test]
    fn occurrence_reservation_blocks_never_overlap_or_reuse_abandoned_ids() {
        let mut a = OccurrenceWriter::default();
        let mut b = OccurrenceWriter::default();
        let first = a.reserve(ID_BLOCK - 2);
        let other = b.reserve(5);
        assert!(a.can_append(first.advance(ID_BLOCK - 2), 2));
        assert!(!a.can_append(first.advance(ID_BLOCK - 2), 3));
        let next = a.reserve(3);
        assert!(first.local(other, ID_BLOCK - 2).is_none());
        assert!(other.local(next, 5).is_none());
        assert!(first.local(next, ID_BLOCK).is_none());
        a.clear();
        let later = a.reserve(1);
        assert_ne!(later, next);
        assert_ne!(later, first);
    }
}
