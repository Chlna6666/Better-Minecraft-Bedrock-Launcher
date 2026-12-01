//! Physical ownership of unique Frame records. Logical indices are projected
//! through a dynamic page-length owner tree; moving a descriptor never moves its records.
use super::RecordSplicePlan;
use collections::FxHashMap;
use std::{cell::{Cell, RefCell}, ops::{Index, IndexMut, Range}, sync::atomic::{AtomicU64, Ordering}};
use crate::window::view_retention::{BoundaryRecordProof, StructuralRecordProof};

const PAGE_BITS: u32 = 5;
const PAGE_SIZE: usize = 1 << PAGE_BITS;
const SLOT_MASK: u64 = (PAGE_SIZE - 1) as u64;
static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

fn next_page_id() -> u64 {
    let id = NEXT_PAGE.fetch_add(1, Ordering::Relaxed);
    assert!(id < (u64::MAX >> PAGE_BITS), "native record page identity exhausted");
    id
}

/// A slot in an owning page, not an absolute frame coordinate. Identities
/// are internal to the live record store; a replaced slot is re-registered
/// by its owner even when an equal-length edit preserves the allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RecordId(std::num::NonZeroU64);

impl RecordId {
    pub(crate) const AMBIGUOUS: Self = Self(std::num::NonZeroU64::MAX);

    pub(in crate::window) fn bits(self) -> u64 { self.0.get() }

    pub(in crate::window) fn from_bits(bits: u64) -> Option<Self> {
        let id = Self(std::num::NonZeroU64::new(bits)?);
        (id != Self::AMBIGUOUS).then_some(id)
    }

    fn new(page: u64, offset: usize) -> Self {
        debug_assert!(offset < PAGE_SIZE);
        Self(std::num::NonZeroU64::new((page << PAGE_BITS) | offset as u64).expect("nonzero page identity"))
    }
}

/// Relative record coordinates. Endpoint identities and length describe
/// the span; the owner transaction separately certifies its interior.
/// Empty checkpoints follow the preceding record or the stream start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordSpan {
    NonEmpty { first: RecordId, last: RecordId, len: usize },
    EmptyAfter(Option<RecordId>),
    #[cfg(test)]
    Fixture(Range<usize>),
}

impl RecordSpan {
    pub(crate) fn capture<T>(records: &RecordPages<T>, range: Range<usize>) -> Option<Self> {
        if !records.contains_range(&range) { return None; }
        if range.is_empty() {
            return Some(Self::EmptyAfter(match range.start.checked_sub(1) {
                Some(previous) => Some(records.identity(previous)?),
                None => None,
            }));
        }
        Some(Self::NonEmpty {
            first: records.identity(range.start)?,
            last: records.identity(range.end - 1)?,
            len: range.len(),
        })
    }

    pub(crate) fn resolve<T>(&self, records: &RecordPages<T>) -> Option<Range<usize>> {
        match self {
            Self::NonEmpty { first, last, len } => {
                let start = records.position(*first)?;
                let end = records.position(*last)?.checked_add(1)?;
                (end.checked_sub(start)? == *len && *len != 0).then_some(start..end)
            }
            Self::EmptyAfter(previous) => {
                let index = match previous {
                    Some(id) => records.position(*id)?.checked_add(1)?,
                    None => 0,
                };
                Some(index..index)
            }
            #[cfg(test)]
            Self::Fixture(range) => records.contains_range(range).then(|| range.clone()),
        }
    }

    /// An equal-length replacement can reuse physical IDs. Certify
    /// retained membership as well as the absence of a physical cut.
    pub(super) fn survives<T>(
        &self, records: &RecordPages<T>, target: &Range<usize>,
        plan: &RecordSplicePlan, owners: &RecordOwnerSplice<'_, T>,
    ) -> bool {
        let mapped = |id: RecordId| {
            let old = records.position(id)?;
            if owners.relocates_identity(old) { return None; }
            Some(plan.retained_range(old..old.checked_add(1)?)?.start)
        };
        match self {
            Self::NonEmpty { first, last, len } => {
                *len == target.len() && mapped(*first) == Some(target.start)
                    && mapped(*last).and_then(|last| last.checked_add(1)) == Some(target.end)
            }
            Self::EmptyAfter(previous) => {
                target.is_empty() && match previous {
                    Some(id) => mapped(*id).and_then(|index| index.checked_add(1)) == Some(target.start),
                    None => target.start == 0,
                }
            }
            #[cfg(test)]
            Self::Fixture(range) => range == target,
        }
    }
}

struct Page<T> {
    id: u64,
    records: Vec<T>,
}

// Zero is the null link. The globally unique page id is also the native
// directory key: rotations do not relocate identity entries.
type Link = u64;
const NIL: Link = 0;

struct PageNode<T> {
    records: Vec<T>,
    parent: Link,
    children: [Link; 2],
    subtree_len: usize,
    // Lazily certified only by detached boundary admission. This belongs
    // to the physical native owner node, not a parallel coordinate index.
    boundary_proof: RefCell<Option<Box<BoundaryRecordProof>>>,
    boundary_page: RefCell<Option<Box<BoundaryRecordProof>>>,
    // Native structural coverage is independent of text/phase admission.
    // A rotation invalidates the subtree, not its physical page proof.
    structural_page: RefCell<Option<Box<StructuralRecordProof>>>,
    structural_subtree: RefCell<Option<Box<StructuralRecordProof>>>,
}

