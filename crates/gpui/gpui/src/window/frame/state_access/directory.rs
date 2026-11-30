//! UI-thread persistent access directory. Leaf blocks describe bounded
//! physical key pages; branch weights are relative logical lengths.
use super::{AccessIdentity, Block, Key};
use smallvec::SmallVec;
use std::{ops::Range, rc::Rc};

const LEAF_LIMIT: usize = 16;
type Tree = Rc<Node>;

#[derive(Clone)]
struct Node {
    len: usize,
    slots: usize,
    height: u8,
    // All logical identities are consecutive and in stream order.
    dense: bool,
    min: AccessIdentity,
    max: AccessIdentity,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Leaf(Vec<Block>),
    Branch(Tree, Tree),
}

impl Node {
    fn leaf(items: Vec<Block>) -> Tree {
        debug_assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
        let len = items.iter().map(|item| item.len).sum();
        let min = items.iter().map(|item| item.identity).min().unwrap();
        let max = items.iter().map(|item| item.identity.advance(item.len - 1)).max().unwrap();
        let dense = items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len) == pair[1].identity);
        Rc::new(Self { len, slots: items.capacity(), height: 1, dense, min, max, kind: Kind::Leaf(items) })
    }

    fn branch(left: Tree, right: Tree) -> Tree {
        Rc::new(Self {
            len: left.len + right.len, slots: left.slots + right.slots + 1,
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

    fn balance(left: Tree, right: Tree) -> Tree {
        if left.height > right.height + 1 {
            let (a, b) = left.children();
            if a.height >= b.height {
                Self::branch(a.clone(), Self::branch(b.clone(), right))
            } else {
                let (b1, b2) = b.children();
                Self::branch(Self::branch(a.clone(), b1.clone()), Self::branch(b2.clone(), right))
            }
        } else if right.height > left.height + 1 {
            let (a, b) = right.children();
            if b.height >= a.height {
                Self::branch(Self::branch(left, a.clone()), b.clone())
            } else {
                let (a1, a2) = a.children();
                Self::branch(Self::branch(left, a1.clone()), Self::branch(a2.clone(), b.clone()))
            }
        } else {
            Self::branch(left, right)
        }
    }

    // Do not merge leaves during structural joins: even a short complete
    // leaf can be a shared, stable native directory allocation.
    fn join(left: Tree, right: Tree) -> Tree {
        if left.height > right.height + 1 {
            let (a, b) = left.children();
            Self::balance(a.clone(), Self::join(b.clone(), right))
        } else if right.height > left.height + 1 {
            let (a, b) = right.children();
            Self::balance(Self::join(left, a.clone()), b.clone())
        } else {
            Self::branch(left, right)
        }
    }

    fn concat(left: Option<Tree>, right: Option<Tree>) -> Option<Tree> {
        match (left, right) {
            (Some(left), Some(right)) => Some(Self::join(left, right)),
            (tree, None) | (None, tree) => tree,
        }
    }

    fn slice(node: &Tree, range: Range<usize>) -> Option<Tree> {
        if range.is_empty() { return None; }
        debug_assert!(range.start <= range.end && range.end <= node.len);
        if range.start == 0 && range.end == node.len { return Some(node.clone()); }
        match &node.kind {
            Kind::Leaf(items) => {
                let mut start = 0;
                let mut selected = Vec::new();
                for item in items {
                    let end = start + item.len;
                    let a = start.max(range.start);
                    let b = end.min(range.end);
                    if a < b { selected.push(item.slice(a - start..b - start)); }
                    if end >= range.end { break; }
                    start = end;
                }
                Some(Self::leaf(selected))
            }
            Kind::Branch(left, right) => {
                if range.end <= left.len {
                    Self::slice(left, range)
                } else if range.start >= left.len {
                    Self::slice(right, range.start - left.len..range.end - left.len)
                } else {
                    Self::concat(Self::slice(left, range.start..left.len),
                        Self::slice(right, 0..range.end - left.len))
                }
            }
        }
    }

    fn last(&self) -> &Block {
        match &self.kind {
            Kind::Leaf(items) => items.last().unwrap(),
            Kind::Branch(_, right) => right.last(),
        }
    }

    fn tail_count(&self) -> usize {
        match &self.kind {
            Kind::Leaf(items) => items.len(),
            Kind::Branch(_, right) => right.tail_count(),
        }
    }

    fn refresh(&mut self) {
        match &self.kind {
            Kind::Leaf(items) => {
                self.len = items.iter().map(|item| item.len).sum();
                self.slots = items.capacity();
                self.dense = items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len) == pair[1].identity);
                self.min = items.iter().map(|item| item.identity).min().unwrap();
                self.max = items.iter().map(|item| item.identity.advance(item.len - 1)).max().unwrap();
            }
            Kind::Branch(left, right) => {
                self.len = left.len + right.len;
                self.slots = left.slots + right.slots + 1;
                self.dense = left.dense && right.dense && left.max.advance(1) == right.min;
                self.min = left.min.min(right.min);
                self.max = left.max.max(right.max);
            }
        }
    }

    fn edit_tail(node: &mut Tree, item: Block, merge: bool) {
        let node = Rc::make_mut(node);
        match &mut node.kind {
            Kind::Leaf(items) => {
                if merge { items.last_mut().unwrap().len += item.len; }
                else { items.push(item); }
            }
            Kind::Branch(_, right) => Self::edit_tail(right, item, merge),
        }
        node.refresh();
    }

    fn locate(&self, mut index: usize) -> Option<(&Block, usize)> {
        if index >= self.len { return None; }
        match &self.kind {
            Kind::Leaf(items) => {
                for item in items {
                    if index < item.len { return Some((item, index)); }
                    index -= item.len;
                }
                unreachable!("native access length");
            }
            Kind::Branch(left, right) => {
                if index < left.len { left.locate(index) } else { right.locate(index - left.len) }
            }
        }
    }

    fn identity_at(&self, index: usize) -> Option<AccessIdentity> {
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

    fn resolve(&self, id: AccessIdentity, base: usize) -> Option<usize> {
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
                        && local < item.len
                    { return Some(pos + local); }
                    pos += item.len;
                }
                None
            }
            Kind::Branch(left, right) => left.resolve(id, base)
                .or_else(|| right.resolve(id, base + left.len)),
        }
    }

    // A dense logical interval needs only one tombstone descriptor,
    // regardless of how many physical key pages it used to own.
    fn append_cancelled(&self, range: Range<usize>, output: &mut Directory) {
        if range.is_empty() { return; }
        debug_assert!(range.end <= self.len);
        if self.dense {
            output.push(Block { page: None, identity: self.min.advance(range.start), start: 0, len: range.len() });
            return;
        }
        match &self.kind {
            Kind::Leaf(items) => {
                let mut start = 0;
                for item in items {
                    let end = start + item.len;
                    let a = start.max(range.start);
                    let b = end.min(range.end);
                    if a < b {
                        output.push(Block { page: None, identity: item.identity.advance(a - start), start: 0, len: b - a });
                    }
                    if end >= range.end { break; }
                    start = end;
                }
            }
            Kind::Branch(left, right) => {
                if range.start < left.len {
                    left.append_cancelled(range.start..range.end.min(left.len), output);
                }
                if range.end > left.len {
                    right.append_cancelled(range.start.saturating_sub(left.len)..range.end - left.len, output);
                }
            }
        }
    }

    // Drop shared subtrees in O(1). Recycle a unique physical key buffer
    // only when its last logical owner is released.
    fn recycle(node: Tree, pending: &mut Vec<Option<Key>>) {
        let Ok(node) = Rc::try_unwrap(node) else { return; };
        match node.kind {
            Kind::Leaf(items) => for item in items {
                if let Some(page) = item.page
                    && let Ok(mut keys) = Rc::try_unwrap(page)
                    && keys.capacity() > pending.capacity()
                {
                    keys.clear();
                    *pending = keys;
                }
            },
            Kind::Branch(left, right) => {
                Self::recycle(left, pending);
                Self::recycle(right, pending);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Directory(Option<Tree>);

impl Directory {
    pub(super) fn len(&self) -> usize { self.0.as_ref().map_or(0, |node| node.len) }
    // Aggregate descriptor capacity proxy (leaf slots + branch nodes).
    pub(super) fn capacity(&self) -> usize { self.0.as_ref().map_or(0, |node| node.slots) }
    pub(super) fn last(&self) -> Option<&Block> { Some(self.0.as_ref()?.last()) }
    pub(super) fn locate(&self, index: usize) -> Option<(&Block, usize)> { self.0.as_ref()?.locate(index) }
    pub(super) fn resolve(&self, id: AccessIdentity) -> Option<usize> { self.0.as_ref()?.resolve(id, 0) }
    pub(super) fn identity_at(&self, index: usize) -> Option<AccessIdentity> { self.0.as_ref()?.identity_at(index) }

    pub(super) fn push(&mut self, item: Block) {
        if let Some(root) = self.0.as_mut() {
            let merge = root.last().contiguous_with(&item);
            if merge || root.tail_count() < LEAF_LIMIT {
                Node::edit_tail(root, item, merge);
                return;
            }
        }
        self.0 = Node::concat(self.0.take(), Some(Node::leaf(vec![item])));
    }

    pub(super) fn pop(&mut self) -> Option<Block> {
        let item = self.last()?.clone();
        self.truncate(self.len() - item.len);
        Some(item)
    }

    pub(super) fn truncate(&mut self, len: usize) {
        if len >= self.len() { return; }
        self.0 = self.0.as_ref().and_then(|root| Node::slice(root, 0..len));
    }

    pub(super) fn append_slice(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(range.end <= source.len());
        let selected = source.0.as_ref().and_then(|root| Node::slice(root, range));
        self.0 = Node::concat(self.0.take(), selected);
    }

    pub(super) fn cancel(&mut self, range: Range<usize>) {
        let mut result = Self::default();
        result.append_slice(self, 0..range.start);
        // Skip entire consecutive identity subtrees, even if their key
        // payload spans thousands of physical pages.
        if let Some(root) = &self.0 {
            root.append_cancelled(range.clone(), &mut result);
        }
        result.append_slice(self, range.end..self.len());
        *self = result;
    }

    pub(super) fn clear(&mut self, pending: &mut Vec<Option<Key>>) {
        if let Some(root) = self.0.take() { Node::recycle(root, pending); }
    }

    /// Seek once, then walk intersecting leaves in order. All starts are
    /// transient traversal ranks, not persisted coordinates.
    pub(super) fn range(&self, range: Range<usize>) -> impl Iterator<Item = (usize, &Block)> + '_ {
        let mut stack: SmallVec<[(&Node, usize); 12]> = SmallVec::new();
        if !range.is_empty() && let Some(root) = self.0.as_deref() { stack.push((root, 0)); }
        let mut leaf: std::slice::Iter<'_, Block> = [].iter();
        let mut begin = 0;
        std::iter::from_fn(move || loop {
            if let Some(item) = leaf.next() {
                let start = begin;
                begin += item.len;
                if start < range.end && range.start < begin { return Some((start, item)); }
                continue;
            }
            let (node, start) = stack.pop()?;
            if start >= range.end || start + node.len <= range.start { continue; }
            match &node.kind {
                Kind::Leaf(items) => { leaf = items.iter(); begin = start; }
                Kind::Branch(left, right) => {
                    stack.push((right, start + left.len));
                    stack.push((left, start));
                }
            }
        })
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
                    assert_eq!(node.dense, items.windows(2).all(|pair| pair[0].identity.advance(pair[0].len) == pair[1].identity));
                    assert_eq!(node.len, items.iter().map(|item| item.len).sum::<usize>());
                    assert_eq!(node.slots, items.capacity());
                    assert_eq!(node.min, items.iter().map(|item| item.identity).min().unwrap());
                    assert_eq!(node.max, items.iter().map(|item| item.identity.advance(item.len - 1)).max().unwrap());
                }
                Kind::Branch(a, b) => {
                    assert!(a.height.abs_diff(b.height) <= 1);
                    assert_eq!(node.height, 1 + a.height.max(b.height));
                    assert_eq!(node.dense, a.dense && b.dense && a.max.advance(1) == b.min);
                    assert_eq!(node.len, a.len + b.len);
                    assert_eq!(node.slots, a.slots + b.slots + 1);
                    assert_eq!(node.min, a.min.min(b.min));
                    assert_eq!(node.max, a.max.max(b.max));
                    check(a); check(b);
                }
            }
        }
        if let Some(root) = &self.0 { check(root); }
    }
}
