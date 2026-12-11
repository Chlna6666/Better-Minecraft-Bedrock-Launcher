//! Persistent, weighted operation directory. Full subtrees are shared;
//! only boundary leaves and AVL join paths are copied by structural edits.
use super::{OperationIdentity, OperationPage, ScopeChange, ScopeSummary, Segment};
use std::{ops::Range, sync::Arc};
use smallvec::SmallVec;

const LEAF_LIMIT: usize = 16;
type Tree = Arc<Node>;

#[derive(Clone)]
struct Node {
    count: usize,
    len: usize,
    height: u8,
    // Inclusive bounds over logical occurrence coordinates, not scene ranks.
    // These summaries move with the same immutable directory allocation.
    identity_min: OperationIdentity,
    identity_max: OperationIdentity,
    scope: ScopeSummary,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Leaf(Vec<Segment>),
    Branch(Tree, Tree),
}

impl Node {
    fn leaf(items: Vec<Segment>) -> Tree {
        debug_assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
        let len = items.iter().map(|item| item.range.len()).sum();
        let identity_min = items.iter().map(|item| item.identity_start).min().unwrap();
        let identity_max = items.iter().map(|item| item.identity_start.advance(item.range.len() - 1)).max().unwrap();
        let scope = items.iter().fold(ScopeSummary::default(), |summary, item| {
            summary.then(item.owner.scope_summary(item.range.clone()))
        });
        Arc::new(Self { count: items.len(), len, height: 1, identity_min, identity_max, scope, kind: Kind::Leaf(items) })
    }

