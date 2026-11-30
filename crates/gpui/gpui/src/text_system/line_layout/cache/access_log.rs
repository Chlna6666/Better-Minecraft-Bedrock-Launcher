//! Persistent text access occurrences, independent of recyclable layout slots.
//! Keep ordinary append-only frames flat. Detached transactions adopt
//! immutable complete subtrees; only their boundaries need new descriptors.
use crate::window::NativeDirectoryNode;
use std::{
    num::NonZeroU64,
    ops::Range,
    sync::{Arc, atomic::{AtomicU64, Ordering}},
};

const PAGE_SIZE: usize = 256;
const LEAF_LIMIT: usize = 16;
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Identity {
    instance: NonZeroU64,
    offset: usize,
}

impl Identity {
    fn fresh() -> Self {
        let instance = NEXT_INSTANCE.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
            |value| value.checked_add(1)).expect("text access instance exhausted");
        Self { instance: NonZeroU64::new(instance).unwrap(), offset: 0 }
    }

    fn advance(self, len: usize) -> Self {
        Self { offset: self.offset.checked_add(len).expect("text access offset exhausted"), ..self }
    }

    fn local(self, id: Self, len: usize) -> Option<usize> {
        if self.instance != id.instance { return None; }
        id.offset.checked_sub(self.offset).filter(|&offset| offset < len)
    }
}

#[derive(Clone, Debug)]
struct Page {
    ids: Arc<[usize]>,
    range: Range<usize>,
    first: Identity,
}

impl Page {
    fn len(&self) -> usize { self.range.len() }

    fn slice(&self, range: Range<usize>) -> Self {
        debug_assert!(range.start < range.end && range.end <= self.len());
        Self { ids: self.ids.clone(), first: self.first.advance(range.start),
            range: self.range.start + range.start..self.range.start + range.end }
    }

    fn values(&self) -> &[usize] { &self.ids[self.range.clone()] }
}

type Tree = Arc<Node>;

#[derive(Debug)]
struct Node {
    len: usize,
    height: u8,
    min: Identity,
    max: Identity,
    dense: bool,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Leaf(Vec<Page>),
    Branch(Tree, Tree),
}

impl NativeDirectoryNode for Node {
    type Owner = Tree;
    type Entry = Page;

    fn weight(&self) -> usize { self.len }
    fn height(&self) -> u8 { self.height }

    fn entries(&self) -> Option<&[Page]> {
        match &self.kind { Kind::Leaf(pages) => Some(pages), Kind::Branch(..) => None }
    }

    fn children(&self) -> (&Tree, &Tree) {
        match &self.kind {
            Kind::Branch(left, right) => (left, right),
            Kind::Leaf(_) => unreachable!("text access branch"),
        }
    }

    fn leaf(pages: Vec<Page>) -> Tree {
        debug_assert!(!pages.is_empty() && pages.len() <= LEAF_LIMIT);
        let len = pages.iter().map(Page::len).sum();
        let min = pages.iter().map(|page| page.first).min().unwrap();
        let max = pages.iter().map(|page| page.first.advance(page.len() - 1)).max().unwrap();
        let dense = pages.windows(2).all(|pair| pair[0].first.advance(pair[0].len()) == pair[1].first);
        Arc::new(Self { len, height: 1, min, max, dense, kind: Kind::Leaf(pages) })
    }

    fn branch(left: Tree, right: Tree) -> Tree {
        Arc::new(Self {
            len: left.len + right.len,
            height: 1 + left.height.max(right.height),
            min: left.min.min(right.min),
            max: left.max.max(right.max),
            dense: left.dense && right.dense && left.max.advance(1) == right.min,
            kind: Kind::Branch(left, right),
        })
    }

    fn entry_len(page: &Page) -> usize { page.len() }
    fn entry_slice(page: &Page, range: Range<usize>) -> Page { page.slice(range) }
}

impl Node {
    // Build the initial balanced directory in linear time, not a
    // logarithmic tail insertion per physical page.
    fn from_leaves(leaves: &mut [Option<Tree>]) -> Option<Tree> {
        match leaves.len() {
            0 => None,
            1 => leaves[0].take(),
            len => {
                let (left, right) = leaves.split_at_mut(len / 2);
                Some(Self::branch(Self::from_leaves(left).unwrap(), Self::from_leaves(right).unwrap()))
            }
        }
    }

