//! Persistent UI-thread callback directory. Relative subtree weights
//! replace absolute page ends; a cut owns only its surviving callbacks.
use super::{CONTINUOUS_MOVE, MOVE, HitTest, HoverCoverage, MouseIdentity, Page};
use super::super::native_directory::NativeDirectoryNode;
use smallvec::SmallVec;
use std::{ops::Range, rc::Rc};

const LEAF_LIMIT: usize = 16;
type Tree = Rc<Node>;

#[derive(Clone)]
struct Node {
    len: usize,
    capacity: usize,
    events: u8,
    hover: HoverCoverage,
    height: u8,
    // All logical identities are consecutive and in stream order.
    dense: bool,
    min: MouseIdentity,
    max: MouseIdentity,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Leaf(Vec<Page>),
    Branch(Tree, Tree),
}

impl Node {
    fn leaf(items: Vec<Page>) -> Tree {
        debug_assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
        let len = items.iter().map(|item| item.len()).sum();
        let capacity = items.iter().map(|item| item.items.capacity()).sum();
        let events = items.iter().fold(0, |mask, item| mask | item.events);
        let hover = items.iter().fold(HoverCoverage::default(), |coverage, item| coverage.merge(item.hover));
        let min = items.iter().map(|item| item.identity).min().unwrap();
        let max = items.iter().map(|item| item.identity.advance(item.len() - 1)).max().unwrap();
        let dense = items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len()) == pair[1].identity);
        Rc::new(Self { len, capacity, events, hover, height: 1, dense, min, max, kind: Kind::Leaf(items) })
    }

    fn branch(left: Tree, right: Tree) -> Tree {
        Rc::new(Self {
            len: left.len + right.len, capacity: left.capacity + right.capacity,
            events: left.events | right.events,
            hover: left.hover.merge(right.hover),
            height: 1 + left.height.max(right.height),
            dense: left.dense && right.dense && left.max.advance(1) == right.min,
            min: left.min.min(right.min), max: left.max.max(right.max),
            kind: Kind::Branch(left, right),
        })
    }

    fn children(&self) -> (&Tree, &Tree) {
        match &self.kind {
            Kind::Branch(left, right) => (left, right),
            Kind::Leaf(_) => unreachable!("branch required"),
        }
    }

    fn refresh(&mut self) {
        match &self.kind {
            Kind::Leaf(items) => {
                self.len = items.iter().map(|item| item.len()).sum();
                self.capacity = items.iter().map(|item| item.items.capacity()).sum();
                self.events = items.iter().fold(0, |mask, item| mask | item.events);
                self.hover = items.iter().fold(HoverCoverage::default(), |coverage, item| coverage.merge(item.hover));
                self.dense = items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len()) == pair[1].identity);
                self.min = items.iter().map(|item| item.identity).min().unwrap();
                self.max = items.iter().map(|item| item.identity.advance(item.len() - 1)).max().unwrap();
            }
            Kind::Branch(left, right) => {
                self.len = left.len + right.len;
                self.capacity = left.capacity + right.capacity;
                self.events = left.events | right.events;
                self.hover = left.hover.merge(right.hover);
                self.dense = left.dense && right.dense && left.max.advance(1) == right.min;
                self.min = left.min.min(right.min);
                self.max = left.max.max(right.max);
            }
        }
    }

    fn edit_tail(node: &mut Tree, item: Page) {
        let node = Rc::make_mut(node);
        match &mut node.kind {
            Kind::Leaf(items) => {
                items.push(item);
            }
            Kind::Branch(_, right) => Self::edit_tail(right, item),
        }
        node.refresh();
    }

    fn identity_at(&self, index: usize) -> Option<MouseIdentity> {
        if index >= self.len { return None; }
        if self.dense { return Some(self.min.advance(index)); }
        match &self.kind {
            Kind::Leaf(_) => {
                let (item, local) = self.locate(index)?;
                Some(item.identity.advance(local))
            }
            Kind::Branch(left, right) => {
                if index < left.len { left.identity_at(index) } else { right.identity_at(index - left.len) }
            }
        }
    }

    fn resolve(&self, id: MouseIdentity, base: usize) -> Option<usize> {
        if id < self.min || id > self.max { return None; }
        if self.dense {
            debug_assert_eq!(id.instance, self.min.instance);
            return Some(base + (id.offset - self.min.offset));
        }
        match &self.kind {
            Kind::Leaf(items) => {
                let mut pos = base;
                for item in items {
                    if item.identity.instance == id.instance
                        && let Some(local) = id.offset.checked_sub(item.identity.offset)
                        && local < item.len()
                    { return Some(pos + local); }
                    pos += item.len();
                }
                None
            }
            Kind::Branch(left, right) => left.resolve(id, base)
                .or_else(|| right.resolve(id, base + left.len)),
        }
    }

}

