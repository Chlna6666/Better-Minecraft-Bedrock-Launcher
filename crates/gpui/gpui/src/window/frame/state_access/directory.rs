//! UI-thread persistent access directory. Leaf blocks describe bounded
//! physical key pages; branch weights are relative logical lengths.
use super::{AccessIdentity, Block, Key};
use super::super::native_directory::NativeDirectoryNode;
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
    // The physical tree retains its original identities. This occurrence
    // owns a dense logical interval independent of those identities.
    Rebased(Tree),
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

    fn rebase(mut source: Tree, first: AccessIdentity) -> Tree {
        if source.dense && source.min == first { return source; }
        // Replace the outer overlay instead of stacking wrappers on
        // repeated frame replay. Descendants remain physically shared.
        if let Kind::Rebased(inner) = &source.kind {
            source = inner.clone();
        }
        Rc::new(Self {
            len: source.len, slots: source.slots + 1, height: source.height,
            dense: true, min: first, max: first.advance(source.len - 1),
            kind: Kind::Rebased(source),
        })
    }

    fn physical(&self) -> &Self {
        match &self.kind {
            Kind::Rebased(source) => source.physical(),
            _ => self,
        }
    }

    // Resolve tail editability, the last block, and leaf occupancy in
    // a single descent. Never edit a physical subtree through an overlay.
    fn editable_tail(&self) -> Option<(&Block, usize)> {
        match &self.kind {
            Kind::Rebased(_) => None,
            Kind::Branch(_, right) => right.editable_tail(),
            Kind::Leaf(items) => Some((items.last().unwrap(), items.len())),
        }
    }

    fn children(&self) -> (&Tree, &Tree) {
        match &self.kind {
            Kind::Branch(left, right) => (left, right),
            Kind::Leaf(_) => unreachable!("branch required"),
            Kind::Rebased(source) => source.children(),
        }
    }

    fn last(&self) -> &Block {
        match &self.kind {
            Kind::Leaf(items) => items.last().unwrap(),
            Kind::Branch(_, right) => right.last(),
            Kind::Rebased(source) => source.last(),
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
            Kind::Rebased(_) => unreachable!("immutable rebased access subtree"),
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
            Kind::Rebased(_) => unreachable!("immutable rebased access subtree"),
        }
        node.refresh();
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
            Kind::Rebased(_) => unreachable!("dense rebased access subtree"),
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
            Kind::Rebased(_) => unreachable!("dense rebased access subtree"),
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
            Kind::Rebased(_) => unreachable!("dense rebased access subtree"),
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
            Kind::Rebased(source) => Self::recycle(source, pending),
        }
    }
}

impl NativeDirectoryNode for Node {
    type Owner = Tree;
    type Entry = Block;
    fn weight(&self) -> usize { self.len }
    fn height(&self) -> u8 { self.height }
    fn entries(&self) -> Option<&[Self::Entry]> {
        match &self.kind {
            Kind::Leaf(items) => Some(items),
            Kind::Branch(..) => None,
            Kind::Rebased(source) => source.entries(),
        }
    }
    fn children(&self) -> (&Tree, &Tree) { Node::children(self) }
    fn owned_children(&self) -> (Tree, Tree) {
        let (left, right) = self.children();
        if matches!(&self.kind, Kind::Rebased(_)) {
            (Self::rebase(left.clone(), self.min),
                Self::rebase(right.clone(), self.min.advance(left.len)))
        } else {
            (left.clone(), right.clone())
        }
    }
    fn slice(node: &Tree, range: Range<usize>) -> Option<Tree> {
        if range.is_empty() { return None; }
        debug_assert!(range.end <= node.len);
        if range.start == 0 && range.end == node.len { return Some(node.clone()); }
        if let Kind::Rebased(source) = &node.kind {
            let first = node.min.advance(range.start);
            return Some(Self::rebase(Self::slice(source, range)?, first));
        }
        Self::slice_inner(node, range)
    }
    fn leaf(entries: Vec<Self::Entry>) -> Tree { Node::leaf(entries) }
    fn branch(left: Tree, right: Tree) -> Tree { Node::branch(left, right) }
    fn entry_len(entry: &Self::Entry) -> usize { entry.len }
    fn entry_slice(entry: &Self::Entry, range: Range<usize>) -> Self::Entry { entry.slice(range) }
}