// Deterministically mix monotonic ids into treap priorities. No RNG state
// or priority field is stored. Expected logarithmic height, not a hard bound.
fn priority(mut id: Link) -> u64 {
    id = (id ^ (id >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    id = (id ^ (id >> 27)).wrapping_mul(0x94d049bb133111eb);
    id ^ (id >> 31)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::window) struct StructuralTraversalWork {
    pub(in crate::window) certified_records: usize,
    pub(in crate::window) record_visits: usize,
    pub(in crate::window) subtree_checks: usize,
    pub(in crate::window) page_checks: usize,
}

pub(crate) struct RecordPages<T> {
    pages: FxHashMap<Link, PageNode<T>>,
    root: Link,
    tail: Link,
    // Only ancestors of the rightmost page can have stale weights.
    // Positional queries read left-subtree weights, which exclude that
    // page. Flush before changing tree topology, not on every append.
    tail_dirty: bool,
    spare: Vec<Vec<T>>,
    len: usize,
    live_capacity: usize,
    spare_capacity: usize,
    boundary_proof_count: Cell<usize>,
    structural_proof_count: Cell<usize>,
    #[cfg(test)]
    structural_work: Cell<StructuralTraversalWork>,
}

impl<T> Default for RecordPages<T> {
    fn default() -> Self {
        Self {
            pages: FxHashMap::default(), root: NIL, tail: NIL, tail_dirty: false, spare: Vec::new(),
            len: 0, live_capacity: 0, spare_capacity: 0, boundary_proof_count: Cell::new(0), structural_proof_count: Cell::new(0),
            #[cfg(test)]
            structural_work: Cell::new(StructuralTraversalWork::default()),
        }
    }
}

impl<T> RecordPages<T> {
    pub(crate) fn len(&self) -> usize { self.len }
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }

    fn weight(&self, id: Link) -> usize {
        if id == NIL { 0 } else { self.pages[&id].subtree_len }
    }

    fn parent(&mut self, id: Link, parent: Link) {
        if id != NIL { self.pages.get_mut(&id).expect("live node").parent = parent; }
    }

    fn set_child(&mut self, id: Link, side: usize, child: Link) {
        self.pages.get_mut(&id).expect("live node").children[side] = child;
        self.parent(child, id);
    }

    fn pull(&mut self, id: Link) {
        let node = &self.pages[&id];
        let len = node.records.len() + self.weight(node.children[0]) + self.weight(node.children[1]);
        let node = self.pages.get_mut(&id).unwrap();
        node.subtree_len = len;
        if node.boundary_proof.get_mut().take().is_some() {
            self.boundary_proof_count.set(self.boundary_proof_count.get() - 1);
        }
        if node.structural_subtree.get_mut().take().is_some() {
            self.structural_proof_count.set(self.structural_proof_count.get() - 1);
        }
    }

    fn pull_path(&mut self, mut id: Link) {
        while id != NIL {
            self.pull(id);
            id = self.pages[&id].parent;
        }
    }

    fn flush_tail(&mut self) {
        if self.tail_dirty {
            self.pull_path(self.tail);
            self.tail_dirty = false;
        }
    }

    // Split only at a certified page boundary. The two returned roots
    // are detached; all untouched nodes keep their original owners.
    fn split(&mut self, root: Link, index: usize) -> (Link, Link) {
        if root == NIL {
            assert_eq!(index, 0);
            return (NIL, NIL);
        }
        let node = &self.pages[&root];
        let [left, right] = node.children;
        let left_len = self.weight(left);
        let end = left_len + node.records.len();
        if index <= left_len {
            let (a, b) = self.split(left, index);
            self.set_child(root, 0, b);
            self.pull(root);
            self.parent(root, NIL);
            self.parent(a, NIL);
            (a, root)
        } else {
            assert!(index >= end, "split must be at a page boundary");
            let (a, b) = self.split(right, index - end);
            self.set_child(root, 1, a);
            self.pull(root);
            self.parent(root, NIL);
            self.parent(b, NIL);
            (root, b)
        }
    }

    fn merge(&mut self, left: Link, right: Link) -> Link {
        if left == NIL || right == NIL {
            let root = if left == NIL { right } else { left };
            self.parent(root, NIL);
            return root;
        }
        let root = if priority(left) < priority(right) {
            let tail = self.pages[&left].children[1];
            let child = self.merge(tail, right);
            self.set_child(left, 1, child);
            self.pull(left);
            left
        } else {
            let head = self.pages[&right].children[0];
            let child = self.merge(left, head);
            self.set_child(right, 0, child);
            self.pull(right);
            right
        };
        self.parent(root, NIL);
        root
    }

    fn locate(&self, mut index: usize) -> Option<(Link, usize)> {
        if index >= self.len { return None; }
        let mut id = self.root;
        while id != NIL {
            let node = &self.pages[&id];
            let left = self.weight(node.children[0]);
            if index < left {
                id = node.children[0];
            } else if index - left < node.records.len() {
                return Some((id, index - left));
            } else {
                index -= left + node.records.len();
                id = node.children[1];
            }
        }
        unreachable!("live length must resolve")
    }

    fn page_start(&self, mut id: Link) -> usize {
        let mut start = self.weight(self.pages[&id].children[0]);
        loop {
            let parent = self.pages[&id].parent;
            if parent == NIL { return start; }
            let node = &self.pages[&parent];
            if node.children[1] == id {
                start += self.weight(node.children[0]) + node.records.len();
            }
            id = parent;
        }
    }

    fn extreme(&self, mut id: Link, side: usize) -> Link {
        if id == NIL { return NIL; }
        loop {
            let next = self.pages[&id].children[side];
            if next == NIL { return id; }
            id = next;
        }
    }

    fn neighbor(&self, mut id: Link, side: usize) -> Link {
        let child = self.pages[&id].children[side];
        if child != NIL { return self.extreme(child, 1 - side); }
        loop {
            let parent = self.pages[&id].parent;
            if parent == NIL { return NIL; }
            if self.pages[&parent].children[1 - side] == id { return parent; }
            id = parent;
        }
    }

    pub(crate) fn identity(&self, index: usize) -> Option<RecordId> {
        let (id, offset) = self.locate(index)?;
        Some(RecordId::new(id, offset))
    }

    pub(crate) fn resolve(&self, identity: RecordId) -> Option<(usize, &T)> {
        if identity == RecordId::AMBIGUOUS { return None; }
        let bits = identity.0.get();
        let id = bits >> PAGE_BITS;
        let record = self.pages.get(&id)?.records.get((bits & SLOT_MASK) as usize)?;
        Some((self.page_start(id) + (bits & SLOT_MASK) as usize, record))
    }

    pub(crate) fn position(&self, identity: RecordId) -> Option<usize> {
        self.resolve(identity).map(|(position, _)| position)
    }

    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        let (id, offset) = self.locate(index)?;
        self.pages[&id].records.get(offset)
    }

    /// Direct mutation through an authenticated physical slot, without
    /// projecting its current rank through the owner tree first.
    pub(in crate::window) fn get_mut_by_identity(&mut self, identity: RecordId) -> Option<&mut T> {
        if identity == RecordId::AMBIGUOUS { return None; }
        let bits = identity.0.get();
        let id = bits >> PAGE_BITS;
        let offset = (bits & SLOT_MASK) as usize;
        if self.pages.get(&id)?.records.len() <= offset { return None; }
        self.invalidate_boundary_path(id);
        self.pages.get_mut(&id)?.records.get_mut(offset)
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        let (id, offset) = self.locate(index)?;
        self.invalidate_boundary_path(id);
        self.pages.get_mut(&id)?.records.get_mut(offset)
    }

    fn invalidate_boundary_path(&mut self, mut id: Link) {
        self.invalidate_structural_path(id);
        if self.boundary_proof_count.get() == 0 { return; }
        if let Some(node) = self.pages.get_mut(&id)
            && node.boundary_page.get_mut().take().is_some()
        {
            self.boundary_proof_count.set(self.boundary_proof_count.get() - 1);
        }
        while id != NIL {
            let node = self.pages.get_mut(&id).expect("native proof owner");
            // An existing parent proof always implies child proof presence.
            if node.boundary_proof.get_mut().take().is_none() { break; }
            self.boundary_proof_count.set(self.boundary_proof_count.get() - 1);
            id = node.parent;
        }
    }

    fn invalidate_structural_path(&mut self, mut id: Link) {
        if self.structural_proof_count.get() == 0 { return; }
        if let Some(node) = self.pages.get_mut(&id)
            && node.structural_page.get_mut().take().is_some()
        {
            self.structural_proof_count.set(self.structural_proof_count.get() - 1);
        }
        while id != NIL {
            let node = self.pages.get_mut(&id).expect("native structural owner");
            if node.structural_subtree.get_mut().take().is_none() { break; }
            self.structural_proof_count.set(self.structural_proof_count.get() - 1);
            id = node.parent;
        }
    }

    #[cfg(test)]
    fn clear_structural_proofs(&self) {
        if self.structural_proof_count.get() == 0 { return; }
        for node in self.pages.values() {
            node.structural_page.borrow_mut().take();
            node.structural_subtree.borrow_mut().take();
        }
        self.structural_proof_count.set(0);
    }

    fn certify_structure(
        &self, id: Link, base: usize,
        build: &mut impl FnMut(usize, &[T]) -> StructuralRecordProof,
        merge: &mut impl FnMut(&StructuralRecordProof, Option<&StructuralRecordProof>,
            Option<&StructuralRecordProof>, usize, usize) -> StructuralRecordProof,
    ) {
        if id == NIL { return; }
        let node = &self.pages[&id];
        if node.structural_subtree.borrow().is_some() { return; }
        let [left, right] = node.children;
        let left_len = self.weight(left);
        let start = base + left_len;
        self.certify_structure(left, base, build, merge);
        self.certify_structure(right, start + node.records.len(), build, merge);
        if node.structural_page.borrow().is_none() {
            #[cfg(test)]
            self.record_structural_work(|work| work.certified_records += node.records.len());
            *node.structural_page.borrow_mut() = Some(Box::new(build(start, &node.records)));
            self.structural_proof_count.set(self.structural_proof_count.get() + 1);
        }
        let page = node.structural_page.borrow();
        let left = self.pages.get(&left).map(|node| node.structural_subtree.borrow());
        let right = self.pages.get(&right).map(|node| node.structural_subtree.borrow());
        let proof = merge(page.as_deref().expect("native page proof"),
            left.as_deref().and_then(|proof| proof.as_deref()),
            right.as_deref().and_then(|proof| proof.as_deref()),
            left_len, node.records.len());
        *node.structural_subtree.borrow_mut() = Some(Box::new(proof));
        self.structural_proof_count.set(self.structural_proof_count.get() + 1);
    }

    fn visit_structural_node(
        &self, id: Link, range: Range<usize>, invalidate: bool,
        skip: &mut impl FnMut(Range<usize>, &StructuralRecordProof) -> bool,
        visit: &mut impl FnMut(usize, &T) -> Option<()>,
    ) -> Option<()> {
        if id == NIL { return Some(()); }
        let node = self.pages.get(&id)?;
        #[cfg(test)]
        self.record_structural_work(|work| work.subtree_checks += 1);
        if node.structural_subtree.borrow().as_deref().is_some_and(|proof| skip(range.clone(), proof)) {
            return Some(());
        }
        // Failed envelopes may include retired endpoints even when their
        // records are unchanged. Re-certify only these paths next time.
        if invalidate && node.structural_subtree.borrow_mut().take().is_some() {
            self.structural_proof_count.set(self.structural_proof_count.get() - 1);
        }
        let [left, right] = node.children;
        let start = range.start + self.weight(left);
        let end = start + node.records.len();
        self.visit_structural_node(left, range.start..start, invalidate, skip, visit)?;
        #[cfg(test)]
        self.record_structural_work(|work| work.page_checks += 1);
        if !node.structural_page.borrow().as_deref().is_some_and(|proof| skip(start..end, proof)) {
            if invalidate && node.structural_page.borrow_mut().take().is_some() {
                self.structural_proof_count.set(self.structural_proof_count.get() - 1);
            }
            for (offset, record) in node.records.iter().enumerate() {
                #[cfg(test)]
                self.record_structural_work(|work| work.record_visits += 1);
                visit(start + offset, record)?;
            }
        }
        self.visit_structural_node(right, end..range.end, invalidate, skip, visit)
    }

    /// Traverse the native owner tree, with an independent admission for
    /// each physical page on a descended path. The first pass is lazy;
    /// repeated structural transactions only rebuild invalidated paths.
    pub(in crate::window) fn visit_structure_proven(
        &self, invalidate: bool,
        mut build: impl FnMut(usize, &[T]) -> StructuralRecordProof,
        mut merge: impl FnMut(&StructuralRecordProof, Option<&StructuralRecordProof>,
            Option<&StructuralRecordProof>, usize, usize) -> StructuralRecordProof,
        mut skip: impl FnMut(Range<usize>, &StructuralRecordProof) -> bool,
        mut visit: impl FnMut(usize, &T) -> Option<()>,
    ) -> Option<()> {
        #[cfg(test)]
        self.structural_work.set(StructuralTraversalWork::default());
        self.certify_structure(self.root, 0, &mut build, &mut merge);
        self.visit_structural_node(self.root, 0..self.len, invalidate, &mut skip, &mut visit)
    }

    #[cfg(test)]
    fn record_structural_work(&self, update: impl FnOnce(&mut StructuralTraversalWork)) {
        let mut work = self.structural_work.get();
        update(&mut work);
        self.structural_work.set(work);
    }

    #[cfg(test)]
    pub(in crate::window) fn structural_work(&self) -> StructuralTraversalWork {
        self.structural_work.get()
    }

    pub(in crate::window) fn clear_boundary_proofs(&self) {
        if self.boundary_proof_count.get() == 0 { return; }
        for node in self.pages.values() {
            node.boundary_proof.borrow_mut().take();
            node.boundary_page.borrow_mut().take();
        }
        self.boundary_proof_count.set(0);
    }

    fn certify_boundary_node(
        &self, id: Link,
        build: &mut impl FnMut(&[T], Option<&BoundaryRecordProof>, Option<&BoundaryRecordProof>) -> BoundaryRecordProof,
    ) {
        if id == NIL { return; }
        let node = &self.pages[&id];
        if node.boundary_proof.borrow().is_some() { return; }
        let [left, right] = node.children;
        self.certify_boundary_node(left, build);
        self.certify_boundary_node(right, build);
        // Certify the physical page independently. Rebuilding an
        // invalidated subtree combines existing relative envelopes;
        // it does not resolve the stable records on the descent path.
        if node.boundary_page.borrow().is_none() {
            *node.boundary_page.borrow_mut() = Some(Box::new(build(&node.records, None, None)));
            self.boundary_proof_count.set(self.boundary_proof_count.get() + 1);
        }
        let page = node.boundary_page.borrow();
        let left = self.pages.get(&left).map(|node| node.boundary_proof.borrow());
        let right = self.pages.get(&right).map(|node| node.boundary_proof.borrow());
        let left = left.as_deref().and_then(|proof| proof.as_deref());
        let right = right.as_deref().and_then(|proof| proof.as_deref());
        // The builders merge unordered coverage envelopes, not the
        // ordering of the owned records. Empty slices perform no record work.
        let combined = build(&[], page.as_deref(), left);
        let proof = if right.is_some() { build(&[], Some(&combined), right) } else { combined };
        *node.boundary_proof.borrow_mut() = Some(Box::new(proof));
        self.boundary_proof_count.set(self.boundary_proof_count.get() + 1);
    }

    fn visit_boundary_node(
        &self, id: Link, base: usize,
        skip: &mut impl FnMut(&BoundaryRecordProof) -> bool,
        visit: &mut impl FnMut(usize, &T) -> Option<()>,
    ) -> Option<()> {
        if id == NIL { return Some(()); }
        let node = self.pages.get(&id)?;
        if node.boundary_proof.borrow().as_deref().is_some_and(&mut *skip) {
            return Some(());
        }
        // The envelope may cross an edit even if none of its individual
        // records changes. Do not carry a failed aggregate into publication.
        if node.boundary_proof.borrow_mut().take().is_some() {
            self.boundary_proof_count.set(self.boundary_proof_count.get() - 1);
        }
        let [left, right] = node.children;
        self.visit_boundary_node(left, base, skip, visit)?;
        let start = base.checked_add(self.weight(left))?;
        if !node.boundary_page.borrow().as_deref().is_some_and(&mut *skip) {
            if node.boundary_page.borrow_mut().take().is_some() {
                self.boundary_proof_count.set(self.boundary_proof_count.get() - 1);
            }
            for (offset, record) in node.records.iter().enumerate() {
                visit(start.checked_add(offset)?, record)?;
            }
        }
        self.visit_boundary_node(right, start.checked_add(node.records.len())?, skip, visit)
    }

    /// Prune native ownership subtrees before visiting their records.
    /// The initial certification is lazy; subsequent transactions rebuild
    /// only invalidated native paths and bounded physical pages.
    pub(in crate::window) fn visit_boundary_proven(
        &self,
        mut build: impl FnMut(&[T], Option<&BoundaryRecordProof>, Option<&BoundaryRecordProof>) -> BoundaryRecordProof,
        mut skip: impl FnMut(&BoundaryRecordProof) -> bool,
        mut visit: impl FnMut(usize, &T) -> Option<()>,
    ) -> Option<()> {
        self.certify_boundary_node(self.root, &mut build);
        self.visit_boundary_node(self.root, 0, &mut skip, &mut visit)
    }

    pub(crate) fn contains_range(&self, range: &Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len
    }

    pub(crate) fn range(&self, range: Range<usize>) -> impl Iterator<Item = &T> {
        assert!(self.contains_range(&range));
        let (first, offset) = if range.is_empty() { (NIL, 0) } else {
            self.locate(range.start).expect("valid range")
        };
        std::iter::successors((first != NIL).then_some(first), move |&id| {
            let next = self.neighbor(id, 1);
            (next != NIL).then_some(next)
        }).flat_map(move |id| self.pages[&id].records.iter()).skip(offset).take(range.len())
    }

    /// Visit a bounded native range backwards with one directory seek.
    /// Walk adjacent physical pages instead of resolving every rank
    /// from the root, without building a reverse occurrence index.
    pub(in crate::window) fn range_rev(&self, range: Range<usize>) -> impl Iterator<Item = &T> {
        assert!(self.contains_range(&range));
        let (last, skip) = if range.is_empty() {
            (NIL, 0)
        } else {
            let (id, offset) = self.locate(range.end - 1).expect("valid range");
            (id, self.pages[&id].records.len() - offset - 1)
        };
        std::iter::successors((last != NIL).then_some(last), move |&id| {
            let previous = self.neighbor(id, 0);
            (previous != NIL).then_some(previous)
        }).flat_map(move |id| self.pages[&id].records.iter().rev()).skip(skip).take(range.len())
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        PageIter {
            store: self, front: self.extreme(self.root, 0), back: self.tail,
            remaining: self.pages.len(),
        }.flat_map(|node| node.records.iter())
    }

    /// Refresh payloads in rank order while preserving physical owners.
    /// Seek once, then walk only the intersecting native pages.
    pub(in crate::window) fn refresh_range(
        &mut self, range: Range<usize>, values: &mut [T], mut refresh: impl FnMut(&mut T, &mut T),
    ) {
        assert!(self.contains_range(&range) && range.len() == values.len());
        if range.is_empty() { return; }
        let (mut page, mut offset) = self.locate(range.start).expect("live record range");
        let mut cursor = 0;
        while cursor < values.len() {
            self.invalidate_boundary_path(page);
            let records = &mut self.pages.get_mut(&page).expect("live page").records;
            let count = (records.len() - offset).min(values.len() - cursor);
            for (old, new) in records[offset..offset + count].iter_mut()
                .zip(&mut values[cursor..cursor + count])
            {
                refresh(old, new);
            }
            cursor += count;
            if cursor < values.len() { page = self.neighbor(page, 1); offset = 0; }
        }
    }

    // Only order-independent invalidation may use this API. Borrow the
    // native owners directly rather than constructing a mutable order cache.
    #[cfg(test)]
    pub(crate) fn iter_mut_unordered(&mut self) -> impl Iterator<Item = &mut T> {
        self.clear_boundary_proofs();
        self.clear_structural_proofs();
        self.pages.values_mut().flat_map(|node| node.records.iter_mut())
    }

    /// Mutate only non-coordinate metadata. The predicate may prune
    /// already certified subtrees; missing proofs are never created here.
    /// Do not change identities, owner routes or retained phase ranges.
    pub(in crate::window) fn visit_boundary_metadata_mut(
        &mut self,
        mut skip: impl FnMut(&BoundaryRecordProof) -> bool,
        mut visit: impl FnMut(&mut T),
    ) {
        fn walk<T>(
            store: &mut RecordPages<T>, id: Link,
            skip: &mut impl FnMut(&BoundaryRecordProof) -> bool,
            visit: &mut impl FnMut(&mut T),
        ) {
            if id == NIL { return; }
            let node = &store.pages[&id];
            if node.boundary_proof.borrow().as_deref().is_some_and(&mut *skip) { return; }
            let [left, right] = node.children;
            walk(store, left, skip, visit);
            let skip_page = store.pages[&id].boundary_page.borrow().as_deref().is_some_and(&mut *skip);
            if !skip_page {
                for record in &mut store.pages.get_mut(&id).expect("live owner").records {
                    visit(record);
                }
            }
            walk(store, right, skip, visit);
        }
        let root = self.root;
        walk(self, root, &mut skip, &mut visit);
    }

    fn insert_page(&mut self, index: usize, page: Page<T>) {
        assert!(index <= self.len && !page.records.is_empty());
        let id = page.id;
        let len = page.records.len();
        let capacity = page.records.capacity();
        self.flush_tail();
        let root = self.root;
        let append = index == self.len;
        let (left, right) = if append { (root, NIL) } else { self.split(root, index) };
        let previous = self.pages.insert(id, PageNode {
            records: page.records, parent: NIL, children: [NIL; 2], subtree_len: len,
            boundary_proof: RefCell::default(), boundary_page: RefCell::default(),
            structural_page: RefCell::default(), structural_subtree: RefCell::default(),
        });
        assert!(previous.is_none(), "duplicate native page id");
        let head = self.merge(left, id);
        self.root = self.merge(head, right);
        if append { self.tail = id; }
        self.len += len;
        self.live_capacity += capacity;
    }

    fn remove_page(&mut self, id: Link) -> Page<T> {
        self.flush_tail();
        if self.tail == id { self.tail = self.neighbor(id, 0); }
        let node = &self.pages[&id];
        let parent = node.parent;
        let [left, right] = node.children;
        let merged = self.merge(left, right);
        if parent == NIL {
            self.root = merged;
        } else {
            let side = if self.pages[&parent].children[1] == id { 1 } else { 0 };
            self.set_child(parent, side, merged);
            self.pull_path(parent);
        }
        let node = self.pages.remove(&id).expect("live page");
        let phase = node.boundary_proof.borrow().is_some() as usize
            + node.boundary_page.borrow().is_some() as usize;
        self.boundary_proof_count.set(self.boundary_proof_count.get() - phase);
        let structural = node.structural_page.borrow().is_some() as usize
            + node.structural_subtree.borrow().is_some() as usize;
        self.structural_proof_count.set(self.structural_proof_count.get() - structural);
        self.len -= node.records.len();
        self.live_capacity -= node.records.capacity();
        Page { id, records: node.records }
    }

    fn push_page(&mut self, page: Page<T>) {
        if !page.records.is_empty() { self.insert_page(self.len, page); }
    }

    pub(crate) fn push(&mut self, record: T) {
        let tail = self.tail;
        if let Some(node) = self.pages.get_mut(&tail)
            && node.records.len() < PAGE_SIZE
            && node.records.len() < node.records.capacity()
        {
            let had_proof = node.boundary_proof.get_mut().is_some() || node.boundary_page.get_mut().is_some()
                || node.structural_page.get_mut().is_some() || node.structural_subtree.get_mut().is_some();
            node.records.push(record);
            if had_proof { self.invalidate_boundary_path(tail); }
            self.len += 1;
            self.tail_dirty = true;
            return;
        }
        let mut records = match self.spare.pop() {
            Some(records) => {
                self.spare_capacity -= records.capacity();
                records
            }
            None => Vec::with_capacity(PAGE_SIZE),
        };
        records.push(record);
        self.push_page(Page { id: next_page_id(), records });
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len == 0 {
            self.clear();
            return;
        }
        if len >= self.len { return; }
        while self.len > len {
            let tail = self.tail;
            let count = self.pages[&tail].records.len();
            if self.len - count < len {
                let removed = self.len - len;
                self.invalidate_boundary_path(tail);
                self.pages.get_mut(&tail).unwrap().records.truncate(count - removed);
                self.len = len;
                self.tail_dirty = true;
                break;
            }
            let mut records = self.remove_page(tail).records;
            records.clear();
            if records.capacity() >= PAGE_SIZE {
                self.spare_capacity += records.capacity();
                self.spare.push(records);
            }
        }
    }

    /// Retire all owners in the same reverse page order as truncation,
    /// without rebalancing or refreshing aggregates for a dying tree.
    /// Keep the native hash allocation and reusable construction pages.
    pub(crate) fn clear(&mut self) {
        if self.root == NIL { return; }
        // Reserve the recycling table before detaching any owners.
        // Traversal removes each descriptor exactly once.
        self.spare.reserve(self.pages.len());
        let root = self.root;
        self.clear_subtree(root);
        self.root = NIL;
        self.tail = NIL;
        self.tail_dirty = false;
        self.len = 0;
        self.live_capacity = 0;
        self.boundary_proof_count.set(0);
        self.structural_proof_count.set(0);
        debug_assert!(self.pages.is_empty());
    }

    fn clear_subtree(&mut self, id: Link) {
        if id == NIL { return; }
        let [left, right] = self.pages[&id].children;
        self.clear_subtree(right);
        let mut records = self.pages.remove(&id).expect("live retiring page").records;
        records.clear();
        if records.capacity() >= PAGE_SIZE {
            self.spare_capacity += records.capacity();
            self.spare.push(records);
        }
        self.clear_subtree(left);
    }

    pub(crate) fn capacity(&self) -> usize {
        self.live_capacity + self.spare_capacity
    }

    pub(in crate::window) fn retained_inline_bytes(&self) -> usize {
        self.capacity().saturating_mul(std::mem::size_of::<T>())
            .saturating_add(self.pages.capacity().saturating_mul(std::mem::size_of::<(Link, PageNode<T>)>()))
            .saturating_add(self.spare.capacity().saturating_mul(std::mem::size_of::<Vec<T>>()))
            .saturating_add(self.boundary_proof_count.get().saturating_mul(std::mem::size_of::<BoundaryRecordProof>()))
            .saturating_add(self.structural_proof_count.get().saturating_mul(std::mem::size_of::<StructuralRecordProof>()))
    }

    // Rehashing can move descriptors, never the owned record allocations
    // or the globally unique links used to address them.
    pub(crate) fn shrink_to(&mut self, floor: usize) {
        let mut capacity = self.capacity();
        while let Some(last) = self.spare.last() {
            if capacity.saturating_sub(last.capacity()) < floor { break; }
            let released = self.spare.pop().unwrap().capacity();
            self.spare_capacity -= released;
            capacity -= released;
        }
        self.pages.shrink_to_fit();
        self.spare.shrink_to_fit();
    }

    pub(crate) fn trim(&mut self, floor: usize, multiplier: usize) {
        let target = floor.max(self.len);
        if self.capacity() > target.saturating_mul(multiplier) {
            self.shrink_to(target);
        }
    }
}