impl NativeDirectoryNode for Node {
    type Owner = Tree;
    type Entry = Page;
    fn weight(&self) -> usize { self.len }
    fn height(&self) -> u8 { self.height }
    fn entries(&self) -> Option<&[Self::Entry]> {
        match &self.kind {
            Kind::Leaf(items) => Some(items),
            Kind::Branch(..) => None,
        }
    }
    fn children(&self) -> (&Tree, &Tree) { Node::children(self) }
    fn leaf(entries: Vec<Self::Entry>) -> Tree { Node::leaf(entries) }
    fn branch(left: Tree, right: Tree) -> Tree { Node::branch(left, right) }
    fn entry_len(entry: &Self::Entry) -> usize { entry.len() }
    fn entry_slice(entry: &Self::Entry, range: Range<usize>) -> Self::Entry { entry.slice(range) }
}

#[derive(Default)]
pub(super) struct Directory(Option<Tree>);

impl Directory {
    pub(super) fn len(&self) -> usize { self.0.as_ref().map_or(0, |node| node.len) }
    pub(super) fn capacity(&self) -> usize { self.0.as_ref().map_or(0, |node| node.capacity) }
    pub(super) fn has_continuous_move(&self) -> bool { self.0.as_ref().is_some_and(|node| node.events & CONTINUOUS_MOVE != 0) }
    #[cfg(test)]
    pub(super) fn dense_start(&self) -> Option<MouseIdentity> { self.0.as_ref().filter(|node| node.dense).map(|node| node.min) }
    pub(super) fn resolve(&self, id: MouseIdentity) -> Option<usize> { self.0.as_ref()?.resolve(id, 0) }
    pub(super) fn identity_at(&self, index: usize) -> Option<MouseIdentity> { self.0.as_ref()?.identity_at(index) }

    pub(super) fn push(&mut self, item: Page) {
        if let Some(root) = self.0.as_mut() {
            if root.tail_count() < LEAF_LIMIT {
                Node::edit_tail(root, item);
                return;
            }
        }
        self.0 = Node::concat(self.0.take(), Some(Node::leaf(vec![item])));
    }

    pub(super) fn append_slice(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(range.end <= source.len());
        let selected = source.0.as_ref().and_then(|root| Node::slice(root, range));
        self.0 = Node::concat(self.0.take(), selected);
    }

    pub(super) fn clear(&mut self) { self.0 = None; }

    /// Traverse intersecting pages in either direction without resolving
    /// every callback through the tree. Each page is yielded at most once.
    pub(super) fn range(&self, range: Range<usize>) -> impl DoubleEndedIterator<Item = (usize, &Page)> + '_ {
        self.range_matching(range, 0)
    }

    pub(super) fn range_matching(&self, range: Range<usize>, events: u8) -> impl DoubleEndedIterator<Item = (usize, &Page)> + '_ {
        let range = range.start.min(self.len())..range.end.min(self.len());
        PageRange {
            front: Cursor::new(self.0.as_deref(), range.clone(), false, events),
            back: Cursor::new(self.0.as_deref(), range.clone(), true, events),
            lower: range.start,
            upper: range.end,
        }
    }

    pub(super) fn move_capture_cursor(&self) -> Cursor<'_> {
        Cursor::new(self.0.as_deref(), 0..self.len(), false, MOVE)
    }

    #[cfg(test)]
    pub(super) fn shared_nodes(&self, other: &Self) -> usize {
        use std::collections::HashSet;
        fn collect(node: &Tree, set: &mut HashSet<*const Node>) {
            if set.insert(Rc::as_ptr(node)) && let Kind::Branch(a, b) = &node.kind {
                collect(a, set); collect(b, set);
            }
        }
        let (mut a, mut b) = (HashSet::new(), HashSet::new());
        if let Some(root) = &self.0 { collect(root, &mut a); }
        if let Some(root) = &other.0 { collect(root, &mut b); }
        a.intersection(&b).count()
    }

    #[cfg(test)]
    pub(super) fn validate(&self) {
        fn check(node: &Node) {
            match &node.kind {
                Kind::Leaf(items) => {
                    assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
                    assert_eq!(node.height, 1);
                    assert_eq!(node.dense, items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len()) == pair[1].identity));
                    assert_eq!(node.len, items.iter().map(|item| item.len()).sum::<usize>());
                    assert_eq!(node.capacity, items.iter().map(|item| item.items.capacity()).sum::<usize>());
                    assert_eq!(node.events, items.iter().fold(0, |mask, item| mask | item.events));
                    assert_eq!(node.hover, items.iter().fold(HoverCoverage::default(), |coverage, item| coverage.merge(item.hover)));
                    assert_eq!(node.min, items.iter().map(|item| item.identity).min().unwrap());
                    assert_eq!(node.max, items.iter().map(|item| item.identity.advance(item.len() - 1)).max().unwrap());
                }
                Kind::Branch(a, b) => {
                    assert!(a.height.abs_diff(b.height) <= 1);
                    assert_eq!(node.height, 1 + a.height.max(b.height));
                    assert_eq!(node.dense, a.dense && b.dense && a.max.advance(1) == b.min);
                    assert_eq!(node.len, a.len + b.len);
                    assert_eq!(node.capacity, a.capacity + b.capacity);
                    assert_eq!(node.events, a.events | b.events);
                    assert_eq!(node.hover, a.hover.merge(b.hover));
                    assert_eq!(node.min, a.min.min(b.min));
                    assert_eq!(node.max, a.max.max(b.max));
                    check(a); check(b);
                }
            }
        }
        if let Some(root) = &self.0 { check(root); }
    }
}