    fn from_pages(pages: impl Iterator<Item = Page>) -> Option<Tree> {
        let mut leaves = Vec::new();
        let mut batch = Vec::new();
        for page in pages {
            batch.push(page);
            if batch.len() == LEAF_LIMIT {
                leaves.push(Some(Self::leaf(std::mem::take(&mut batch))));
            }
        }
        if !batch.is_empty() { leaves.push(Some(Self::leaf(batch))); }
        Self::from_leaves(&mut leaves)
    }

    fn visit_pages(&self, range: Range<usize>, f: &mut impl FnMut(&Page, Range<usize>)) {
        if range.is_empty() { return; }
        match &self.kind {
            Kind::Leaf(pages) => {
                let mut start = 0;
                for page in pages {
                    let end = start + page.len();
                    let a = start.max(range.start);
                    let b = end.min(range.end);
                    if a < b { f(page, a - start..b - start); }
                    if end >= range.end { break; }
                    start = end;
                }
            }
            Kind::Branch(left, right) => {
                if range.start < left.len {
                    left.visit_pages(range.start..range.end.min(left.len), f);
                }
                if range.end > left.len {
                    right.visit_pages(range.start.saturating_sub(left.len)..range.end - left.len, f);
                }
            }
        }
    }

    fn identity_at(&self, index: usize) -> Option<Identity> {
        if index >= self.len { return None; }
        if self.dense { return Some(self.min.advance(index)); }
        match &self.kind {
            Kind::Leaf(_) => {
                let (page, local) = self.locate(index)?;
                Some(page.first.advance(local))
            }
            Kind::Branch(left, right) => {
                if index < left.len { left.identity_at(index) } else { right.identity_at(index - left.len) }
            }
        }
    }

    fn resolve(&self, id: Identity, base: usize) -> Option<usize> {
        if id < self.min || id > self.max { return None; }
        if self.dense { return Some(base + self.min.local(id, self.len)?); }
        match &self.kind {
            Kind::Leaf(pages) => {
                let mut start = base;
                for page in pages {
                    if let Some(local) = page.first.local(id, page.len()) { return Some(start + local); }
                    start += page.len();
                }
                None
            }
            Kind::Branch(left, right) => left.resolve(id, base)
                .or_else(|| right.resolve(id, base + left.len)),
        }
    }

    // Slot compaction is an explicit maintenance operation. Preserve
    // occurrence identities even though the recyclable payload IDs move.
    fn relocate_slots(&self, relocate: impl Fn(usize) -> usize + Copy) -> Tree {
        match &self.kind {
            Kind::Leaf(pages) => Self::leaf(pages.iter().map(|page| {
                let ids: Arc<[usize]> = page.values().iter().copied().map(relocate).collect::<Vec<_>>().into();
                Page { range: 0..ids.len(), ids, first: page.first }
            }).collect()),
            Kind::Branch(left, right) => Self::branch(left.relocate_slots(relocate), right.relocate_slots(relocate)),
        }
    }
}

/// Endpoints and length are a boundary descriptor, not a proof that
/// every interior occurrence survived an arbitrary edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AccessSpan {
    first: Option<Identity>,
    last: Option<Identity>,
    len: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AccessLog {
    root: Option<Tree>,
    pending: Vec<usize>,
    first: Option<Identity>,
    // After rollback never reuse the identities of removed occurrences.
    truncated: bool,
}

impl AccessLog {
    fn sealed_len(&self) -> usize { self.root.as_ref().map_or(0, |root| root.len) }
    pub(super) fn len(&self) -> usize { self.sealed_len() + self.pending.len() }
    pub(super) fn is_empty(&self) -> bool { self.len() == 0 }

    fn prepare_append(&mut self) {
        if self.truncated { self.freeze(); }
        if self.first.is_none() { self.first = Some(Identity::fresh()); }
    }

    pub(super) fn push(&mut self, id: usize) {
        self.prepare_append();
        self.pending.push(id);
    }

    pub(super) fn extend(&mut self, ids: &[usize]) {
        if ids.is_empty() { return; }
        self.prepare_append();
        self.pending.extend_from_slice(ids);
    }