struct PageIter<'a, T> {
    store: &'a RecordPages<T>,
    front: Link,
    back: Link,
    remaining: usize,
}

impl<'a, T> Iterator for PageIter<'a, T> {
    type Item = &'a PageNode<T>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let id = self.front;
        self.front = self.store.neighbor(id, 1);
        self.remaining -= 1;
        Some(&self.store.pages[&id])
    }
}

impl<T> DoubleEndedIterator for PageIter<'_, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        let id = self.back;
        self.back = self.store.neighbor(id, 0);
        self.remaining -= 1;
        Some(&self.store.pages[&id])
    }
}

impl<T> Index<usize> for RecordPages<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T { self.get(index).expect("native record index") }
}

impl<T> IndexMut<usize> for RecordPages<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.get_mut(index).expect("native record index")
    }
}

impl<T> Extend<T> for RecordPages<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for record in iter { self.push(record); }
    }
}

impl<T> FromIterator<T> for RecordPages<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut result = Self::default();
        result.extend(iter);
        result
    }
}

struct Transfer<T> {
    replacement: bool,
    retired: bool,
    page: Link,
    source_start: usize,
    len: usize,
    // Retired transfers use the destination checkpoint without consuming
    // any target ranks. All transfer checkpoints remain monotonic.
    target: usize,
    destination_page: Link,
    // None transfers an entire physical page.
    cut: Option<Vec<T>>,
}