pub(super) struct Cursor<'a> {
    stack: SmallVec<[(&'a Node, usize); 12]>,
    leaf: std::slice::Iter<'a, Page>,
    position: usize,
    range: Range<usize>,
    reverse: bool,
    events: u8,
}

impl<'a> Cursor<'a> {
    fn new(root: Option<&'a Node>, range: Range<usize>, reverse: bool, events: u8) -> Self {
        let mut stack = SmallVec::new();
        if !range.is_empty() && let Some(root) = root { stack.push((root, 0)); }
        Self { stack, leaf: [].iter(), position: 0, range, reverse, events }
    }

    fn next(&mut self) -> Option<(usize, &'a Page)> {
        self.next_inner(None)
    }

    pub(super) fn next_hover(&mut self, hit_test: &HitTest) -> Option<(usize, &'a Page)> {
        self.next_inner(Some(hit_test))
    }

    #[inline]
    fn next_inner(&mut self, hover: Option<&HitTest>) -> Option<(usize, &'a Page)> {
        loop {
            let item = if self.reverse { self.leaf.next_back() } else { self.leaf.next() };
            if let Some(page) = item {
                let start = if self.reverse {
                    self.position -= page.len();
                    self.position
                } else {
                    let start = self.position;
                    self.position += page.len();
                    start
                };
                if start < self.range.end && self.range.start < start + page.len()
                    && (self.events == 0 || page.events & self.events != 0)
                    && hover.is_none_or(|hit_test| page.hover.may_visit(hit_test)) {
                    return Some((start, page));
                }
                continue;
            }
            let (node, start) = self.stack.pop()?;
            if start >= self.range.end || start + node.len <= self.range.start
                || (self.events != 0 && node.events & self.events == 0)
                || hover.is_some_and(|hit_test| !node.hover.may_visit(hit_test)) { continue; }
            match &node.kind {
                Kind::Leaf(items) => {
                    self.leaf = items.iter();
                    self.position = if self.reverse { start + node.len } else { start };
                }
                Kind::Branch(left, right) => {
                    if self.reverse {
                        self.stack.push((left, start));
                        self.stack.push((right, start + left.len));
                    } else {
                        self.stack.push((right, start + left.len));
                        self.stack.push((left, start));
                    }
                }
            }
        }
    }
}

struct PageRange<'a> {
    front: Cursor<'a>,
    back: Cursor<'a>,
    lower: usize,
    upper: usize,
}

impl<'a> Iterator for PageRange<'a> {
    type Item = (usize, &'a Page);
    fn next(&mut self) -> Option<Self::Item> {
        if self.lower >= self.upper { return None; }
        let (start, page) = self.front.next()?;
        if start >= self.upper { self.lower = self.upper; return None; }
        self.lower = start + page.len();
        Some((start, page))
    }
}

impl DoubleEndedIterator for PageRange<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.lower >= self.upper { return None; }
        let (start, page) = self.back.next()?;
        if start + page.len() <= self.lower { self.upper = self.lower; return None; }
        self.upper = start;
        Some((start, page))
    }
}