    pub(super) fn visit(&self, range: Range<usize>, mut f: impl FnMut(&[usize])) {
        debug_assert!(range.start <= range.end && range.end <= self.len());
        if range.is_empty() { return; }
        let sealed = self.sealed_len();
        if range.start < sealed {
            self.root.as_ref().unwrap().visit_pages(range.start..range.end.min(sealed),
                &mut |page, local| f(&page.values()[local]));
        }
        if range.end > sealed {
            f(&self.pending[range.start.saturating_sub(sealed)..range.end - sealed]);
        }
    }

    pub(super) fn freeze(&mut self) {
        if !self.pending.is_empty() {
            let first = self.first.take().expect("pending text occurrence");
            let pages = self.pending.chunks(PAGE_SIZE).enumerate().map(|(index, chunk)| Page {
                ids: Arc::from(chunk), range: 0..chunk.len(), first: first.advance(index * PAGE_SIZE),
            });
            let tail = Node::from_pages(pages);
            self.root = Node::concat(self.root.take(), tail);
            // Detached logs no longer need the original flat allocation.
            self.pending = Vec::new();
        }
        self.truncated = false;
    }

    pub(super) fn truncate(&mut self, len: usize) {
        if len >= self.len() { return; }
        let sealed = self.sealed_len();
        if len < sealed {
            self.root = self.root.as_ref().and_then(|root| Node::slice(root, 0..len));
            self.pending.clear();
        } else {
            self.pending.truncate(len - sealed);
        }
        if self.pending.is_empty() {
            self.first = None;
            self.truncated = false;
        } else {
            self.truncated = true;
        }
    }

    pub(super) fn clear(&mut self) {
        self.root = None;
        self.pending.clear();
        self.first = None;
        self.truncated = false;
    }

    pub(super) fn trim(&mut self, floor: usize, force: bool) {
        if force { self.pending.shrink_to(floor); }
        else { super::trim_vec_capacity(&mut self.pending, floor, super::LINE_LAYOUT_CACHE_TRIM_WATERMARK_MULTIPLIER); }
        // Sealed allocations are bounded immutable pages and leaves.
    }

    pub(super) fn append_shared(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(source.pending.is_empty() && self.pending.is_empty());
        debug_assert!(range.start <= range.end && range.end <= source.len());
        let selected = source.root.as_ref().and_then(|root| Node::slice(root, range));
        self.root = Node::concat(self.root.take(), selected);
    }

    // A replacement may be replayed more than once by a splice plan.
    // Allocate distinct logical identities while sharing its slot payload.
    pub(super) fn append_replacement(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(source.pending.is_empty() && self.pending.is_empty());
        debug_assert!(range.start <= range.end && range.end <= source.len());
        if range.is_empty() { return; }
        let mut first = Identity::fresh();
        let mut pages = Vec::new();
        source.root.as_ref().expect("frozen replacement").visit_pages(range, &mut |page, local| {
            let mut page = page.slice(local);
            page.first = first;
            first = first.advance(page.len());
            pages.push(page);
        });
        self.root = Node::concat(self.root.take(), Node::from_pages(pages.into_iter()));
    }

    pub(super) fn relocate_slots(&mut self, relocate: impl Fn(usize) -> usize + Copy) {
        self.root = self.root.as_ref().map(|root| root.relocate_slots(relocate));
        for id in &mut self.pending { *id = relocate(*id); }
    }

    #[allow(dead_code)] // Native phase descriptors will consume these boundaries.
    fn identity_at(&self, index: usize) -> Option<Identity> {
        if index >= self.len() { return None; }
        let sealed = self.sealed_len();
        if index >= sealed { return Some(self.first?.advance(index - sealed)); }
        self.root.as_ref()?.identity_at(index)
    }

    #[allow(dead_code)]
    fn resolve_identity(&self, id: Identity) -> Option<usize> {
        if let Some(first) = self.first
            && let Some(local) = first.local(id, self.pending.len())
        { return Some(self.sealed_len() + local); }
        self.root.as_ref()?.resolve(id, 0)
    }

    #[allow(dead_code)]
    pub(super) fn capture_span(&self, range: Range<usize>) -> Option<AccessSpan> {
        if range.start > range.end || range.end > self.len() { return None; }
        if range.is_empty() {
            let first = match range.start.checked_sub(1) {
                Some(index) => Some(self.identity_at(index)?),
                None => None,
            };
            return Some(AccessSpan { first, last: None, len: 0 });
        }
        Some(AccessSpan { first: Some(self.identity_at(range.start)?),
            last: Some(self.identity_at(range.end - 1)?), len: range.len() })
    }