/// Prepare only cut or retired old pages and entering scratch ranges.
/// Whole retained pages are skipped by a pair of native tree seeks.
fn prepare_range<T>(
    source: &RecordPages<T>, range: Range<usize>, replacement: bool,
    target: usize, retired: bool, transfers: &mut Vec<Transfer<T>>,
) -> Option<()> {
    let mut cursor = range.start;
    while cursor < range.end {
        let (page, offset) = source.locate(cursor)?;
        let count = source.pages.get(&page)?.records.len();
        let len = (count - offset).min(range.end - cursor);
        let whole = offset == 0 && len == count;
        if whole && !replacement && !retired {
            // Jump over the entire stable run, retaining at most the
            // partial right boundary for physical cutting.
            let (last, local) = source.locate(range.end - 1)?;
            let last_count = source.pages.get(&last)?.records.len();
            cursor = if local + 1 == last_count { range.end } else { range.end - local - 1 };
            continue;
        }
        let cut = if whole { None } else {
            let mut records = Vec::new();
            records.try_reserve_exact(len).ok()?;
            Some(records)
        };
        let destination = if retired { target } else { target.checked_add(cursor - range.start)? };
        transfers.try_reserve(1).ok()?;
        // Allocate cut identities during admission, not publication.
        // Abandoned candidates only consume unused monotonic IDs.
        let destination_page = if cut.is_some() { next_page_id() } else { page };
        transfers.push(Transfer { replacement, retired, page, source_start: cursor, len,
            target: destination, destination_page, cut });
        cursor += len;
    }
    Some(())
}