    fn branch(left: Tree, right: Tree) -> Tree {
        Arc::new(Self {
            count: left.count + right.count, len: left.len + right.len,
            height: 1 + left.height.max(right.height),
            identity_min: left.identity_min.min(right.identity_min),
            identity_max: left.identity_max.max(right.identity_max),
            scope: left.scope.then(right.scope),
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

    fn join(left: Tree, right: Tree) -> Tree {
        if left.height > right.height + 1 {
            let (a, b) = left.children();
            Self::balance(a.clone(), Self::join(b.clone(), right))
        } else if right.height > left.height + 1 {
            let (a, b) = right.children();
            Self::balance(Self::join(left, a.clone()), b.clone())
        } else if let (Kind::Leaf(a), Kind::Leaf(b)) = (&left.kind, &right.kind)
            && a.len() + b.len() <= LEAF_LIMIT
        {
            Self::leaf(a.iter().chain(b).cloned().collect())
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
        debug_assert!(range.end <= node.len);
        if range.start == 0 && range.end == node.len { return Some(node.clone()); }
        match &node.kind {
            Kind::Leaf(items) => {
                let mut start = 0;
                let mut selected = Vec::new();
                for item in items {
                    let end = start + item.range.len();
                    let a = start.max(range.start);
                    let b = end.min(range.end);
                    if a < b {
                        let local = item.range.start + a - start;
                        selected.push(Segment {
                            owner: item.owner.clone(),
                            range: local..local + b - a,
                            identity_start: item.identity_at(local),
                        });
                    }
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
                    Self::concat(Self::slice(left, range.start..left.len), Self::slice(right, 0..range.end - left.len))
                }
            }
        }
    }

    fn last(&self) -> &Segment {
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

    fn push_tail(node: &mut Tree, item: Segment) {
        let node = Arc::make_mut(node);
        node.count += 1;
        node.len += item.range.len();
        node.scope = node.scope.then(item.owner.scope_summary(item.range.clone()));
        node.identity_min = node.identity_min.min(item.identity_start);
        node.identity_max = node.identity_max.max(item.identity_start.advance(item.range.len() - 1));
        match &mut node.kind {
            Kind::Leaf(items) => items.push(item),
            Kind::Branch(_, right) => Self::push_tail(right, item),
        }
    }

    fn extend_last(node: &mut Tree, end: usize, added: usize) {
        let node = Arc::make_mut(node);
        node.len += added;
        match &mut node.kind {
            Kind::Leaf(items) => {
                let tail = items.last_mut().unwrap();
                node.scope = node.scope.then(tail.owner.scope_summary(tail.range.end..end));
                tail.range.end = end;
                node.identity_max = node.identity_max.max(tail.identity_start.advance(tail.range.len() - 1));
            }
            Kind::Branch(left, right) => {
                Self::extend_last(right, end, added);
                node.identity_max = node.identity_max.max(right.identity_max);
                node.scope = left.scope.then(right.scope);
            }
        }
    }

    fn scope_prefix(&self, count: usize) -> ScopeSummary {
        if count == 0 || self.scope.flags == 0 { return ScopeSummary::default(); }
        if count == self.len { return self.scope; }
        debug_assert!(count < self.len);
        match &self.kind {
            Kind::Leaf(items) => {
                let mut remaining = count;
                let mut summary = ScopeSummary::default();
                for item in items {
                    if remaining == 0 { break; }
                    let take = remaining.min(item.range.len());
                    summary = summary.then(item.owner.scope_summary(item.range.start..item.range.start + take));
                    remaining -= take;
                }
                summary
            }
            Kind::Branch(left, right) => {
                if count <= left.len { left.scope_prefix(count) }
                else { left.scope.then(right.scope_prefix(count - left.len)) }
            }
        }
    }

    fn resolve_identity(&self, identity: OperationIdentity, start: usize) -> Option<usize> {
        if identity < self.identity_min || identity > self.identity_max { return None; }
        match &self.kind {
            Kind::Leaf(items) => {
                let mut position = start;
                for item in items {
                    if identity.instance == item.identity_start.instance
                        && let Some(offset) = identity.offset.checked_sub(item.identity_start.offset)
                        && offset < item.range.len()
                    {
                        return Some(position + offset);
                    }
                    position += item.range.len();
                }
                None
            }
            Kind::Branch(left, right) => left.resolve_identity(identity, start)
                .or_else(|| right.resolve_identity(identity, start + left.len)),
        }
    }

    fn try_edit_unique(node: &mut Tree, mut index: usize, f: impl FnOnce(&mut OperationPage, usize)) -> bool {
        let Some(node) = Arc::get_mut(node) else { return false; };
        match &mut node.kind {
            Kind::Leaf(items) => {
                for item in items {
                    let len = item.range.len();
                    if index < len {
                        let Some(owner) = Arc::get_mut(&mut item.owner) else { return false; };
                        f(owner, item.range.start + index);
                        return true;
                    }
                    index -= len;
                }
                unreachable!("validated scope index")
            }
            Kind::Branch(left, right) => {
                if index < left.len {
                    Self::try_edit_unique(left, index, f)
                } else {
                    Self::try_edit_unique(right, index - left.len, f)
                }
            }
        }
    }

    // Physical remapping never changes logical identity or lengths.
    // Shared subtrees are copied only if they actually contain a change.
    fn remap_shared(
        node: &Tree, predicate: &impl Fn(&Segment) -> bool, f: &mut impl FnMut(&mut Segment),
    ) -> Option<Tree> {
        match &node.kind {
            Kind::Leaf(items) => {
                if !items.iter().any(predicate) { return None; }
                let mut next = items.clone();
                for item in &mut next {
                    if predicate(item) { f(item); }
                }
                Some(Self::leaf(next))
            }
            Kind::Branch(left, right) => {
                let a = Self::remap_shared(left, predicate, f);
                let b = Self::remap_shared(right, predicate, f);
                if a.is_none() && b.is_none() { return None; }
                Some(Self::branch(a.unwrap_or_else(|| left.clone()), b.unwrap_or_else(|| right.clone())))
            }
        }
    }

    fn for_each_matching_mut(
        node: &mut Tree, predicate: &impl Fn(&Segment) -> bool, f: &mut impl FnMut(&mut Segment),
    ) {
        if let Some(unique) = Arc::get_mut(node) {
            match &mut unique.kind {
                Kind::Leaf(items) => {
                    for item in items {
                        if predicate(item) { f(item); }
                    }
                }
                Kind::Branch(left, right) => {
                    Self::for_each_matching_mut(left, predicate, f);
                    Self::for_each_matching_mut(right, predicate, f);
                }
            }
        } else if let Some(next) = Self::remap_shared(node, predicate, f) {
            *node = next;
        }
    }

    fn private_bytes(node: &Tree) -> usize {
        if Arc::strong_count(node) != 1 { return 0; }
        std::mem::size_of::<Self>() + match &node.kind {
            Kind::Leaf(items) => items.capacity() * std::mem::size_of::<Segment>(),
            Kind::Branch(left, right) => Self::private_bytes(left) + Self::private_bytes(right),
        }
    }

    fn account(node: &Tree, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        use crate::diagnostics::frame_storage::Kind as StorageKind;
        if !accounting.add_allocation(Arc::as_ptr(node).cast(), std::mem::size_of::<Self>(), StorageKind::Descriptor) {
            return;
        }
        match &node.kind {
            Kind::Leaf(items) => {
                accounting.add(items, StorageKind::Descriptor);
                for segment in items { segment.owner.account_storage(accounting); }
            }
            Kind::Branch(left, right) => {
                Self::account(left, accounting);
                Self::account(right, accounting);
            }
        }
    }

    fn shrink(node: &mut Tree) {
        let Some(node) = Arc::get_mut(node) else { return; };
        match &mut node.kind {
            Kind::Leaf(items) => items.shrink_to_fit(),
            Kind::Branch(left, right) => {
                Self::shrink(left);
                Self::shrink(right);
            }
        }
    }

    fn clear_unique(node: Tree, f: &mut impl FnMut(Segment)) {
        let Ok(node) = Arc::try_unwrap(node) else { return; };
        match node.kind {
            Kind::Leaf(items) => items.into_iter().for_each(f),
            Kind::Branch(left, right) => {
                Self::clear_unique(left, f);
                Self::clear_unique(right, f);
            }
        }
    }

    #[cfg(test)]
    fn take(node: Tree, items: &mut Vec<Segment>) {
        match Arc::try_unwrap(node) {
            Ok(node) => match node.kind {
                Kind::Leaf(leaf) => items.extend(leaf),
                Kind::Branch(left, right) => { Self::take(left, items); Self::take(right, items); }
            },
            Err(node) => {
                let mut cursor = Cursor::new(Some(&node), 0, false);
                while let Some(item) = cursor.next() { items.push(item.clone()); }
            }
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct SegmentTable(Option<Tree>);

impl SegmentTable {
    pub(super) fn len(&self) -> usize { self.0.as_ref().map_or(0, |node| node.count) }
    pub(super) fn is_empty(&self) -> bool { self.0.is_none() }
    pub(super) fn last(&self) -> Option<&Segment> { self.0.as_ref().map(|node| node.last()) }

    pub(super) fn locate(&self, mut index: usize) -> (usize, usize, Option<&Segment>) {
        let Some(mut node) = self.0.as_deref() else { return (0, 0, None); };
        if index >= node.len { return (node.count, node.len, None); }
        let mut ordinal = 0;
        let mut start = 0;
        loop {
            match &node.kind {
                Kind::Leaf(items) => {
                    for item in items {
                        let len = item.range.len();
                        if index < len { return (ordinal, start, Some(item)); }
                        ordinal += 1;
                        start += len;
                        index -= len;
                    }
                    unreachable!("valid logical index");
                }
                Kind::Branch(left, right) => {
                    if index < left.len { node = left; } else {
                        index -= left.len;
                        start += left.len;
                        ordinal += left.count;
                        node = right;
                    }
                }
            }
        }
    }

    pub(super) fn scope_prefix(&self, count: usize) -> ScopeSummary {
        self.0.as_ref().map_or(ScopeSummary::default(), |root| root.scope_prefix(count))
    }

    /// Lazy traversal skips irrelevant or disjoint subtrees and does not
    /// seek the tree again for each marker.
    pub(super) fn scope_events(&self, range: Range<usize>, mask: u8) -> impl Iterator<Item = (usize, ScopeChange)> + '_ {
        self.scoped_ranges(range, mask).flat_map(move |(start, owner, local)| {
            let local_start = local.start;
            owner.scope_events(local, mask).map(move |(index, change)| (start + index - local_start, change))
        })
    }

    pub(super) fn scoped_ranges(&self, range: Range<usize>, mask: u8) -> impl Iterator<Item = (usize, &OperationPage, Range<usize>)> + '_ {
        let mut stack: SmallVec<[(&Node, usize); 12]> = SmallVec::new();
        if let Some(root) = self.0.as_deref() { stack.push((root, 0)); }
        let mut leaf: std::slice::Iter<'_, Segment> = [].iter();
        let mut begin = 0;
        let from = range.start;
        let to = range.end;
        std::iter::from_fn(move || {
            loop {
                if let Some(item) = leaf.next() {
                    let start = begin;
                    begin += item.range.len();
                    if start < to && from < begin { return Some((start, item)); }
                    continue;
                }
                let (node, start) = stack.pop()?;
                if node.scope.flags & mask == 0 || start >= to || start + node.len <= from { continue; }
                match &node.kind {
                    Kind::Leaf(items) => { leaf = items.iter(); begin = start; }
                    Kind::Branch(left, right) => {
                        stack.push((right, start + left.len));
                        stack.push((left, start));
                    }
                }
            }
        }).map(move |(start, item)| {
            let first = item.range.start + from.saturating_sub(start);
            let end = item.range.start + (to - start).min(item.range.len());
            (start.max(from), item.owner.as_ref(), first..end)
        })
    }

    pub(super) fn resolve_identity(&self, identity: OperationIdentity) -> Option<usize> {
        self.0.as_ref()?.resolve_identity(identity, 0)
    }

    /// Largest common immutable subtree containing the selected edge at
    /// the same local coordinate. Compare paths by height, not by ordinal:
    /// a retained node can be shifted and have different ancestors.
    pub(super) fn shared_edge(&self, index: usize, other: &Self, other_index: usize, reverse: bool) -> usize {
        fn path(table: &SegmentTable, mut index: usize) -> SmallVec<[(&Node, usize); 12]> {
            let mut result = SmallVec::new();
            let Some(mut node) = table.0.as_deref() else { return result; };
            if index >= node.len { return result; }
            loop {
                result.push((node, index));
                match &node.kind {
                    Kind::Leaf(_) => return result,
                    Kind::Branch(left, right) => {
                        if index < left.len { node = left; }
                        else { index -= left.len; node = right; }
                    }
                }
            }
        }
        let a = path(self, index);
        let b = path(other, other_index);
        let (mut i, mut j) = (0, 0);
        while let (Some(&(left, local)), Some(&(right, other_local))) = (a.get(i), b.get(j)) {
            if left.height > right.height { i += 1; }
            else if left.height < right.height { j += 1; }
            else {
                if std::ptr::eq(left, right) && local == other_local {
                    return if reverse { local + 1 } else { left.len - local };
                }
                i += 1;
                j += 1;
            }
        }
        0
    }

    pub(super) fn seek(&self, index: usize) -> (usize, usize) {
        let (ordinal, start, _) = self.locate(index);
        (ordinal, start)
    }

    pub(super) fn prefix(&self, mut count: usize) -> usize {
        assert!(count <= self.len());
        let Some(mut node) = self.0.as_deref() else { return 0; };
        let mut start = 0;
        loop {
            match &node.kind {
                Kind::Leaf(items) => return start + items[..count].iter().map(|item| item.range.len()).sum::<usize>(),
                Kind::Branch(left, right) => {
                    if count <= left.count { node = left; } else {
                        count -= left.count;
                        start += left.len;
                        node = right;
                    }
                }
            }
        }
    }

    pub(super) fn positioned(&self, range: Range<usize>) -> PositionedSegments<'_> {
        assert!(range.start <= range.end && range.end <= self.len());
        let remaining = range.len();
        PositionedSegments {
            front: self.prefix(range.start), back: self.prefix(range.end), remaining,
            forward: Cursor::new(self.0.as_deref(), range.start, false),
            reverse: Cursor::new(self.0.as_deref(), range.end.saturating_sub(1), true),
        }
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &Segment> + Clone {
        self.positioned(0..self.len()).map(|(_, item)| item)
    }

    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    pub(super) fn push(&mut self, item: Segment) {
        if let Some(root) = self.0.as_mut() && root.tail_count() < LEAF_LIMIT {
            Node::push_tail(root, item);
        } else {
            self.0 = Node::concat(self.0.take(), Some(Node::leaf(vec![item])));
        }
    }

    pub(super) fn extend_last(&mut self, end: usize) {
        let added = end - self.last().expect("native tail").range.end;
        Node::extend_last(self.0.as_mut().unwrap(), end, added);
    }

    pub(super) fn append_slice(&mut self, source: &Self, range: Range<usize>) {
        if range.is_empty() { return; }
        let slice = Node::slice(source.0.as_ref().expect("nonempty range"), range);
        self.0 = Node::concat(self.0.take(), slice);
    }

    pub(super) fn try_edit_unique(&mut self, index: usize, f: impl FnOnce(&mut OperationPage, usize)) -> bool {
        Node::try_edit_unique(self.0.as_mut().expect("validated scope"), index, f)
    }

    pub(super) fn replace_one(&mut self, index: usize, item: Segment) {
        assert_eq!(item.range.len(), 1);
        let root = self.0.take().expect("validated scope");
        let left = Node::slice(&root, 0..index);
        let right = Node::slice(&root, index + 1..root.len);
        self.0 = Node::concat(Node::concat(left, Some(Node::leaf(vec![item]))), right);
    }

    pub(super) fn for_each_matching_mut(
        &mut self, predicate: impl Fn(&Segment) -> bool, mut f: impl FnMut(&mut Segment),
    ) {
        if let Some(root) = self.0.as_mut() { Node::for_each_matching_mut(root, &predicate, &mut f); }
    }

    #[cfg(test)]
    pub(super) fn take(&mut self) -> Vec<Segment> {
        let mut items = Vec::with_capacity(self.len());
        if let Some(root) = self.0.take() { Node::take(root, &mut items); }
        items
    }

    pub(super) fn clear_unique(&mut self, mut f: impl FnMut(Segment)) {
        if let Some(root) = self.0.take() { Node::clear_unique(root, &mut f); }
    }

    pub(super) fn private_bytes(&self) -> usize { self.0.as_ref().map_or(0, Node::private_bytes) }
    pub(super) fn shrink_to_fit(&mut self) { if let Some(root) = self.0.as_mut() { Node::shrink(root); } }
    pub(super) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        if let Some(root) = self.0.as_ref() { Node::account(root, accounting); }
    }

    #[cfg(test)]
    pub(super) fn validate(&self) {
        fn check(node: &Node) {
            match &node.kind {
                Kind::Leaf(items) => {
                    assert!(!items.is_empty() && items.len() <= LEAF_LIMIT);
                    assert_eq!(node.count, items.len());
                    assert_eq!(node.len, items.iter().map(|item| item.range.len()).sum::<usize>());
                    assert_eq!(node.height, 1);
                    assert_eq!(node.scope, items.iter().fold(ScopeSummary::default(), |summary, item| summary.then(item.owner.scope_summary(item.range.clone()))));
                    assert_eq!(node.identity_min, items.iter().map(|item| item.identity_start).min().unwrap());
                    assert_eq!(node.identity_max, items.iter().map(|item| item.identity_start.advance(item.range.len() - 1)).max().unwrap());
                }
                Kind::Branch(left, right) => {
                    assert!(left.height.abs_diff(right.height) <= 1);
                    assert_eq!(node.height, 1 + left.height.max(right.height));
                    assert_eq!(node.count, left.count + right.count);
                    assert_eq!(node.len, left.len + right.len);
                    assert_eq!(node.scope, left.scope.then(right.scope));
                    assert_eq!(node.identity_min, left.identity_min.min(right.identity_min));
                    assert_eq!(node.identity_max, left.identity_max.max(right.identity_max));
                    check(left); check(right);
                }
            }
        }
        if let Some(root) = self.0.as_ref() { check(root); }
    }

    #[cfg(test)]
    pub(super) fn shared_nodes(&self, other: &Self) -> usize {
        fn collect(node: &Tree, nodes: &mut std::collections::HashSet<*const Node>) {
            if !nodes.insert(Arc::as_ptr(node)) { return; }
            if let Kind::Branch(left, right) = &node.kind { collect(left, nodes); collect(right, nodes); }
        }
        let mut a = std::collections::HashSet::new();
        let mut b = std::collections::HashSet::new();
        if let Some(root) = self.0.as_ref() { collect(root, &mut a); }
        if let Some(root) = other.0.as_ref() { collect(root, &mut b); }
        a.intersection(&b).count()
    }
}

#[cfg(test)]
impl std::ops::Index<usize> for SegmentTable {
    type Output = Segment;
    fn index(&self, index: usize) -> &Segment {
        self.positioned(index..index + 1).next().expect("native segment").1
    }
}

// A cursor carries only the path to its current leaf and unvisited siblings.
#[derive(Clone)]
struct Cursor<'a> {
    stack: SmallVec<[&'a Node; 12]>,
    leaf: std::slice::Iter<'a, Segment>,
    reverse: bool,
}

impl<'a> Cursor<'a> {
    fn new(root: Option<&'a Node>, mut index: usize, reverse: bool) -> Self {
        let mut cursor = Self { stack: SmallVec::new(), leaf: [].iter(), reverse };
        let Some(mut node) = root else { return cursor; };
        if index >= node.count { return cursor; }
        loop {
            match &node.kind {
                Kind::Leaf(items) => {
                    cursor.leaf = if reverse { items[..=index].iter() } else { items[index..].iter() };
                    return cursor;
                }
                Kind::Branch(left, right) => {
                    if index < left.count {
                        if !reverse { cursor.stack.push(right); }
                        node = left;
                    } else {
                        if reverse { cursor.stack.push(left); }
                        index -= left.count;
                        node = right;
                    }
                }
            }
        }
    }

    fn next(&mut self) -> Option<&'a Segment> {
        loop {
            let item = if self.reverse { self.leaf.next_back() } else { self.leaf.next() };
            if item.is_some() { return item; }
            let mut node = self.stack.pop()?;
            loop {
                match &node.kind {
                    Kind::Leaf(items) => { self.leaf = items.iter(); break; }
                    Kind::Branch(left, right) => {
                        if self.reverse { self.stack.push(left); node = right; }
                        else { self.stack.push(right); node = left; }
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct PositionedSegments<'a> {
    forward: Cursor<'a>,
    reverse: Cursor<'a>,
    front: usize,
    back: usize,
    remaining: usize,
}

impl<'a> Iterator for PositionedSegments<'a> {
    type Item = (usize, &'a Segment);
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let item = self.forward.next().expect("valid directory cursor");
        let start = self.front;
        self.front += item.range.len();
        self.remaining -= 1;
        Some((start, item))
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.remaining, Some(self.remaining)) }
}

impl DoubleEndedIterator for PositionedSegments<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let item = self.reverse.next().expect("valid directory cursor");
        self.back -= item.range.len();
        self.remaining -= 1;
        Some((self.back, item))
    }
}

impl ExactSizeIterator for PositionedSegments<'_> {}