/// Transaction-local native access difference. Ranges refer to the
/// original source ranks; repeated replacement occurrences are kept.
#[derive(Default)]
pub(super) struct AccessDelta {
    pub(super) removed: SmallVec<[Range<usize>; 4]>,
    pub(super) inserted: SmallVec<[Range<usize>; 4]>,
    #[cfg(test)]
    pub(super) shared_subtrees: usize,
    #[cfg(test)]
    pub(super) block_pairs: usize,
}

impl AccessDelta {
    fn append(ranges: &mut SmallVec<[Range<usize>; 4]>, range: Range<usize>) {
        if range.is_empty() { return; }
        if let Some(last) = ranges.last_mut() && last.end == range.start {
            last.end = range.end;
        } else {
            ranges.push(range);
        }
    }
}

/// A borrowed native subtree interval. Narrowing to a child changes
/// only local coordinates; the original stream rank remains unchanged.
#[derive(Clone, Copy)]
struct AccessSlice<'a> {
    node: &'a Node,
    local: usize,
    rank: usize,
}

impl<'a> AccessSlice<'a> {
    fn advance(self, len: usize) -> Self {
        Self { local: self.local + len, rank: self.rank + len, ..self }
    }

    fn narrow(mut self, len: usize) -> Self {
        loop {
            self.node = self.node.physical();
            let Kind::Branch(left, right) = &self.node.kind else { break; };
            if self.local >= left.len {
                self.local -= left.len;
                self.node = right;
            } else if len <= left.len - self.local {
                self.node = left;
            } else {
                break;
            }
        }
        self
    }

    fn partition(self, len: usize) -> usize {
        match &self.node.kind {
            Kind::Branch(left, _) => left.len - self.local,
            Kind::Leaf(_) => len,
            Kind::Rebased(_) => unreachable!("physical access slice"),
        }
    }

    fn compare(self, other: Self, len: usize, delta: &mut AccessDelta) {
        if len == 0 { return; }
        let a = self.narrow(len);
        let b = other.narrow(len);
        // The same immutable subtree at the same local offset proves
        // equality for the entire interval, even after rank relocation.
        if std::ptr::eq(a.node, b.node) && a.local == b.local {
            #[cfg(test)]
            { delta.shared_subtrees += 1; }
            return;
        }
        let split = a.partition(len).min(b.partition(len));
        if split < len {
            debug_assert!(split > 0);
            a.compare(b, split, delta);
            a.advance(split).compare(b.advance(split), len - split, delta);
            return;
        }
        debug_assert!(matches!(&a.node.kind, Kind::Leaf(_)));
        debug_assert!(matches!(&b.node.kind, Kind::Leaf(_)));
        let mut offset = 0;
        while offset < len {
            let (left, left_local) = a.node.locate(a.local + offset).expect("native left slice");
            let (right, right_local) = b.node.locate(b.local + offset).expect("native right slice");
            let count = (left.len - left_local).min(right.len - right_local).min(len - offset);
            #[cfg(test)]
            { delta.block_pairs += 1; }
            let same = match (&left.page, &right.page) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b)
                    && left.start + left_local == right.start + right_local,
                _ => false,
            };
            if !same {
                if left.page.is_some() {
                    AccessDelta::append(&mut delta.removed, a.rank + offset..a.rank + offset + count);
                }
                if right.page.is_some() {
                    AccessDelta::append(&mut delta.inserted, b.rank + offset..b.rank + offset + count);
                }
            }
            offset += count;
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
    #[cfg(test)]
    pub(super) fn locate(&self, index: usize) -> Option<(&Block, usize)> { self.0.as_ref()?.locate(index) }
    pub(super) fn resolve(&self, id: AccessIdentity) -> Option<usize> { self.0.as_ref()?.resolve(id, 0) }
    pub(super) fn identity_at(&self, index: usize) -> Option<AccessIdentity> { self.0.as_ref()?.identity_at(index) }