    #[allow(dead_code)]
    pub(super) fn resolve_span(&self, span: AccessSpan) -> Option<Range<usize>> {
        if span.len == 0 {
            let index = match span.first {
                Some(id) => self.resolve_identity(id)?.checked_add(1)?,
                None => 0,
            };
            return Some(index..index);
        }
        let start = self.resolve_identity(span.first?)?;
        let end = self.resolve_identity(span.last?)?.checked_add(1)?;
        (end.checked_sub(start)? == span.len).then_some(start..end)
    }

    #[cfg(test)]
    pub(super) fn physical_page(&self, index: usize) -> Option<&Arc<[usize]>> {
        Some(&self.root.as_ref()?.locate(index)?.0.ids)
    }

    #[cfg(test)]
    fn to_vec(&self) -> Vec<usize> {
        let mut ids = Vec::with_capacity(self.len());
        self.visit(0..self.len(), |slice| ids.extend_from_slice(slice));
        ids
    }
}

#[cfg(test)]
impl PartialEq<Vec<usize>> for AccessLog {
    fn eq(&self, other: &Vec<usize>) -> bool { self.to_vec().as_slice() == other.as_slice() }
}

#[cfg(test)]
impl std::ops::Index<usize> for AccessLog {
    type Output = usize;
    fn index(&self, index: usize) -> &usize {
        let sealed = self.sealed_len();
        if index >= sealed { return &self.pending[index - sealed]; }
        let (page, local) = self.root.as_ref().unwrap().locate(index).unwrap();
        &page.values()[local]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_text_directory_adoption_and_cuts_preserve_occurrences() {
        let mut old = AccessLog::default();
        for i in 0..PAGE_SIZE * LEAF_LIMIT * 4 { old.push(i % 7); }
        let kept = old.capture_span(PAGE_SIZE..PAGE_SIZE + 3).unwrap();
        let deleted = old.capture_span(0..1).unwrap();
        old.freeze();
        let mut same = AccessLog::default();
        same.append_shared(&old, 0..old.len());
        assert!(Arc::ptr_eq(old.root.as_ref().unwrap(), same.root.as_ref().unwrap()));
        let mut next = AccessLog::default();
        next.append_shared(&old, 1..old.len());
        assert_eq!(next.resolve_span(kept), Some(PAGE_SIZE - 1..PAGE_SIZE + 2));
        assert!(next.resolve_span(deleted).is_none());
        assert!(Arc::ptr_eq(old.physical_page(PAGE_SIZE).unwrap(), next.physical_page(PAGE_SIZE - 1).unwrap()));
        let (_, old_right) = old.root.as_ref().unwrap().children();
        fn contains(node: &Tree, target: &Tree) -> bool {
            Arc::ptr_eq(node, target) || match &node.kind {
                Kind::Leaf(_) => false,
                Kind::Branch(left, right) => contains(left, target) || contains(right, target),
            }
        }
        assert!(contains(next.root.as_ref().unwrap(), old_right));
    }

    #[test]
    fn rollback_replacement_and_slot_relocation_never_recycle_occurrences() {
        let mut log = AccessLog::default();
        log.extend(&[4, 4, 9, 4]);
        let kept = log.capture_span(0..2).unwrap();
        let retired = log.capture_span(2..3).unwrap();
        log.truncate(2);
        log.extend(&[9, 4]);
        assert_eq!(log.resolve_span(kept), Some(0..2));
        assert!(log.resolve_span(retired).is_none());
        log.freeze();
        let mut next = AccessLog::default();
        next.append_shared(&log, 0..2);
        next.append_replacement(&log, 2..4);
        next.append_replacement(&log, 2..4);
        assert_ne!(next.capture_span(2..4), next.capture_span(4..6));
        assert!(next.resolve_span(log.capture_span(2..4).unwrap()).is_none());
        let span = next.capture_span(2..4).unwrap();
        next.relocate_slots(|id| id + 1);
        assert_eq!(next.resolve_span(span), Some(2..4));
        assert_eq!(next, vec![5, 5, 10, 5, 10, 5]);
        let anchor = next.capture_span(2..2).unwrap();
        assert_eq!(next.resolve_span(anchor), Some(2..2));
        next.truncate(1);
        assert!(next.resolve_span(anchor).is_none());
    }
}