struct Source<T> {
    pages: std::vec::IntoIter<Page<T>>,
    cut: Option<std::vec::IntoIter<T>>,
}

impl<T> Source<T> {
    fn transfer(&mut self, transfer: Transfer<T>) -> Page<T> {
        if let Some(mut records) = transfer.cut {
            if self.cut.is_none() {
                let page = self.pages.next().expect("prepared page");
                assert_eq!(page.id, transfer.page);
                self.cut = Some(page.records.into_iter());
            }
            let source = self.cut.as_mut().unwrap();
            records.extend(source.by_ref().take(transfer.len));
            assert_eq!(records.len(), transfer.len);
            if source.len() == 0 { self.cut = None; }
            Page { id: transfer.destination_page, records }
        } else {
            assert!(self.cut.is_none());
            let page = self.pages.next().expect("prepared whole page");
            assert_eq!(page.id, transfer.page);
            assert_eq!(page.records.len(), transfer.len);
            page
        }
    }
}

/// Preparation never changes live record ownership. Only affected pages
/// enter scratch; stable runs are not enumerated, detached or registered.
pub(in crate::window) struct RecordOwnerSplice<'a, T> {
    plan: &'a RecordSplicePlan,
    in_place: bool,
    transfers: Vec<Transfer<T>>,
    old_ids: Vec<Link>,
    replacement_ids: Vec<Link>,
    old_scratch: Vec<Page<T>>,
    replacement_scratch: Vec<Page<T>>,
    relocated: Vec<Range<usize>>,
    retired: RecordPages<T>,
}

impl<'a, T> RecordOwnerSplice<'a, T> {
    pub(in crate::window) fn prepare(
        plan: &'a RecordSplicePlan, old: &mut RecordPages<T>, replacement: &RecordPages<T>,
    ) -> Option<Self> {
        if !plan.can_move_owners(old.len(), replacement.len()) { return None; }
        let in_place = plan.edits.iter().all(|edit| edit.old.len() == edit.replacement.len());
        let mut result = Self {
            plan, in_place, transfers: Vec::new(), old_ids: Vec::new(), replacement_ids: Vec::new(),
            old_scratch: Vec::new(), replacement_scratch: Vec::new(), relocated: Vec::new(),
            retired: RecordPages::default(),
        };
        if in_place { return Some(result); }
        let mut old_cursor = 0;
        let mut replacement_cursor = 0;
        let mut target = 0usize;
        for edit in &plan.edits {
            prepare_range(old, old_cursor..edit.old.start, false, target, false, &mut result.transfers)?;
            target = target.checked_add(edit.old.start - old_cursor)?;
            prepare_range(old, edit.old.clone(), false, target, true, &mut result.transfers)?;
            old_cursor = edit.old.end;
            // Empty replacement checkpoints need not be monotonic and
            // do not consume any scratch owners.
            if !edit.replacement.is_empty() {
                prepare_range(replacement, replacement_cursor..edit.replacement.start, true, target, true, &mut result.transfers)?;
                prepare_range(replacement, edit.replacement.clone(), true, target, false, &mut result.transfers)?;
                replacement_cursor = edit.replacement.end;
                target = target.checked_add(edit.replacement.len())?;
            }
        }
        prepare_range(old, old_cursor..old.len(), false, target, false, &mut result.transfers)?;
        prepare_range(replacement, replacement_cursor..replacement.len(), true, plan.len(), true, &mut result.transfers)?;
        let mut retired_count = 0;
        let mut adopted_count = 0;
        for transfer in &result.transfers {
            let ids = if transfer.replacement { &mut result.replacement_ids } else { &mut result.old_ids };
            if ids.last() != Some(&transfer.page) {
                ids.try_reserve(1).ok()?;
                ids.push(transfer.page);
            }
            if transfer.retired {
                retired_count += 1;
            } else {
                adopted_count += 1;
                if !transfer.replacement && transfer.cut.is_some() {
                    result.relocated.try_reserve(1).ok()?;
                    result.relocated.push(transfer.source_start..transfer.source_start + transfer.len);
                }
            }
        }
        // Overreserve against the pre-removal map so publication does not
        // allocate, even if hash-table deletion leaves tombstones.
        old.pages.try_reserve(adopted_count).ok()?;
        result.retired.pages.try_reserve(retired_count).ok()?;
        result.old_scratch.try_reserve_exact(result.old_ids.len()).ok()?;
        result.replacement_scratch.try_reserve_exact(result.replacement_ids.len()).ok()?;
        Some(result)
    }

    /// Identity of a destination slot before any owner is moved. Sparse
    /// cut/entering transfers already own their exact future page IDs.
    /// Untouched pages resolve through the inverse splice, never an
    /// additional rank-to-identity table. Equal-length edits retain
    /// physical slot IDs; this is not a proof of retained logical content.
    pub(in crate::window) fn destination_identity(
        &self, old: &RecordPages<T>, position: usize,
    ) -> Option<RecordId> {
        if position >= self.plan.len() { return None; }
        if self.in_place { return old.identity(position); }
        let at = self.transfers.partition_point(|transfer| transfer.target <= position);
        if let Some(transfer) = at.checked_sub(1).and_then(|index| self.transfers.get(index)) {
            let offset = position.checked_sub(transfer.target)?;
            if !transfer.retired && offset < transfer.len {
                return Some(RecordId::new(transfer.destination_page, offset));
            }
        }
        let next = self.plan.edits.partition_point(|edit| edit.target.end <= position);
        if self.plan.edits.get(next).is_some_and(|edit| edit.target.start <= position) {
            // Every entering record must belong to an adopted transfer.
            return None;
        }
        let (old_base, target_base) = next.checked_sub(1).map_or((0, 0), |index| {
            let edit = &self.plan.edits[index];
            (edit.old.end, edit.target.end)
        });
        old.identity(old_base.checked_add(position.checked_sub(target_base)?)?)
    }

    /// Retained positions that belong to physically cut pages must be
    /// registered again; complete stable pages keep their native IDs.
    pub(in crate::window) fn preserves_identities(&self, range: Range<usize>) -> bool {
        let index = self.relocated.partition_point(|cut| cut.end <= range.start);
        !self.relocated.get(index).is_some_and(|cut| cut.start < range.end)
    }

