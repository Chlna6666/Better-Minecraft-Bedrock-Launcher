//! Common structural operations for UI-thread persistent record directories.
//! Payload ownership and identity summaries remain domain-specific.
use std::ops::{Deref, Range};

pub(crate) trait NativeDirectoryNode: Sized {
    type Entry;
    type Owner: Clone + Deref<Target = Self>;
    fn weight(&self) -> usize;
    fn height(&self) -> u8;
    fn entries(&self) -> Option<&[Self::Entry]>;
    fn children(&self) -> (&Self::Owner, &Self::Owner);
    // A logical overlay may project child ownership during structural joins.
    fn owned_children(&self) -> (Self::Owner, Self::Owner) {
        let (left, right) = self.children();
        (left.clone(), right.clone())
    }
    fn leaf(entries: Vec<Self::Entry>) -> Self::Owner;
    fn branch(left: Self::Owner, right: Self::Owner) -> Self::Owner;
    fn entry_len(entry: &Self::Entry) -> usize;
    fn entry_slice(entry: &Self::Entry, range: Range<usize>) -> Self::Entry;

    fn balance(left: Self::Owner, right: Self::Owner) -> Self::Owner {
        if left.height() > right.height() + 1 {
            let (a, b) = left.owned_children();
            if a.height() >= b.height() {
                Self::branch(a, Self::branch(b, right))
            } else {
                let (b1, b2) = b.owned_children();
                Self::branch(Self::branch(a, b1), Self::branch(b2, right))
            }
        } else if right.height() > left.height() + 1 {
            let (a, b) = right.owned_children();
            if b.height() >= a.height() {
                Self::branch(Self::branch(left, a), b)
            } else {
                let (a1, a2) = a.owned_children();
                Self::branch(Self::branch(left, a1), Self::branch(a2, b))
            }
        } else {
            Self::branch(left, right)
        }
    }

    // Structural joins never pack a stable complete leaf into a new one.
    fn join(left: Self::Owner, right: Self::Owner) -> Self::Owner {
        if left.height() > right.height() + 1 {
            let (a, b) = left.owned_children();
            Self::balance(a, Self::join(b, right))
        } else if right.height() > left.height() + 1 {
            let (a, b) = right.owned_children();
            Self::balance(Self::join(left, a), b)
        } else {
            Self::branch(left, right)
        }
    }

    fn concat(left: Option<Self::Owner>, right: Option<Self::Owner>) -> Option<Self::Owner> {
        match (left, right) {
            (Some(left), Some(right)) => Some(Self::join(left, right)),
            (tree, None) | (None, tree) => tree,
        }
    }

    fn slice(node: &Self::Owner, range: Range<usize>) -> Option<Self::Owner> {
        Self::slice_inner(node, range)
    }

    fn slice_inner(node: &Self::Owner, range: Range<usize>) -> Option<Self::Owner> {
        if range.is_empty() { return None; }
        debug_assert!(range.start <= range.end && range.end <= node.weight());
        if range.start == 0 && range.end == node.weight() { return Some(node.clone()); }
        if let Some(entries) = node.entries() {
            let mut start = 0;
            let mut selected = Vec::new();
            for entry in entries {
                let end = start + Self::entry_len(entry);
                let a = start.max(range.start);
                let b = end.min(range.end);
                if a < b { selected.push(Self::entry_slice(entry, a - start..b - start)); }
                if end >= range.end { break; }
                start = end;
            }
            return Some(Self::leaf(selected));
        }
        let (left, right) = node.children();
        let len = left.weight();
        if range.end <= len {
            Self::slice(left, range)
        } else if range.start >= len {
            Self::slice(right, range.start - len..range.end - len)
        } else {
            Self::concat(Self::slice(left, range.start..len),
                Self::slice(right, 0..range.end - len))
        }
    }

    fn tail_count(&self) -> usize {
        if let Some(entries) = self.entries() { entries.len() }
        else { self.children().1.tail_count() }
    }

    fn locate(&self, mut index: usize) -> Option<(&Self::Entry, usize)> {
        if index >= self.weight() { return None; }
        if let Some(entries) = self.entries() {
            for entry in entries {
                let len = Self::entry_len(entry);
                if index < len { return Some((entry, index)); }
                index -= len;
            }
            unreachable!("native directory weight");
        }
        let (left, right) = self.children();
        let len = left.weight();
        if index < len { left.locate(index) } else { right.locate(index - len) }
    }
}