    pub(super) fn push(&mut self, item: Block) {
        if let Some(root) = self.0.as_mut()
            && let Some((last, count)) = root.editable_tail()
        {
            let merge = last.contiguous_with(&item);
            if merge || count < LEAF_LIMIT {
                Node::edit_tail(root, item, merge);
                return;
            }
        }
        self.0 = Node::concat(self.0.take(), Some(Node::leaf(vec![item])));
    }

    pub(super) fn pop(&mut self) -> Option<Block> {
        let mut item = self.last()?.clone();
        let start = self.len() - item.len;
        item.identity = self.identity_at(start).expect("logical tail identity");
        self.truncate(start);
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

    /// Adopt a physical directory interval under fresh logical IDs.
    pub(super) fn append_rebased(&mut self, source: &Self, range: Range<usize>, first: AccessIdentity) {
        debug_assert!(range.end <= source.len());
        let selected = source.0.as_ref().and_then(|root| Node::slice(root, range))
            .map(|root| Node::rebase(root, first));
        self.0 = Node::concat(self.0.take(), selected);
    }

    pub(super) fn rebased_slice(&self, range: Range<usize>, first: AccessIdentity) -> Self {
        let mut result = Self::default();
        result.append_rebased(self, range, first);
        result
    }

    pub(super) fn append_directory(&mut self, other: Self) {
        self.0 = Node::concat(self.0.take(), other.0);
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

    /// Pair equal-length prefixes in native directory space, skipping
    /// shared subtrees before inspecting their bounded physical leaves.
    pub(super) fn edited_accesses(&self, old: Range<usize>, replacement: &Self,
        fresh: Range<usize>, delta: &mut AccessDelta,
    ) {
        debug_assert!(old.start <= old.end && old.end <= self.len());
        debug_assert!(fresh.start <= fresh.end && fresh.end <= replacement.len());
        let paired = old.len().min(fresh.len());
        if paired != 0 {
            let a = AccessSlice { node: self.0.as_deref().expect("old access root"),
                local: old.start, rank: old.start };
            let b = AccessSlice { node: replacement.0.as_deref().expect("replacement access root"),
                local: fresh.start, rank: fresh.start };
            a.compare(b, paired, delta);
        }
        // Unpaired tails are logical insertions or retirements. The key
        // iterator filters cancelled records; no retained node is opened.
        AccessDelta::append(&mut delta.removed, old.start + paired..old.end);
        AccessDelta::append(&mut delta.inserted, fresh.start + paired..fresh.end);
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
                Kind::Rebased(source) => stack.push((source, start)),
            }
        })
    }

    #[cfg(test)]
    pub(super) fn shared_nodes(&self, other: &Self) -> usize {
        use std::collections::HashSet;
        fn collect(node: &Tree, set: &mut HashSet<*const Node>) {
            if !set.insert(Rc::as_ptr(node)) { return; }
            match &node.kind {
                Kind::Branch(a, b) => { collect(a, set); collect(b, set); }
                Kind::Rebased(source) => collect(source, set),
                Kind::Leaf(_) => {}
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
                Kind::Rebased(source) => {
                    assert!(!matches!(&source.kind, Kind::Rebased(_)));
                    assert!(node.dense);
                    assert_eq!(node.len, source.len);
                    assert_eq!(node.height, source.height);
                    assert_eq!(node.slots, source.slots + 1);
                    assert_eq!(node.max, node.min.advance(node.len - 1));
                    check(source);
                }
            }
        }
        if let Some(root) = &self.0 { check(root); }
    }
}