    /// Borrow only physical cuts intersecting the requested source run.
    pub(in crate::window) fn relocated_ranges(&self, range: Range<usize>) -> impl Iterator<Item = &Range<usize>> {
        let first = self.relocated.partition_point(|cut| cut.end <= range.start);
        self.relocated[first..].iter().take_while(move |cut| cut.start < range.end)
    }

    pub(in crate::window) fn relocates_identity(&self, old_position: usize) -> bool {
        let index = self.relocated.partition_point(|range| range.end <= old_position);
        self.relocated.get(index).is_some_and(|range| range.contains(&old_position))
    }

    pub(in crate::window) fn adopt(
        mut self, old: &mut RecordPages<T>, replacement: &mut RecordPages<T>,
    ) -> RecordPages<T> {
        assert!(self.plan.can_move_owners(old.len(), replacement.len()));
        if self.in_place {
            for edit in &self.plan.edits {
                for (old_index, new_index) in edit.old.clone().zip(edit.replacement.clone()) {
                    std::mem::swap(&mut old[old_index], &mut replacement[new_index]);
                }
            }
            return std::mem::take(replacement);
        }
        // Remove affected old pages before inserting any new positions.
        // Remaining pages already have their final relative order.
        for id in self.old_ids { self.old_scratch.push(old.remove_page(id)); }
        for id in self.replacement_ids { self.replacement_scratch.push(replacement.remove_page(id)); }
        let mut old_source = Source { pages: self.old_scratch.into_iter(), cut: None };
        let mut new_source = Source { pages: self.replacement_scratch.into_iter(), cut: None };
        for transfer in self.transfers {
            let source = if transfer.replacement { &mut new_source } else { &mut old_source };
            let target = transfer.target;
            let retired = transfer.retired;
            let page = source.transfer(transfer);
            if retired {
                self.retired.push_page(page);
            } else {
                old.insert_page(target, page);
            }
        }
        assert!(old_source.cut.is_none() && old_source.pages.len() == 0);
        assert!(new_source.cut.is_none() && new_source.pages.len() == 0);
        debug_assert!(replacement.is_empty());
        debug_assert_eq!(old.len(), self.plan.len());
        self.retired
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct Owner(usize, Rc<Cell<usize>>);
    impl Drop for Owner {
        fn drop(&mut self) { self.1.set(self.1.get() + 1); }
    }

    fn assert_capacity<T>(records: &RecordPages<T>) {
        fn validate<T>(store: &RecordPages<T>, id: Link, parent: Link, count: &mut usize) -> usize {
            if id == NIL { return 0; }
            *count += 1;
            assert!(*count <= store.pages.len(), "acyclic owner tree");
            let node = &store.pages[&id];
            assert_eq!(node.parent, parent);
            assert!(!node.records.is_empty());
            for child in node.children {
                assert!(child == NIL || priority(id) < priority(child));
            }
            // A dirty tail's published aggregate describes the previous
            // length, while its owned records already have the new length.
            let own = if store.tail_dirty && id == store.tail {
                node.subtree_len - store.weight(node.children[0])
            } else { node.records.len() };
            let len = own + validate(store, node.children[0], id, count)
                + validate(store, node.children[1], id, count);
            assert_eq!(node.subtree_len, len);
            len
        }
        let mut count = 0;
        assert_eq!(records.tail, records.extreme(records.root, 1));
        let published = validate(records, records.root, NIL, &mut count);
        let actual = if records.tail_dirty {
            let tail = &records.pages[&records.tail];
            let old_len = tail.subtree_len - records.weight(tail.children[0]);
            published - old_len + tail.records.len()
        } else { published };
        assert_eq!(actual, records.len());
        assert_eq!(count, records.pages.len());
        for i in 0..records.len() {
            let id = records.identity(i).unwrap();
            assert_eq!(records.position(id), Some(i));
        }
        assert_eq!(records.capacity(), records.pages.values()
            .map(|page| page.records.capacity()).chain(records.spare.iter().map(Vec::capacity))
            .sum::<usize>());
    }

    #[test]
    fn tail_growth_and_shrink_do_not_touch_tree_until_topology_changes() {
        let mut records: RecordPages<_> = (0..65).collect();
        let tail = records.tail;
        let published = records.pages[&records.root].subtree_len;
        let weights: FxHashMap<_, _> = records.pages.iter()
            .map(|(&id, node)| (id, node.subtree_len)).collect();
        for value in 65..85 {
            records.push(value);
            assert_eq!(records.tail, tail);
            assert_eq!(records.get(value as usize), Some(&value));
        }
        assert!(records.tail_dirty);
        assert_eq!(records.pages[&records.root].subtree_len, published);
        assert!(records.pages.iter().all(|(&id, node)| weights[&id] == node.subtree_len));
        assert_capacity(&records);
        records.truncate(71);
        assert_capacity(&records);
        let id = next_page_id();
        records.insert_page(32, Page { id, records: vec![-1] });
        assert!(!records.tail_dirty);
        assert_eq!(records.pages[&records.root].subtree_len, records.len());
        assert_eq!(records.get(32), Some(&-1));
        assert_capacity(&records);
        assert_eq!(records.remove_page(id).records, vec![-1]);
        assert_eq!(records.iter().copied().collect::<Vec<_>>(), (0..71).collect::<Vec<_>>());
        assert_capacity(&records);
    }

    #[test]
    fn bulk_clear_recycles_pages_and_preserves_reverse_page_retirement() {
        struct OrderedDrop(usize, Rc<std::cell::RefCell<Vec<usize>>>);
        impl Drop for OrderedDrop {
            fn drop(&mut self) { self.1.borrow_mut().push(self.0); }
        }
        let drops = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut records: RecordPages<_> = (0..100).map(|i| OrderedDrop(i, drops.clone())).collect();
        let first = records.identity(0).unwrap();
        let capacity = records.capacity();
        assert!(records.tail_dirty);
        records.truncate(0);
        let expected: Vec<_> = (96..100).chain(64..96).chain(32..64).chain(0..32).collect();
        // Page retirement order is preserved; element drop order inside a
        // Vec is not part of its contract.
        let observed = drops.borrow();
        let mut cursor = 0;
        for count in [4, 32, 32, 32] {
            let mut page = observed[cursor..cursor + count].to_vec();
            page.sort_unstable();
            assert_eq!(page, expected[cursor..cursor + count]);
            cursor += count;
        }
        assert_eq!(observed.len(), expected.len());
        drop(observed);
        assert_eq!(records.root, NIL);
        assert_eq!(records.tail, NIL);
        assert!(!records.tail_dirty);
        assert_eq!(records.capacity(), capacity);
        assert_eq!(records.position(first), None);
        assert_capacity(&records);
        records.push(OrderedDrop(100, drops.clone()));
        assert_ne!(records.identity(0), Some(first));
        assert_capacity(&records);
    }

    #[test]
    fn dynamic_page_insertion_and_removal_preserve_all_unrelated_owners() {
        let mut records: RecordPages<_> = (0..4096).collect();
        let ids: Vec<_> = (0..4096).map(|i| records.identity(i).unwrap()).collect();
        let addresses: Vec<_> = records.iter().map(|value| value as *const i32).collect();
        let id = next_page_id();
        records.insert_page(2048, Page { id, records: vec![-1, -2, -3] });
        assert_capacity(&records);
        for i in 0..4096 {
            let position = i + if i >= 2048 { 3 } else { 0 };
            assert_eq!(records.position(ids[i]), Some(position));
            assert_eq!(&records[position] as *const i32, addresses[i]);
        }
        assert_eq!(records.range(2046..2053).copied().collect::<Vec<_>>(),
            vec![2046, 2047, -1, -2, -3, 2048, 2049]);
        assert_eq!(records.iter().rev().next(), Some(&4095));
        assert_eq!(records.remove_page(id).records, vec![-1, -2, -3]);
        assert_eq!(records.iter().copied().collect::<Vec<_>>(), (0..4096).collect::<Vec<_>>());
        assert_capacity(&records);
    }

    #[test]
    fn relative_record_spans_skip_stable_suffix_and_reanchor_cut_pages() {
        let mut old: RecordPages<_> = (0..160).collect();
        let mut new: RecordPages<_> = (200..205).collect();
        let stable = RecordSpan::capture(&old, 100..110).unwrap();
        let empty = RecordSpan::capture(&old, 100..100).unwrap();
        let cut = RecordSpan::capture(&old, 35..40).unwrap();
        let start = RecordSpan::capture(&old, 0..0).unwrap();
        let plan = RecordSplicePlan::new(160, 5, &[(33..35, 0..5)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(stable.survives(&old, &(103..113), &plan, &candidate));
        assert!(empty.survives(&old, &(103..103), &plan, &candidate));
        assert!(start.survives(&old, &(0..0), &plan, &candidate));
        assert!(!cut.survives(&old, &(38..43), &plan, &candidate));
        let retired = candidate.adopt(&mut old, &mut new);
        assert_eq!(stable.resolve(&old), Some(103..113));
        assert_eq!(empty.resolve(&old), Some(103..103));
        assert_eq!(cut.resolve(&old), None);
        assert_eq!(RecordSpan::capture(&old, 38..43).unwrap().resolve(&old), Some(38..43));
        assert_eq!(old.range(103..113).copied().collect::<Vec<_>>(), (100..110).collect::<Vec<_>>());
        assert_eq!(retired.len(), 2);
    }

    #[test]
    fn relative_record_span_proof_rejects_reused_equal_length_slots() {
        let mut old: RecordPages<_> = (0..96).collect();
        let mut new: RecordPages<_> = (200..202).collect();
        let replaced = RecordSpan::capture(&old, 40..42).unwrap();
        let empty = RecordSpan::capture(&old, 42..42).unwrap();
        let stable = RecordSpan::capture(&old, 70..80).unwrap();
        let plan = RecordSplicePlan::new(96, 2, &[(40..42, 0..2)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(!replaced.survives(&old, &(40..42), &plan, &candidate));
        assert!(!empty.survives(&old, &(42..42), &plan, &candidate));
        assert!(stable.survives(&old, &(70..80), &plan, &candidate));
        let _retired = candidate.adopt(&mut old, &mut new);
        // Physical coordinates can still resolve, but must never by
        // themselves be interpreted as proof of retained record content.
        assert_eq!(replaced.resolve(&old), Some(40..42));
        assert_eq!(old[40], 200);
        assert_eq!(stable.resolve(&old), Some(70..80));
    }

    #[test]
    fn certified_native_subtrees_skip_stable_pages_and_rebuild_only_dirty_paths() {
        let mut records: RecordPages<usize> = std::iter::repeat_n(0, 32 * 256).collect();
        fn proof(page: &[usize], left: Option<&BoundaryRecordProof>, right: Option<&BoundaryRecordProof>) -> BoundaryRecordProof {
            if page.iter().all(|&item| item == 0)
                && [left, right].into_iter().flatten().all(|p| matches!(p, BoundaryRecordProof::Empty))
            { BoundaryRecordProof::Empty } else { BoundaryRecordProof::Uncertified }
        }
        let mut built = 0;
        let mut visited = 0;
        records.visit_boundary_proven(
            |page, left, right| { if !page.is_empty() { built += 1; } proof(page, left, right) },
            |proof| matches!(proof, BoundaryRecordProof::Empty),
            |_, _| { visited += 1; Some(()) },
        ).unwrap();
        assert_eq!(built, records.pages.len());
        assert_eq!(visited, 0);
        assert_eq!(records.boundary_proof_count.get(), records.pages.len() * 2);

        let dirty = 32 * 113 + 7;
        records[dirty] = 1;
        assert!(records.boundary_proof_count.get() < records.pages.len() * 2);
        built = 0;
        let mut indices = Vec::new();
        records.visit_boundary_proven(
            |page, left, right| { if !page.is_empty() { built += 1; } proof(page, left, right) },
            |proof| matches!(proof, BoundaryRecordProof::Empty),
            |index, _| { indices.push(index); Some(()) },
        ).unwrap();
        assert_eq!(built, 1, "only the dirty physical page is recertified");
        assert!(indices.contains(&dirty));
        assert_eq!(indices.len(), PAGE_SIZE, "stable descent-path pages must not be visited");
        assert!(indices.len() < records.len() / 4);

        // Metadata-only inspection of a failed subtree must not destroy
        // the independent certificates on its stable children.
        let retained = records.boundary_proof_count.get();
        records.visit_boundary_metadata_mut(
            |proof| matches!(proof, BoundaryRecordProof::Empty), |_| {},
        );
        assert_eq!(records.boundary_proof_count.get(), retained);
        records.truncate(32 * 200 + 7);
        assert_eq!(records.boundary_proof_count.get(),
            records.pages.values().map(|node| node.boundary_proof.borrow().is_some() as usize
                + node.boundary_page.borrow().is_some() as usize).sum::<usize>());
        records.clear();
        assert_eq!(records.boundary_proof_count.get(), 0);
    }

    #[test]
    fn sparse_splice_never_transfers_stable_middle_or_suffix_pages() {
        let mut old: RecordPages<_> = (0..8192).collect();
        let mut new: RecordPages<_> = (9000..9008).collect();
        let stable: Vec<_> = [0, 1024, 4096, 8191].into_iter()
            .map(|i| (i, old.identity(i).unwrap(), &old[i] as *const i32)).collect();
        let plan = RecordSplicePlan::new(8192, 8, &[(35..37, 1..5), (7000..7001, 5..6)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert_eq!(candidate.old_ids.len(), 2);
        assert!(candidate.transfers.len() <= 10);
        let retired = candidate.adopt(&mut old, &mut new);
        let expected: Vec<_> = (0..35).chain(9001..9005).chain(37..7000)
            .chain(9005..9006).chain(7001..8192).collect();
        assert_eq!(old.iter().copied().collect::<Vec<_>>(), expected);
        for (i, id, address) in stable {
            let position = i + if i >= 37 { 2 } else { 0 };
            assert_eq!(old.position(id), Some(position));
            assert_eq!(&old[position] as *const i32, address);
        }
        assert_capacity(&old);
        assert_capacity(&retired);
        assert!(new.is_empty());
    }

    #[test]
    fn prepared_destination_identities_match_every_adopted_slot() {
        for edits in [
            vec![],
            vec![(5..7, 2..4), (40..42, 6..8)],
            vec![(0..0, 0..3), (33..35, 5..7), (35..35, 8..9), (127..160, 9..9)],
            vec![(32..64, 1..34), (95..96, 34..34), (160..160, 35..65)],
            vec![(0..160, 0..0)],
        ] {
            let mut old: RecordPages<_> = (0..160).collect();
            let mut replacement: RecordPages<_> = (1000..1065).collect();
            let plan = RecordSplicePlan::new(old.len(), replacement.len(), &edits).unwrap();
            let before = old.iter().copied().collect::<Vec<_>>();
            let scratch = replacement.iter().copied().collect::<Vec<_>>();
            let mut expected = Vec::new();
            plan.visit_ranges(|source, range| match source {
                super::super::SpliceSource::Retained => expected.extend_from_slice(&before[range]),
                super::super::SpliceSource::Replacement => expected.extend_from_slice(&scratch[range]),
            });
            let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &replacement).unwrap();
            let ids = (0..plan.len()).map(|rank| candidate.destination_identity(&old, rank).unwrap())
                .collect::<Vec<_>>();
            assert!(candidate.destination_identity(&old, plan.len()).is_none());
            assert_eq!(ids.iter().copied().collect::<collections::FxHashSet<_>>().len(), ids.len());
            assert_eq!(old.iter().copied().collect::<Vec<_>>(), before);
            let retired = candidate.adopt(&mut old, &mut replacement);
            assert_eq!(old.iter().copied().collect::<Vec<_>>(), expected);
            for (rank, id) in ids.into_iter().enumerate() {
                assert_eq!(old.identity(rank), Some(id));
                assert_eq!(old.resolve(id), Some((rank, &expected[rank])));
                assert_eq!(old.get_mut_by_identity(id).map(|value| *value), Some(expected[rank]));
                assert!(retired.resolve(id).is_none());
            }
            assert_capacity(&old);
            assert_capacity(&retired);
        }
    }

    #[test]
    fn abandoned_destination_ids_cannot_be_published_by_a_later_cut() {
        let mut old: RecordPages<_> = (0..96).collect();
        let mut replacement: RecordPages<_> = (100..105).collect();
        let plan = RecordSplicePlan::new(96, 5, &[(33..34, 0..5)]).unwrap();
        let first = RecordOwnerSplice::prepare(&plan, &mut old, &replacement).unwrap();
        let cut_id = first.destination_identity(&old, 32).unwrap();
        let stable = first.destination_identity(&old, 68).unwrap();
        assert!(old.resolve(cut_id).is_none());
        drop(first);
        let second = RecordOwnerSplice::prepare(&plan, &mut old, &replacement).unwrap();
        assert_ne!(second.destination_identity(&old, 32), Some(cut_id));
        assert_eq!(second.destination_identity(&old, 68), Some(stable));
        let _retired = second.adopt(&mut old, &mut replacement);
        assert!(old.resolve(cut_id).is_none());
        assert_eq!(old.position(stable), Some(68));
    }

    #[test]
    fn variable_edits_move_only_cut_pages_and_defer_all_retirement() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..160).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (200..240).map(|i| Owner(i, drops.clone())).collect();
        let prefix = &old[0] as *const Owner;
        let suffix = &old[128] as *const Owner;
        let prefix_id = old.identity(0).unwrap();
        let suffix_id = old.identity(128).unwrap();
        let cut_id = old.identity(35).unwrap();
        let plan = RecordSplicePlan::new(160, 40, &[(33..35, 2..7), (96..99, 8..9)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(!candidate.relocates_identity(0));
        assert!(candidate.relocates_identity(35));
        assert!(!candidate.relocates_identity(128));
        drop(candidate);
        assert_eq!(drops.get(), 0);
        assert_eq!(old.len(), 160);
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        let expected: Vec<_> = (0..33).chain(202..207).chain(35..96).chain(208..209).chain(99..160).collect();
        assert_eq!(old.iter().map(|owner| owner.0).collect::<Vec<_>>(), expected);
        assert_eq!(&old[0] as *const Owner, prefix);
        assert_eq!(&old[129] as *const Owner, suffix);
        assert_eq!(old.identity(129), Some(suffix_id));
        assert_eq!(old.position(suffix_id), Some(129));
        assert_eq!(old.position(prefix_id), Some(0));
        assert_eq!(old.position(cut_id), None);
        assert_eq!(old.identity(38).and_then(|id| old.position(id)), Some(38));
        assert!(new.is_empty());
        assert_eq!(retired.len(), 39);
        assert_capacity(&old);
        assert_capacity(&new);
        assert_capacity(&retired);
        assert_eq!(drops.get(), 0);
        drop(retired);
        assert_eq!(drops.get(), 39);
        drop(old);
        assert_eq!(drops.get(), 200);
    }

    #[test]
    fn variable_tail_edits_keep_prefix_out_of_transfers_and_directory_rebuild() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..1024).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (2000..2008).map(|i| Owner(i, drops.clone())).collect();
        let prefix: Vec<_> = (0..992).map(|index| (old.identity(index).unwrap(), &old[index] as *const Owner)).collect();
        let plan = RecordSplicePlan::new(1024, 8, &[(1000..1002, 1..6)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert_eq!(candidate.old_ids.len(), 1);
        assert!(candidate.transfers.iter().filter(|transfer| !transfer.replacement)
            .all(|transfer| transfer.source_start >= 992));
        assert_eq!(candidate.old_ids[0], old.identity(1000).unwrap().0.get() >> PAGE_BITS);
        drop(candidate);
        assert_eq!(old.len(), 1024);
        assert_eq!(drops.get(), 0);
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        assert_eq!(old.len(), 1027);
        for (index, (id, address)) in prefix.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
            assert_eq!(&old[index] as *const Owner, address);
        }
        assert_eq!(old.range(998..1008).map(|owner| owner.0).collect::<Vec<_>>(),
            vec![998, 999, 2001, 2002, 2003, 2004, 2005, 1002, 1003, 1004]);
        assert_eq!(retired.len(), 5);
        assert_capacity(&old);
        assert_capacity(&retired);
        assert_capacity(&new);
        assert_eq!(drops.get(), 0);
        drop(retired);
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn append_only_variable_edit_keeps_every_committed_page() {
        let mut old: RecordPages<_> = (0..67).collect();
        let mut new: RecordPages<_> = (100..105).collect();
        let ids: Vec<_> = (0..67).map(|i| old.identity(i).unwrap()).collect();
        let plan = RecordSplicePlan::new(67, 5, &[(67..67, 1..4)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(candidate.old_ids.is_empty());
        assert!(candidate.transfers.iter().all(|transfer| transfer.replacement));
        let retired = candidate.adopt(&mut old, &mut new);
        assert_eq!(old.iter().copied().collect::<Vec<_>>(), (0..67).chain(101..104).collect::<Vec<_>>());
        assert_eq!(retired.iter().copied().collect::<Vec<_>>(), vec![100, 104]);
        for (index, id) in ids.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
        }
        assert_capacity(&old);
        assert_capacity(&retired);
    }

    #[test]
    fn range_and_truncate_cross_page_boundaries() {
        let mut records: RecordPages<_> = (0..100).collect();
        assert_eq!(records.range(30..66).copied().collect::<Vec<_>>(), (30..66).collect::<Vec<_>>());
        for start in 0..=100 {
            for end in start..=100 {
                assert_eq!(records.range_rev(start..end).copied().collect::<Vec<_>>(),
                    (start..end).rev().map(|rank| rank as i32).collect::<Vec<_>>());
            }
        }
        assert_eq!(records.range(32..32).count(), 0);
        assert_eq!(records.range(100..100).count(), 0);
        let first = &records[0] as *const i32;
        records.truncate(35);
        assert_capacity(&records);
        records.extend(35..70);
        assert_capacity(&records);
        assert_eq!(&records[0] as *const i32, first);
        assert_eq!(records.iter().copied().collect::<Vec<_>>(), (0..70).collect::<Vec<_>>());
        let old_id = records.identity(0).unwrap();
        records.clear();
        assert_eq!(records.position(old_id), None);
        records.push(0);
        assert_capacity(&records);
        assert_ne!(records.identity(0), Some(old_id));
        records.clear();
        assert!(records.is_empty());
        records.shrink_to(0);
        assert_eq!(records.capacity(), 0);
    }

    #[test]
    fn equal_edits_with_unused_scratch_keep_native_directory_and_defer_drops() {
        let drops = Rc::new(Cell::new(0));
        let mut old: RecordPages<_> = (0..160).map(|i| Owner(i, drops.clone())).collect();
        let mut new: RecordPages<_> = (200..212).map(|i| Owner(i, drops.clone())).collect();
        let ids: Vec<_> = (0..old.len()).map(|index| old.identity(index).unwrap()).collect();
        let addresses: Vec<_> = old.iter().map(|owner| owner as *const Owner).collect();
        let plan = RecordSplicePlan::new(160, 12, &[(31..33, 2..4), (100..102, 8..10)]).unwrap();
        let candidate = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap();
        assert!(candidate.in_place);
        assert!(candidate.transfers.is_empty());
        let retired = candidate.adopt(&mut old, &mut new);
        assert!(new.is_empty());
        assert_eq!(retired.len(), 12);
        assert_eq!(drops.get(), 0);
        for (index, id) in ids.into_iter().enumerate() {
            assert_eq!(old.position(id), Some(index));
            assert_eq!(&old[index] as *const Owner, addresses[index]);
        }
        assert_eq!((old[31].0, old[32].0, old[100].0, old[101].0), (202, 203, 208, 209));
        assert_eq!(retired.iter().map(|owner| owner.0).collect::<Vec<_>>(),
            vec![200, 201, 31, 32, 204, 205, 206, 207, 100, 101, 210, 211]);
        assert_capacity(&old);
        assert_capacity(&retired);
        drop(retired);
        assert_eq!(drops.get(), 12);
        drop(old);
        assert_eq!(drops.get(), 172);
    }

    #[test]
    fn rejects_duplicate_replacement_and_keeps_equal_edit_addresses() {
        let mut old: RecordPages<_> = (0..80).collect();
        let mut new: RecordPages<_> = (100..104).collect();
        let invalid = RecordSplicePlan::new(80, 4, &[(1..2, 0..2), (3..4, 1..3)]).unwrap();
        assert!(RecordOwnerSplice::prepare(&invalid, &mut old, &new).is_none());
        let before = &old[64] as *const i32;
        let plan = RecordSplicePlan::new(80, 4, &[(1..3, 0..2), (40..42, 2..4)]).unwrap();
        let retired = RecordOwnerSplice::prepare(&plan, &mut old, &new).unwrap().adopt(&mut old, &mut new);
        assert_eq!(&old[64] as *const i32, before);
        assert_eq!(retired.iter().copied().collect::<Vec<_>>(), vec![1, 2, 40, 41]);
        assert_eq!(old[1], 100);
        assert_eq!(old[41], 103);
    }
}
