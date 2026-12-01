//! Native relative parent topology. Internal forests share immutable
//! owner subtrees; a uniform external-parent run needs only one remap.
use super::{DispatchNodeId, NO_PARENT};
use crate::window::{NativeDirectoryNode, RecordSplicePlan};
use std::{ops::Range, rc::Rc};
use smallvec::SmallVec;

const PAGE_LEN: usize = 512;
const LEAF_LIMIT: usize = 16;
// Split a dense mixed page only for a tiny contiguous edit and
// substantial surviving spans. Bound descriptor growth and avoid
// pinning a large backing allocation through a tiny fragment.
const SPARSE_EDGE_LIMIT: usize = 4;
const ROOT_FLOOR: i64 = i64::MIN / 2;

fn encode(index: usize, parent: Option<DispatchNodeId>) -> u32 {
    parent.map_or(NO_PARENT, |parent| {
        assert!(parent.0 < index, "dispatch parent must precede child");
        u32::try_from(index - parent.0).expect("dispatch parent distance overflow")
    })
}

fn decode(index: usize, distance: u32) -> Option<DispatchNodeId> {
    (distance != NO_PARENT).then(|| DispatchNodeId(index - distance as usize))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Anchor {
    Root,
    Relative(i64),
}

impl Anchor {
    fn from_distance(index: usize, distance: u32) -> Self {
        if distance == NO_PARENT { Self::Root }
        else { Self::Relative(index as i64 - i64::from(distance)) }
    }
    fn shift(self, offset: i64) -> Self {
        match self { Self::Root => Self::Root, Self::Relative(parent) => Self::Relative(parent + offset) }
    }
    fn floor(self) -> i64 {
        match self { Self::Root => ROOT_FLOOR, Self::Relative(parent) => parent }
    }
    fn parent(self, base: usize) -> Option<DispatchNodeId> {
        match self {
            Self::Root => None,
            Self::Relative(parent) => Some(DispatchNodeId(
                usize::try_from(base as i64 + parent).expect("live relative parent"))),
        }
    }
}

// Relative parent anchors are bounded by the u32 node domain. Reserve
// two positive sentinels outside that domain instead of adding another
// heap allocation or an Option<Anchor> tag to every directory summary.
const NON_UNIFORM: i64 = i64::MAX;
const NO_SECOND: i64 = i64::MAX;
const UNKNOWN_EXTERNAL: i64 = i64::MAX - 1;

#[derive(Clone, Copy)]
struct Summary {
    // Root edges use ROOT_FLOOR; all real anchors are relative ranks.
    minimum: i64,
    uniform: i64,
    // When exact, minimum and external_second identify at most two
    // distinct parents preceding this subtree (including a root edge).
    // A saturated child never guesses which anchors survive a merge.
    external_second: i64,
}

impl Summary {
    fn single(anchor: Anchor) -> Self {
        let minimum = anchor.floor();
        Self { minimum, uniform: minimum, external_second: NO_SECOND }
    }

    fn uniform(self) -> Option<Anchor> {
        match self.uniform {
            NON_UNIFORM => None,
            ROOT_FLOOR => Some(Anchor::Root),
            parent => Some(Anchor::Relative(parent)),
        }
    }

    fn from_distances(edges: impl Iterator<Item = u32>) -> Self {
        let mut edges = edges.enumerate();
        let (_, first) = edges.next().expect("nonempty parent range");
        let mut summary = Self::single(Anchor::from_distance(0, first));
        for (index, distance) in edges {
            summary.include_distance(index, distance);
        }
        summary
    }

    fn include_distance(&mut self, index: usize, distance: u32) {
        let anchor = Anchor::from_distance(index, distance).floor();
        if self.uniform != anchor {
            self.uniform = NON_UNIFORM;
        }
        // Most dense edges are internal to their physical page.
        if anchor >= 0 || anchor == self.minimum { return; }
        if self.external_second == UNKNOWN_EXTERNAL {
            self.minimum = self.minimum.min(anchor);
        } else if anchor < self.minimum {
            self.external_second = if self.external_second == NO_SECOND {
                self.minimum
            } else {
                UNKNOWN_EXTERNAL
            };
            self.minimum = anchor;
        } else if self.external_second != anchor {
            self.external_second = if self.external_second == NO_SECOND {
                anchor
            } else {
                UNKNOWN_EXTERNAL
            };
        }
    }

    fn accumulate(summary: &mut Option<Self>, index: usize, distance: u32) {
        if let Some(summary) = summary {
            summary.include_distance(index, distance);
        } else {
            debug_assert_eq!(index, 0);
            *summary = Some(Self::single(Anchor::from_distance(0, distance)));
        }
    }

    /// Exact external parents relative to this span. The anchor list
    /// contains no internal parent or saturated sentinel.
    fn external_anchors(self, base: usize, start: usize) -> Option<impl Iterator<Item = usize>> {
        if self.external_second == UNKNOWN_EXTERNAL { return None; }
        Some([self.minimum, self.external_second].into_iter()
            .filter_map(move |anchor| {
                if anchor >= 0 || anchor == ROOT_FLOOR { return None; }
                let parent = usize::try_from(base as i64 + anchor).expect("live parent anchor");
                (parent < start).then_some(parent)
            }))
    }

    fn shift_anchor(anchor: i64, offset: i64) -> i64 {
        if anchor == ROOT_FLOOR { ROOT_FLOOR } else { anchor + offset }
    }

    fn shift(self, offset: i64) -> Self {
        let minimum = Self::shift_anchor(self.minimum, offset);
        let external_second = match self.external_second {
            NO_SECOND => NO_SECOND,
            UNKNOWN_EXTERNAL if minimum >= 0 => NO_SECOND,
            UNKNOWN_EXTERNAL => UNKNOWN_EXTERNAL,
            second => {
                let second = Self::shift_anchor(second, offset);
                if second < 0 { second } else { NO_SECOND }
            }
        };
        Self {
            minimum,
            uniform: if self.uniform == NON_UNIFORM { NON_UNIFORM }
                else { Self::shift_anchor(self.uniform, offset) },
            external_second,
        }
    }

    fn merge(left: Self, right: Self, right_base: i64) -> Self {
        let right = right.shift(right_base);
        let minimum = left.minimum.min(right.minimum);
        let mut second = NO_SECOND;
        if left.external_second == UNKNOWN_EXTERNAL || right.external_second == UNKNOWN_EXTERNAL {
            second = UNKNOWN_EXTERNAL;
        } else {
            for anchor in [left.minimum, left.external_second, right.minimum, right.external_second] {
                if anchor >= 0 || anchor == minimum { continue; }
                if second == NO_SECOND || second == anchor {
                    second = anchor;
                } else {
                    second = UNKNOWN_EXTERNAL;
                    break;
                }
            }
        }
        Self {
            minimum,
            uniform: if left.uniform == right.uniform { left.uniform } else { NON_UNIFORM },
            external_second: second,
        }
    }

    fn internal(self, base: usize, start: usize) -> bool {
        self.minimum != ROOT_FLOOR && self.minimum + base as i64 >= start as i64
    }

    /// A replacement forest has one allowed external attachment.
    /// Exact summaries can reject incompatible attachments before any
    /// payload inspection, or certify unchanged affine distances.
    fn forest_attachment(self, base: usize, start: usize, target: usize,
        anchor: Option<DispatchNodeId>, parent: DispatchNodeId) -> Option<bool> {
        if self.internal(base, start) { return Some(true); }
        let Some(anchors) = self.external_anchors(base, start) else { return Some(false); };
        let root = self.minimum == ROOT_FLOOR;
        if root && anchor.is_some() { return None; }
        for external in anchors {
            if anchor != Some(DispatchNodeId(external)) { return None; }
        }
        if root { return Some(false); }
        let anchor = anchor?;
        Some(base.checked_sub(anchor.0)? == target.checked_sub(parent.0)?)
    }

    fn retained(self, base: usize, len: usize, target: usize, plan: &RecordSplicePlan) -> bool {
        let first = if self.minimum == ROOT_FLOOR { 0 } else {
            let Ok(first) = usize::try_from(base as i64 + self.minimum) else { return false; };
            first
        };
        let Some(end) = base.checked_add(len) else { return false; };
        if plan.retained_range(first..end).is_some_and(|mapped|
            mapped.start.checked_add(base - first) == Some(target))
        { return true; }

        // The children themselves are in a single retained affine run.
        // Only parents preceding this subtree can have another mapping.
        // Certify their exact anchors, not the possibly edited gap between
        // them. Root edges never change on retained adoption.
        if self.external_second == UNKNOWN_EXTERNAL { return false; }
        [self.minimum, self.external_second].into_iter().all(|anchor| {
            if anchor >= 0 || anchor == ROOT_FLOOR { return true; }
            let Ok(parent) = usize::try_from(base as i64 + anchor) else { return false; };
            plan.retained_range(parent..parent + 1).is_some_and(|mapped|
                mapped.start.checked_add(base - parent) == Some(target))
        })
    }
}

enum Payload {
    Distances(Vec<u32>),
    // One physical edge descriptor represents any number of siblings.
    Uniform(Anchor),
}

struct Page {
    payload: Payload,
    len: usize,
}

impl Page {
    fn distance(&self, index: usize) -> u32 {
        match &self.payload {
            Payload::Distances(edges) => edges[index],
            Payload::Uniform(Anchor::Root) => NO_PARENT,
            Payload::Uniform(Anchor::Relative(parent)) => {
                u32::try_from(index as i64 - parent).expect("relative parent distance")
            }
        }
    }
    fn from_edges(edges: Vec<u32>) -> Span {
        let summary = Summary::from_distances(edges.iter().copied());
        Self::from_edges_with_summary(edges, summary)
    }
    fn from_edges_with_summary(edges: Vec<u32>, summary: Summary) -> Span {
        let len = edges.len();
        let payload = match summary.uniform() {
            Some(anchor) => Payload::Uniform(anchor),
            None => Payload::Distances(edges),
        };
        Span { page: Rc::new(Self { payload, len }), start: 0, len, summary }
    }
}

#[derive(Clone)]
struct Span {
    page: Rc<Page>,
    start: usize,
    len: usize,
    summary: Summary,
}

impl Span {
    fn uniform(anchor: Anchor, len: usize) -> Self {
        Self {
            page: Rc::new(Page { payload: Payload::Uniform(anchor), len }),
            start: 0, len, summary: Summary::single(anchor),
        }
    }
    fn slice(&self, range: Range<usize>) -> Self {
        if range.start == 0 && range.end == self.len { return self.clone(); }
        let start = self.start + range.start;
        let len = range.len();
        if let Some(anchor) = self.summary.uniform() {
            return Self {
                page: self.page.clone(), start, len,
                summary: Summary::single(anchor.shift(-(range.start as i64))),
            };
        }
        // Only a cut boundary may inspect a dense bounded physical page.
        // Tiny fragments do not retain an unrelated backing allocation.
        if len * 4 < self.page.len {
            return Page::from_edges((start..start+len).map(|index| self.page.distance(index)).collect());
        }
        let summary = Summary::from_distances((start..start+len).map(|index| self.page.distance(index)));
        Self { page: self.page.clone(), start, len, summary }
    }
    /// The caller has already visited this substantial stable slice
    /// in source order and built its exact local summary.
    fn shared_slice_with_summary(&self, range: Range<usize>, summary: Summary) -> Self {
        debug_assert!(!range.is_empty() && range.end <= self.len);
        debug_assert!(range.len() * 4 >= self.page.len);
        Self { page: self.page.clone(), start: self.start + range.start,
            len: range.len(), summary }
    }
    fn distance(&self, offset: usize) -> u32 { self.page.distance(self.start + offset) }
}

type Tree = Rc<Node>;

#[derive(Clone)]
struct Node {
    len: usize,
    capacity: usize,
    height: u8,
    summary: Summary,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Leaf(Vec<Span>),
    Branch(Tree, Tree),
}

impl Node {
    fn leaf(spans: Vec<Span>) -> Tree {
        let (len, summary) = Self::leaf_summary(&spans);
        Rc::new(Self { len, capacity: spans.capacity(), height: 1, summary, kind: Kind::Leaf(spans) })
    }
    fn leaf_summary(spans: &[Span]) -> (usize, Summary) {
        let mut len = spans[0].len;
        let mut summary = spans[0].summary;
        for span in &spans[1..] {
            summary = Summary::merge(summary, span.summary, len as i64);
            len += span.len;
        }
        (len, summary)
    }
    fn branch(left: Tree, right: Tree) -> Tree {
        Rc::new(Self {
            len: left.len + right.len,
            capacity: left.capacity + right.capacity,
            height: 1 + left.height.max(right.height),
            summary: Summary::merge(left.summary, right.summary, left.len as i64),
            kind: Kind::Branch(left, right),
        })
    }
    fn push_tail(node: &mut Tree, span: Span) {
        let node = Rc::make_mut(node);
        match &mut node.kind {
            Kind::Leaf(spans) => {
                spans.push(span);
                (node.len, node.summary) = Self::leaf_summary(spans);
                node.capacity = spans.capacity();
            }
            Kind::Branch(left, right) => {
                Self::push_tail(right, span);
                node.len = left.len + right.len;
                node.capacity = left.capacity + right.capacity;
                node.summary = Summary::merge(left.summary, right.summary, left.len as i64);
            }
        }
    }
    fn validate(&self, base: usize, start: usize, batch: bool,
        valid: &mut impl FnMut(Option<DispatchNodeId>) -> bool) -> bool {
        if self.summary.internal(base, start) { return true; }
        if batch && let Some(anchor) = self.summary.uniform() {
            return valid(anchor.parent(base));
        }
        if batch && self.summary.external_second != UNKNOWN_EXTERNAL {
            if self.summary.minimum == ROOT_FLOOR && !valid(None) { return false; }
            return self.summary.external_anchors(base, start)
                .expect("exact external anchors")
                .all(|parent| valid(Some(DispatchNodeId(parent))));
        }
        match &self.kind {
            Kind::Leaf(spans) => {
                let mut base = base;
                for span in spans {
                    if !span.summary.internal(base, start) {
                        if batch && let Some(anchor) = span.summary.uniform() {
                            if !valid(anchor.parent(base)) { return false; }
                        } else if batch && span.summary.external_second != UNKNOWN_EXTERNAL {
                            if span.summary.minimum == ROOT_FLOOR && !valid(None) { return false; }
                            if !span.summary.external_anchors(base, start).expect("exact external anchors")
                                .all(|parent| valid(Some(DispatchNodeId(parent)))) { return false; }
                        } else {
                            for offset in 0..span.len {
                                let parent = decode(base+offset, span.distance(offset));
                                if parent.is_none_or(|parent| parent.0 < start) && !valid(parent) {
                                    return false;
                                }
                            }
                        }
                    }
                    base += span.len;
                }
                true
            }
            Kind::Branch(left, right) => left.validate(base, start, batch, valid)
                && right.validate(base + left.len, start, batch, valid),
        }
    }
    fn recycle(node: Tree, pending: &mut Vec<u32>) {
        let Ok(node) = Rc::try_unwrap(node) else { return; };
        match node.kind {
            Kind::Leaf(spans) => for span in spans {
                if let Ok(page) = Rc::try_unwrap(span.page)
                    && let Payload::Distances(mut edges) = page.payload
                    && edges.capacity() > pending.capacity()
                {
                    edges.clear();
                    *pending = edges;
                }
            },
            Kind::Branch(left, right) => {
                Self::recycle(left, pending);
                Self::recycle(right, pending);
            }
        }
    }
    #[cfg(test)]
    fn physical_pages<'a>(&'a self, pages: &mut Vec<&'a Rc<Page>>) {
        match &self.kind {
            Kind::Leaf(spans) => pages.extend(spans.iter().map(|span| &span.page)),
            Kind::Branch(left, right) => { left.physical_pages(pages); right.physical_pages(pages); }
        }
    }
}

impl NativeDirectoryNode for Node {
    type Entry = Span;
    type Owner = Tree;
    fn weight(&self) -> usize { self.len }
    fn height(&self) -> u8 { self.height }
    fn entries(&self) -> Option<&[Span]> {
        match &self.kind { Kind::Leaf(spans) => Some(spans), _ => None }
    }
    fn children(&self) -> (&Tree, &Tree) {
        match &self.kind { Kind::Branch(left, right) => (left, right), _ => unreachable!("parent branch") }
    }
    fn leaf(entries: Vec<Span>) -> Tree { Node::leaf(entries) }
    fn branch(left: Tree, right: Tree) -> Tree { Node::branch(left, right) }
    fn entry_len(entry: &Span) -> usize { entry.len }
    fn entry_slice(entry: &Span, range: Range<usize>) -> Span { entry.slice(range) }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BoundaryParentWork {
    pub(super) shared_subtrees: usize,
    pub(super) uniform_runs: usize,
    pub(super) visited_edges: usize,
    pub(super) shared_mixed_spans: usize,
    pub(super) changed_edges: usize,
    pub(super) sparse_mixed_spans: usize,
    pub(super) external_parent_lookups: usize,
    pub(super) exact_distance_checks: usize,
    pub(super) scalar_parent_decodes: usize,
    pub(super) adopted_slice_summaries: usize,
    pub(super) adopted_dense_summaries: usize,
    pub(super) forest_distance_checks: usize,
}

#[derive(Default)]
pub(super) struct ParentStore {
    root: Option<Tree>,
    pending: Vec<u32>,
    len: usize,
    #[cfg(test)]
    boundary_work: BoundaryParentWork,
}

impl ParentStore {
    pub(super) fn len(&self) -> usize { self.len }
    pub(super) fn capacity(&self) -> usize {
        self.root.as_ref().map_or(0, |root| root.capacity) + self.pending.capacity()
    }
    fn sealed_len(&self) -> usize { self.len - self.pending.len() }
    fn push_span(&mut self, span: Span) {
        if let Some(root) = self.root.as_mut() && root.tail_count() < LEAF_LIMIT {
            Node::push_tail(root, span);
        } else {
            self.root = Node::concat(self.root.take(), Some(Node::leaf(vec![span])));
        }
    }
    pub(super) fn push(&mut self, parent: Option<DispatchNodeId>) {
        self.push_encoded(encode(self.len, parent));
    }
    fn push_encoded(&mut self, distance: u32) {
        self.pending.push(distance);
        self.len += 1;
        if self.pending.len() == PAGE_LEN { self.freeze(); }
    }
    pub(super) fn freeze(&mut self) {
        if self.pending.is_empty() { return; }
        let summary = Summary::from_distances(self.pending.iter().copied());
        // Uniform sibling pages do not need to allocate or retain an
        // edge array. Keep the construction buffer for the next page.
        let span = if let Some(anchor) = summary.uniform() {
            let len = self.pending.len();
            self.pending.clear();
            Span::uniform(anchor, len)
        } else {
            Page::from_edges_with_summary(std::mem::take(&mut self.pending), summary)
        };
        self.push_span(span);
    }
    pub(super) fn parent(&self, index: usize) -> Option<DispatchNodeId> {
        if index >= self.len { return None; }
        let sealed = self.sealed_len();
        let distance = if index >= sealed { self.pending[index-sealed] }
            else {
                let (span, offset) = self.root.as_ref()?.locate(index)?;
                span.distance(offset)
            };
        decode(index, distance)
    }
    #[cfg(test)]
    pub(super) fn iter(&self, range: Range<usize>) -> impl Iterator<Item = Option<DispatchNodeId>> + '_ {
        assert!(range.start <= range.end && range.end <= self.len);
        range.map(|index| self.parent(index))
    }
    fn selected(&self, range: &Range<usize>) -> Option<Tree> {
        let sealed = self.sealed_len();
        self.root.as_ref().and_then(|root| Node::slice(root,
            range.start.min(sealed)..range.end.min(sealed)))
    }
    fn validate_range(&self, range: Range<usize>, batch: bool,
        mut valid: impl FnMut(Option<DispatchNodeId>) -> bool) -> bool {
        assert!(range.start <= range.end && range.end <= self.len);
        if range.is_empty() { return true; }
        if let Some(selected) = self.selected(&range)
            && !selected.validate(range.start, range.start, batch, &mut valid)
        { return false; }
        let sealed = self.sealed_len();
        for index in range.start.max(sealed)..range.end {
            let parent = decode(index, self.pending[index-sealed]);
            if parent.is_none_or(|parent| parent.0 < range.start) && !valid(parent) { return false; }
        }
        true
    }
    pub(super) fn all_external_parents(&self, range: Range<usize>,
        valid: impl FnMut(Option<DispatchNodeId>) -> bool) -> bool {
        self.validate_range(range, false, valid)
    }
    /// Boundary predicates are pure parent checks. Identical external
    /// parents in a uniform run are certified once, not once per child.
    #[cfg(test)]
    pub(super) fn all_external_parents_boundary(&self, range: Range<usize>,
        valid: impl FnMut(Option<DispatchNodeId>) -> bool) -> bool {
        self.validate_range(range, true, valid)
    }
    fn append_tree(&mut self, node: &Tree, batch: bool) {
        self.freeze();
        self.len += node.len;
        self.root = Node::concat(self.root.take(), Some(node.clone()));
        #[cfg(test)]
        if batch { self.boundary_work.shared_subtrees += 1; }
        #[cfg(not(test))]
        let _ = batch;
    }
    fn append_span(&mut self, span: Span) {
        self.freeze();
        self.len += span.len;
        self.push_span(span);
    }
    fn append_uniform(&mut self, parent: Option<DispatchNodeId>, len: usize) {
        let anchor = Anchor::from_distance(0, encode(self.len, parent));
        self.append_span(Span::uniform(anchor, len));
        #[cfg(test)]
        { self.boundary_work.uniform_runs += 1; }
    }
    fn replay_edge(&mut self, index: usize, distance: u32, start: usize, batch: bool,
        external: &mut impl FnMut(Option<DispatchNodeId>) -> Option<Option<DispatchNodeId>>) -> Option<()> {
        #[cfg(test)]
        if batch { self.boundary_work.visited_edges += 1; }
        #[cfg(not(test))]
        let _ = batch;
        let parent = decode(index, distance);
        if parent.is_some_and(|parent| parent.0 >= start) { self.push_encoded(distance); }
        else { self.push(external(parent)?); }
        Some(())
    }
    fn replay_tree(&mut self, node: &Tree, base: usize, start: usize, batch: bool,
        external: &mut impl FnMut(Option<DispatchNodeId>) -> Option<Option<DispatchNodeId>>) -> Option<()> {
        if node.summary.internal(base, start) {
            self.append_tree(node, batch);
            return Some(());
        }
        if batch && let Some(anchor) = node.summary.uniform() {
            self.append_uniform(external(anchor.parent(base))?, node.len);
            return Some(());
        }
        match &node.kind {
            Kind::Leaf(spans) => {
                let mut base = base;
                for span in spans {
                    if span.summary.internal(base, start) {
                        self.append_span(span.clone());
                    } else if batch && let Some(anchor) = span.summary.uniform() {
                        self.append_uniform(external(anchor.parent(base))?, span.len);
                    } else {
                        for offset in 0..span.len {
                            self.replay_edge(base+offset, span.distance(offset), start, batch, external)?;
                        }
                    }
                    base += span.len;
                }
            }
            Kind::Branch(left, right) => {
                self.replay_tree(left, base, start, batch, external)?;
                self.replay_tree(right, base+left.len, start, batch, external)?;
            }
        }
        Some(())
    }
    fn replay_range(&mut self, source: &Self, range: Range<usize>, batch: bool,
        mut external: impl FnMut(Option<DispatchNodeId>) -> Option<Option<DispatchNodeId>>) -> Option<()> {
        assert!(range.start <= range.end && range.end <= source.len);
        if range.is_empty() { return Some(()); }
        if let Some(selected) = source.selected(&range) {
            self.replay_tree(&selected, range.start, range.start, batch, &mut external)?;
        }
        let sealed = source.sealed_len();
        for index in range.start.max(sealed)..range.end {
            self.replay_edge(index, source.pending[index-sealed], range.start, batch, &mut external)?;
        }
        Some(())
    }
    pub(super) fn replay(&mut self, source: &Self, range: Range<usize>,
        mut external: impl FnMut(Option<DispatchNodeId>) -> Option<DispatchNodeId>) {
        self.replay_range(source, range, false, |parent| Some(external(parent)))
            .expect("infallible ordinary parent replay");
    }
    #[cfg(test)]
    pub(super) fn replay_boundary(&mut self, source: &Self, range: Range<usize>,
        mut external: impl FnMut(Option<DispatchNodeId>) -> Option<DispatchNodeId>) {
        self.replay_range(source, range, true, |parent| Some(external(parent)))
            .expect("infallible test parent replay");
    }

    /// A replacement forest owns exactly one external attachment. Check
    /// that attachment while adopting native pages, including uniform
    /// sibling runs. A mismatching edge rejects the detached candidate.
    pub(super) fn adopt_forest(&mut self, source: &Self, range: Range<usize>,
        anchor: Option<DispatchNodeId>, parent: DispatchNodeId) -> Option<()> {
        if parent.0 >= self.len { return None; }
        assert!(range.start <= range.end && range.end <= source.len);
        if range.is_empty() { return Some(()); }
        if let Some(selected) = source.selected(&range) {
            self.adopt_forest_tree(&selected, range.start, range.start, anchor, parent)?;
        }
        let sealed = source.sealed_len();
        for index in range.start.max(sealed)..range.end {
            let original = source.pending[index - sealed];
            let distance = Self::forest_distance(index, original, range.start, self.len, anchor, parent)?;
            self.push_encoded(distance);
        }
        Some(())
    }

    fn forest_distance(index: usize, distance: u32, start: usize, target: usize,
        anchor: Option<DispatchNodeId>, parent: DispatchNodeId) -> Option<u32> {
        if distance != NO_PARENT && distance as usize <= index.checked_sub(start)? {
            return Some(distance);
        }
        let matches = match anchor {
            None => distance == NO_PARENT,
            Some(anchor) => distance != NO_PARENT
                && index.checked_sub(anchor.0) == Some(distance as usize),
        };
        if !matches { return None; }
        let distance = u32::try_from(target.checked_sub(parent.0)?).ok()?;
        (distance != 0 && distance != NO_PARENT).then_some(distance)
    }

    fn adopt_forest_span(&mut self, span: &Span, base: usize, start: usize,
        anchor: Option<DispatchNodeId>, parent: DispatchNodeId) -> Option<()> {
        if span.summary.forest_attachment(base, start, self.len, anchor, parent)? {
            self.append_span(span.clone());
            return Some(());
        }
        if span.summary.uniform().is_some() {
            self.append_uniform(Some(parent), span.len);
            return Some(());
        }
        self.adopt_mixed_span(span, |store, offset, original| {
            #[cfg(test)]
            { store.boundary_work.forest_distance_checks += 1; }
            Self::forest_distance(base.checked_add(offset)?, original, start,
                store.len.checked_add(offset)?, anchor, parent)
        })
    }

    fn adopt_forest_tree(&mut self, node: &Tree, base: usize, start: usize,
        anchor: Option<DispatchNodeId>, parent: DispatchNodeId) -> Option<()> {
        if node.summary.forest_attachment(base, start, self.len, anchor, parent)? {
            self.append_tree(node, true);
            return Some(());
        }
        if node.summary.uniform().is_some() {
            self.append_uniform(Some(parent), node.len);
            return Some(());
        }
        match &node.kind {
            Kind::Leaf(spans) => {
                let mut base = base;
                for span in spans {
                    self.adopt_forest_span(span, base, start, anchor, parent)?;
                    base += span.len;
                }
            }
            Kind::Branch(left, right) => {
                self.adopt_forest_tree(left, base, start, anchor, parent)?;
                self.adopt_forest_tree(right, base + left.len, start, anchor, parent)?;
            }
        }
        Some(())
    }

    /// Remap an external parent only when its original occurrence is
    /// retained. None (a root edge) is different from a retired parent.
    fn retained_distance(index: usize, distance: u32, start: usize,
        target: usize, plan: &RecordSplicePlan) -> Option<u32> {
        let Some(parent) = decode(index, distance) else { return Some(NO_PARENT); };
        if parent.0 >= start { return Some(distance); }
        let mapped = plan.retained_range(parent.0..parent.0.checked_add(1)?)?.start;
        let distance = target.checked_sub(mapped)?;
        (distance != 0).then(|| u32::try_from(distance).ok()).flatten()
    }

    fn adopt_retained_span(&mut self, span: &Span, base: usize, start: usize,
        plan: &RecordSplicePlan) -> Option<()> {
        if span.summary.internal(base, start)
            || span.summary.retained(base, span.len, self.len, plan)
        {
            self.append_span(span.clone());
            return Some(());
        }
        if span.summary.uniform().is_some() {
            let original = span.distance(0);
            let distance = Self::retained_distance(base, original, start, self.len, plan)?;
            if distance == original {
                self.append_span(span.clone());
            } else {
                let parent = decode(self.len, distance);
                self.append_uniform(parent, span.len);
            }
            return Some(());
        }
        // Resolve exact external anchors before visiting the payload.
        // Compare only the changed affine distance sequences; stable
        // internal and external edges never need a scalar parent decode.
        // Saturated summaries keep the original authoritative lookup.
        let mut remaps = SmallVec::<[(usize, usize); 2]>::new();
        let exact = if let Some(anchors) = span.summary.external_anchors(base, start) {
            for parent in anchors {
                #[cfg(test)]
                { self.boundary_work.external_parent_lookups += 1; }
                let mapped = plan.retained_range(parent..parent.checked_add(1)?)?.start;
                let original = base.checked_sub(parent)?;
                let target = self.len.checked_sub(mapped)?;
                if target == 0 { return None; }
                if original != target { remaps.push((original, target)); }
            }
            true
        } else { false };
        if exact && remaps.is_empty() {
            self.append_span(span.clone());
            return Some(());
        }

        let retained_prefix = base.checked_sub(start)?;
        self.adopt_mixed_span(span, |store, offset, original| {
            let distance = if exact {
                #[cfg(test)]
                { store.boundary_work.exact_distance_checks += 1; }
                if original == NO_PARENT || original as usize <= retained_prefix + offset {
                    original
                } else if let Some(&(_, target)) = remaps.iter().find(|&&(source, _)|
                    original as usize - offset == source)
                {
                    let distance = u32::try_from(target.checked_add(offset)?).ok()?;
                    if distance == NO_PARENT { return None; }
                    distance
                } else { original }
            } else {
                #[cfg(test)]
                { store.boundary_work.scalar_parent_decodes += 1; }
                match decode(base + offset, original) {
                    None => NO_PARENT,
                    Some(parent) if parent.0 >= start => original,
                    Some(parent) => {
                        #[cfg(test)]
                        { store.boundary_work.external_parent_lookups += 1; }
                        let mapped = plan.retained_range(parent.0..parent.0.checked_add(1)?)?.start;
                        let distance = (store.len + offset).checked_sub(mapped)?;
                        if distance == 0 { return None; }
                        u32::try_from(distance).ok()?
                    }
                }
            };
            Some(distance)
        })
    }

    /// One mixed physical span owns its candidate payload and summaries.
    /// Promote a tiny patch only when necessary. Once dense, accumulate
    /// the final summary in source order; never rescan the completed page.
    fn adopt_mixed_span(&mut self, span: &Span,
        mut remap: impl FnMut(&mut Self, usize, u32) -> Option<u32>) -> Option<()> {
        let mut patch = SmallVec::<[u32; SPARSE_EDGE_LIMIT]>::new();
        let mut patch_start = 0;
        let mut prefix_summary = None;
        let mut suffix_summary = None;
        let mut dense: Option<(Vec<u32>, Summary)> = None;

        let patched_summary = |prefix: Option<Summary>, patch_start: usize,
            patch: &[u32], suffix: Option<Summary>| {
            let patch_summary = Summary::from_distances(patch.iter().copied());
            let summary = prefix.map_or(patch_summary, |prefix|
                Summary::merge(prefix, patch_summary, patch_start as i64));
            suffix.map_or(summary, |suffix|
                Summary::merge(summary, suffix, (patch_start + patch.len()) as i64))
        };

        for offset in 0..span.len {
            #[cfg(test)]
            { self.boundary_work.visited_edges += 1; }
            let original = span.distance(offset);
            let distance = remap(self, offset, original)?;
            if distance != original {
                #[cfg(test)]
                { self.boundary_work.changed_edges += 1; }
            }
            if let Some((edges, summary)) = &mut dense {
                edges.push(distance);
                summary.include_distance(offset, distance);
                continue;
            }
            if distance == original {
                if patch.is_empty() {
                    Summary::accumulate(&mut prefix_summary, offset, original);
                } else {
                    Summary::accumulate(&mut suffix_summary, offset - patch_start - patch.len(), original);
                }
                continue;
            }
            if patch.is_empty() { patch_start = offset; }
            if patch.len() < SPARSE_EDGE_LIMIT && offset == patch_start + patch.len() {
                patch.push(distance);
                continue;
            }

            // The prefix, patch and stable gap have already been
            // summarized. Merge their native relative summaries before
            // adding the first dense edge. Only copy the visited payload;
            // subsequent distances are written exactly once.
            let mut summary = patched_summary(prefix_summary, patch_start, &patch, suffix_summary);
            summary.include_distance(offset, distance);
            let mut edges = Vec::with_capacity(span.len);
            edges.extend((0..patch_start).map(|index| span.distance(index)));
            edges.extend_from_slice(&patch);
            edges.extend((patch_start + patch.len()..offset).map(|index| span.distance(index)));
            edges.push(distance);
            dense = Some((edges, summary));
        }
        if let Some((edges, summary)) = dense {
            debug_assert_eq!(edges.len(), span.len);
            #[cfg(test)]
            { self.boundary_work.adopted_dense_summaries += 1; }
            self.append_span(Page::from_edges_with_summary(edges, summary));
        } else if patch.is_empty() {
            #[cfg(test)]
            { self.boundary_work.shared_mixed_spans += 1; }
            self.append_span(span.clone());
        } else {
            let patch_end = patch_start + patch.len();
            let prefix = patch_start;
            let suffix = span.len - patch_end;
            let substantial = |len: usize| len == 0 || len.saturating_mul(4) >= span.page.len;
            if span.len >= PAGE_LEN / 4
                && prefix + suffix >= span.len / 2
                && substantial(prefix) && substantial(suffix)
            {
                if prefix != 0 {
                    #[cfg(test)]
                    { self.boundary_work.adopted_slice_summaries += 1; }
                    self.append_span(span.shared_slice_with_summary(0..patch_start, prefix_summary?));
                }
                if patch.len() == 1 {
                    self.append_uniform(decode(self.len, patch[0]), 1);
                } else {
                    self.append_span(Page::from_edges(patch.into_vec()));
                }
                if suffix != 0 {
                    #[cfg(test)]
                    { self.boundary_work.adopted_slice_summaries += 1; }
                    self.append_span(span.shared_slice_with_summary(patch_end..span.len, suffix_summary?));
                }
                #[cfg(test)]
                { self.boundary_work.sparse_mixed_spans += 1; }
            } else {
                let summary = patched_summary(prefix_summary, patch_start, &patch, suffix_summary);
                let mut edges = Vec::with_capacity(span.len);
                edges.extend((0..patch_start).map(|index| span.distance(index)));
                edges.extend_from_slice(&patch);
                edges.extend((patch_end..span.len).map(|index| span.distance(index)));
                #[cfg(test)]
                { self.boundary_work.adopted_dense_summaries += 1; }
                self.append_span(Page::from_edges_with_summary(edges, summary));
            }
        }
        Some(())
    }

    fn adopt_retained_tree(&mut self, node: &Tree, base: usize, start: usize,
        plan: &RecordSplicePlan) -> Option<()> {
        if node.summary.internal(base, start)
            || node.summary.retained(base, node.len, self.len, plan)
        {
            self.append_tree(node, true);
            return Some(());
        }
        if let Some(anchor) = node.summary.uniform() {
            let original = encode(base, anchor.parent(base));
            let distance = Self::retained_distance(base, original, start, self.len, plan)?;
            if distance == original {
                self.append_tree(node, true);
            } else {
                self.append_uniform(decode(self.len, distance), node.len);
            }
            return Some(());
        }
        match &node.kind {
            Kind::Leaf(spans) => {
                let mut base = base;
                for span in spans {
                    self.adopt_retained_span(span, base, start, plan)?;
                    base += span.len;
                }
            }
            Kind::Branch(left, right) => {
                self.adopt_retained_tree(left, base, start, plan)?;
                self.adopt_retained_tree(right, base + left.len, start, plan)?;
            }
        }
        Some(())
    }

    /// Validate and adopt retained parent topology together, while the
    /// candidate is detached. Failure discards only this candidate.
    pub(super) fn adopt_retained(&mut self, source: &Self, range: Range<usize>,
        plan: &RecordSplicePlan) -> Option<()> {
        if range.is_empty() { return Some(()); }
        if range.end > source.len || plan.retained_range(range.clone())?.start != self.len {
            return None;
        }
        if let Some(selected) = source.selected(&range) {
            self.adopt_retained_tree(&selected, range.start, range.start, plan)?;
        }
        let sealed = source.sealed_len();
        for index in range.start.max(sealed)..range.end {
            let original = source.pending[index - sealed];
            let distance = Self::retained_distance(index, original, range.start, self.len, plan)?;
            self.push_encoded(distance);
        }
        Some(())
    }
    pub(super) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len);
        let sealed = self.sealed_len();
        if len >= sealed {
            self.pending.truncate(len-sealed);
        } else {
            self.pending.clear();
            self.root = self.root.as_ref().and_then(|root| Node::slice(root, 0..len));
        }
        self.len = len;
    }
    pub(super) fn clear(&mut self) {
        self.pending.clear();
        if let Some(root) = self.root.take() { Node::recycle(root, &mut self.pending); }
        self.len = 0;
        #[cfg(test)]
        { self.boundary_work = BoundaryParentWork::default(); }
    }
    pub(super) fn trim_for_reuse(&mut self, _current: &Self) {}
    pub(super) fn trim(&mut self, aggressive: bool) {
        if aggressive { self.pending.shrink_to_fit(); }
    }
    #[cfg(test)]
    pub(super) fn boundary_work(&self) -> BoundaryParentWork { self.boundary_work }
    #[cfg(test)]
    fn physical_pages(&self) -> Vec<&Rc<Page>> {
        let mut pages = Vec::new();
        if let Some(root) = &self.root { root.physical_pages(&mut pages); }
        pages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocated_internal_pages_share_and_external_edges_remap() {
        let mut source = ParentStore::default();
        source.push(None);
        for _ in 1..PAGE_LEN * 3 {
            source.push(Some(DispatchNodeId(0)));
        }
        source.freeze();

        let mut target = ParentStore::default();
        target.push(None);
        target.push(Some(DispatchNodeId(0)));
        let mut external = 0;
        target.replay(&source, 0..source.len(), |parent| {
            assert!(parent.is_none());
            external += 1;
            Some(DispatchNodeId(1))
        });
        assert_eq!(external, 1);
        assert_eq!(target.parent(2), Some(DispatchNodeId(1)));
        assert_eq!(target.parent(PAGE_LEN * 2 + 1), Some(DispatchNodeId(2)));
        assert!(target.physical_pages().iter().any(|page| Rc::ptr_eq(page, source.physical_pages()[1])));
        assert_eq!(target.iter(3..target.len()).collect::<Vec<_>>(),
            vec![Some(DispatchNodeId(2)); source.len() - 1]);

        target.truncate(PAGE_LEN + 17);
        target.push(Some(DispatchNodeId(0)));
        assert_eq!(target.parent(PAGE_LEN + 17), Some(DispatchNodeId(0)));
        source.clear();
        assert_eq!(target.parent(PAGE_LEN + 16), Some(DispatchNodeId(2)));
    }

    fn assert_external_parents(store: &ParentStore, range: Range<usize>) {
        let expected: Vec<_> = store
            .iter(range.clone())
            .filter(|parent| parent.is_none_or(|parent| parent.0 < range.start))
            .collect();
        let mut actual = Vec::new();
        assert!(store.all_external_parents(range.clone(), |parent| {
            actual.push(parent);
            true
        }));
        assert_eq!(actual, expected);
        assert_eq!(
            store.all_external_parents(range, |_| false),
            expected.is_empty()
        );
    }

    #[test]
    fn uniform_parent_boundary_replay_skips_stable_sibling_edges() {
        let mut source = ParentStore::default();
        source.push(None);
        for _ in 1..262_145 { source.push(Some(DispatchNodeId(0))); }
        source.freeze();
        let range = 9..source.len();
        let mut validations = 0;
        assert!(source.all_external_parents_boundary(range.clone(), |parent| {
            assert_eq!(parent, Some(DispatchNodeId(0)));
            validations += 1;
            true
        }));
        assert!(validations < 64);
        let mut target = ParentStore::default();
        target.push(None);
        target.push(Some(DispatchNodeId(0)));
        target.adopt_forest(&source, range.clone(), Some(DispatchNodeId(0)), DispatchNodeId(1)).unwrap();
        let work = target.boundary_work();
        assert_eq!(work.visited_edges, 0);
        assert!(work.uniform_runs < 64);
        assert_eq!(target.len(), range.len() + 2);
        assert!(target.iter(2..target.len()).all(|parent| parent == Some(DispatchNodeId(1))));
    }

    #[test]
    fn exact_mixed_forest_adopts_unchanged_pages_without_distance_checks() {
        let mut source = ParentStore::default();
        source.push(None);
        for index in 1..PAGE_LEN * 4 {
            source.push(Some(DispatchNodeId(if index % 7 == 0 { 0 } else { index - 1 })));
        }
        source.freeze();
        let mut target = ParentStore::default();
        target.push(None);
        target.adopt_forest(&source, 1..source.len(), Some(DispatchNodeId(0)),
            DispatchNodeId(0)).unwrap();
        assert_eq!(target.boundary_work().forest_distance_checks, 0);
        assert_eq!(target.boundary_work().visited_edges, 0);
        assert_eq!(target.iter(0..target.len()).collect::<Vec<_>>(),
            source.iter(0..source.len()).collect::<Vec<_>>());
        assert!(target.physical_pages().iter().any(|page| Rc::ptr_eq(page, source.physical_pages()[2])));
    }

    #[test]
    fn mixed_forest_sparse_and_dense_adoption_keep_native_summaries() {
        let mut source = ParentStore::default();
        source.push(None);
        let sparse = PAGE_LEN + PAGE_LEN / 2;
        for index in 1..PAGE_LEN * 3 {
            let parent = if index == sparse || (index >= PAGE_LEN * 2 && index % 7 == 0) {
                0
            } else { index - 1 };
            source.push(Some(DispatchNodeId(parent)));
        }
        source.freeze();
        let mut target = ParentStore::default();
        target.push(None);
        target.push(Some(DispatchNodeId(0)));
        target.adopt_forest(&source, 1..source.len(), Some(DispatchNodeId(0)),
            DispatchNodeId(0)).unwrap();
        let work = target.boundary_work();
        assert!(work.sparse_mixed_spans > 0);
        assert!(work.adopted_slice_summaries >= 2);
        assert!(work.adopted_dense_summaries > 0);
        for index in 1..source.len() {
            let parent = source.parent(index).unwrap().0;
            assert_eq!(target.parent(index + 1), Some(DispatchNodeId(if parent == 0 { 0 } else { parent + 1 })));
        }
        let mut again = ParentStore::default();
        again.push(None);
        again.adopt_forest(&target, 1..target.len(), Some(DispatchNodeId(0)),
            DispatchNodeId(0)).unwrap();
        assert_eq!(again.iter(0..again.len()).collect::<Vec<_>>(),
            target.iter(0..target.len()).collect::<Vec<_>>());
        assert_eq!(again.boundary_work().visited_edges, 0);
    }

    #[test]
    fn saturated_mixed_forest_preserves_internal_anchors_and_rejects_wrong_attachment() {
        let mut source = ParentStore::default();
        source.push(None);
        for index in 1..PAGE_LEN * 2 {
            let parent = if index < PAGE_LEN { index - 1 }
                else { match index % 5 { 0 => 0, 1 => 100, 2 => 200, 3 => 300, _ => index - 1 } };
            source.push(Some(DispatchNodeId(parent)));
        }
        source.freeze();
        let mut target = ParentStore::default();
        target.push(None);
        target.push(Some(DispatchNodeId(0)));
        target.adopt_forest(&source, 1..source.len(), Some(DispatchNodeId(0)),
            DispatchNodeId(0)).unwrap();
        assert!(target.boundary_work().adopted_dense_summaries > 0);
        for index in 1..source.len() {
            let parent = source.parent(index).unwrap().0;
            assert_eq!(target.parent(index + 1), Some(DispatchNodeId(if parent == 0 { 0 } else { parent + 1 })));
        }

        let mut invalid = ParentStore::default();
        invalid.push(None);
        assert!(invalid.adopt_forest(&source, PAGE_LEN..source.len(),
            Some(DispatchNodeId(0)), DispatchNodeId(0)).is_none());
    }

    #[test]
    fn forest_adoption_rejects_an_unowned_external_parent() {
        let mut source = ParentStore::default();
        source.push(None);
        source.push(Some(DispatchNodeId(0)));
        source.push(Some(DispatchNodeId(1)));
        source.push(Some(DispatchNodeId(0)));
        source.freeze();
        let mut target = ParentStore::default();
        target.push(None);
        // Children at 2 and 3 have two different external owners.
        assert!(target.adopt_forest(&source, 2..4, Some(DispatchNodeId(1)), DispatchNodeId(0)).is_none());
        assert_eq!(target.len(), 1);
        assert_eq!(target.boundary_work().visited_edges, 0);
        assert_eq!(source.parent(2), Some(DispatchNodeId(1)));
        assert_eq!(source.parent(3), Some(DispatchNodeId(0)));
    }

    #[test]
    fn exact_mixed_boundary_validation_uses_only_distinct_external_anchors() {
        let mut source = ParentStore::default();
        source.push(None);
        source.push(Some(DispatchNodeId(0)));
        for index in 2..PAGE_LEN * 4 {
            let parent = if index == 2 || index % 4 == 0 { 0 }
                else if index % 4 == 1 { 1 }
                else { index - 1 };
            source.push(Some(DispatchNodeId(parent)));
        }
        source.freeze();
        let range = 2..source.len();
        let mut actual = Vec::new();
        assert!(source.all_external_parents_boundary(range.clone(), |parent| {
            actual.push(parent);
            true
        }));
        assert_eq!(actual, [Some(DispatchNodeId(0)), Some(DispatchNodeId(1))]);
        assert!(!source.all_external_parents_boundary(range, |parent| parent != Some(DispatchNodeId(1))));
    }

    #[test]
    fn incremental_slice_summary_matches_scalar_after_rebasing() {
        let distances = [9, 1, 11, NO_PARENT, 2, 1, 15, 3, 1];
        for start in 0..distances.len() {
            for end in start + 1..=distances.len() {
                let mut summary = None;
                for (offset, &distance) in distances[start..end].iter().enumerate() {
                    Summary::accumulate(&mut summary, offset, distance);
                }
                let actual = summary.unwrap();
                let expected = Summary::from_distances(distances[start..end].iter().copied());
                assert_eq!(actual.minimum, expected.minimum);
                assert_eq!(actual.external_second, expected.external_second);
                assert_eq!(actual.uniform, expected.uniform);
            }
        }
    }

    #[test]
    fn bounded_external_anchors_are_exact_or_conservative() {
        assert_eq!(std::mem::size_of::<Summary>(), 24);
        let summary = Summary::from_distances([9, 2, 11, 1].into_iter());
        // Relative anchors -9, -1, -9, 2.
        assert_eq!(summary.minimum, -9);
        assert_eq!(summary.external_second, -1);
        assert_eq!(summary.uniform(), None);
        let saturated = Summary::from_distances([9, 2, 5, 1].into_iter());
        assert_eq!(saturated.external_second, UNKNOWN_EXTERNAL);
        let plan = RecordSplicePlan::new(100, 1, &[(5..6, 0..1)]).unwrap();
        assert!(summary.retained(10, 4, 10, &plan));
        let retired = RecordSplicePlan::new(100, 1, &[(1..2, 0..1)]).unwrap();
        assert!(!summary.retained(10, 4, 10, &retired));

        // A shifted right subtree with unknown anchors can become
        // entirely internal, allowing exact coverage at the parent.
        let left = Summary::from_distances([1].into_iter());
        let merged = Summary::merge(left, saturated, 10);
        assert_eq!(merged.minimum, -1);
        assert_eq!(merged.external_second, NO_SECOND);
    }

    #[test]
    fn retained_parent_adoption_shares_mixed_pages_and_rejects_retired_edges() {
        const N: usize = PAGE_LEN * 64;
        let mut old = ParentStore::default();
        old.push(None);
        for index in 1..N {
            // Mixed chain/sibling edges within the same native pages.
            old.push(Some(DispatchNodeId(if index % 7 == 0 { 0 } else { index - 1 })));
        }
        old.freeze();

        let identity = RecordSplicePlan::new(N, 0, &[]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..N, &identity).unwrap();
        assert_eq!(target.boundary_work().visited_edges, 0);
        assert!(Rc::ptr_eq(target.root.as_ref().unwrap(), old.root.as_ref().unwrap()));

        // A same-size replacement whose retired node has no surviving
        // child. Every retained distance is identical, despite the gap.
        let cut = 6;
        let same = RecordSplicePlan::new(N, 1, &[(cut..cut+1, 0..1)]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..cut, &same).unwrap();
        target.push(Some(DispatchNodeId(0)));
        target.adopt_retained(&old, cut+1..N, &same).unwrap();
        assert_eq!(target.boundary_work().changed_edges, 0);
        assert_eq!(target.boundary_work().visited_edges, 0);
        assert!(target.physical_pages().iter().any(|page| Rc::ptr_eq(page, old.physical_pages()[10])));
        assert_eq!(target.iter(cut+1..N).collect::<Vec<_>>(),
            old.iter(cut+1..N).collect::<Vec<_>>());

        let variable = RecordSplicePlan::new(N, 3, &[(cut..cut+1, 0..3)]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..cut, &variable).unwrap();
        for _ in 0..3 { target.push(Some(DispatchNodeId(0))); }
        target.adopt_retained(&old, cut+1..N, &variable).unwrap();
        for index in cut+1..N {
            let parent = old.parent(index).unwrap().0;
            assert_eq!(target.parent(index+2), Some(DispatchNodeId(if parent > cut { parent+2 } else { parent })));
        }
        assert!(target.boundary_work().changed_edges > 0);
        assert!(target.boundary_work().changed_edges < target.boundary_work().visited_edges);

        let bad = RecordSplicePlan::new(N, 0, &[(1..2, 0..0)]).unwrap();
        let mut rejected = ParentStore::default();
        rejected.adopt_retained(&old, 0..1, &bad).unwrap();
        assert!(rejected.adopt_retained(&old, 2..N, &bad).is_none());
        assert_eq!(old.parent(2), Some(DispatchNodeId(1)));
    }

    #[test]
    fn mixed_parent_adoption_remaps_each_exact_external_anchor_once_per_span() {
        const N: usize = PAGE_LEN * 2;
        let cut = 2;
        let mut old = ParentStore::default();
        old.push(None);
        for index in 1..N {
            let parent = if index == cut + 1 || index % 4 == 0 { 0 }
                else if index > 1 && index % 4 == 1 { 1 }
                else { index - 1 };
            old.push(Some(DispatchNodeId(parent)));
        }
        old.freeze();
        let plan = RecordSplicePlan::new(N, 2, &[(cut..cut + 1, 0..2)]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..cut, &plan).unwrap();
        target.push(Some(DispatchNodeId(0)));
        target.push(Some(DispatchNodeId(0)));
        target.adopt_retained(&old, cut + 1..N, &plan).unwrap();
        for index in cut + 1..N {
            let parent = old.parent(index).unwrap().0;
            assert_eq!(target.parent(index + 1),
                Some(DispatchNodeId(if parent > cut { parent + 1 } else { parent })));
        }
        let work = target.boundary_work();
        assert!(work.changed_edges > 100);
        assert!((1..=4).contains(&work.external_parent_lookups));
        assert_eq!(work.scalar_parent_decodes, 0);
        assert!(work.exact_distance_checks > 0);
    }

    #[test]
    fn sparse_retained_parent_patch_keeps_both_stable_page_slices() {
        const N: usize = PAGE_LEN * 2;
        let cut = 1;
        let patched = PAGE_LEN + PAGE_LEN / 2;
        let mut old = ParentStore::default();
        old.push(None);
        for index in 1..N {
            let parent = if index == cut + 1 || index == patched { 0 } else { index - 1 };
            old.push(Some(DispatchNodeId(parent)));
        }
        old.freeze();
        let backing = old.physical_pages()[1].clone();
        let plan = RecordSplicePlan::new(N, 2, &[(cut..cut + 1, 0..2)]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..cut, &plan).unwrap();
        target.push(Some(DispatchNodeId(0)));
        target.push(Some(DispatchNodeId(0)));
        target.adopt_retained(&old, cut + 1..N, &plan).unwrap();
        assert_eq!(target.len(), N + 1);
        assert!(target.boundary_work().sparse_mixed_spans >= 1);
        assert!(target.boundary_work().adopted_slice_summaries >= 2);
        assert_eq!(target.boundary_work().scalar_parent_decodes, 0);
        assert!(target.physical_pages().iter().filter(|page| Rc::ptr_eq(page, &backing)).count() >= 2);
        for index in cut + 1..N {
            let parent = old.parent(index).unwrap().0;
            assert_eq!(target.parent(index + 1),
                Some(DispatchNodeId(if parent > cut { parent + 1 } else { parent })));
        }
        assert_eq!(old.parent(patched), Some(DispatchNodeId(0)));
        // Truncating a shared fragment must leave the source intact.
        target.truncate(patched + 1);
        assert_eq!(old.len(), N);
        assert_eq!(target.parent(patched), Some(DispatchNodeId(patched - 1)));
    }

    #[test]
    fn saturated_external_anchor_summary_still_shares_unchanged_mixed_pages() {
        const N: usize = PAGE_LEN * 4;
        let mut old = ParentStore::default();
        old.push(None);
        for index in 1..N {
            let parent = if index == 7 { 0 } else {
                match index % 8 {
                    0 => 0,
                    1 if index > 1 => 1,
                    2 if index > 2 => 2,
                    _ => index - 1,
                }
            };
            old.push(Some(DispatchNodeId(parent)));
        }
        old.freeze();
        let same = RecordSplicePlan::new(N, 1, &[(6..7, 0..1)]).unwrap();
        let mut target = ParentStore::default();
        target.adopt_retained(&old, 0..6, &same).unwrap();
        target.push(Some(DispatchNodeId(0)));
        target.adopt_retained(&old, 7..N, &same).unwrap();
        assert_eq!(target.boundary_work().changed_edges, 0);
        assert!(target.boundary_work().shared_mixed_spans > 0);
        assert_eq!(target.iter(7..N).collect::<Vec<_>>(), old.iter(7..N).collect::<Vec<_>>());
    }

    #[test]
    fn mixed_boundary_parent_replay_matches_scalar_for_cut_and_relocated_subtrees() {
        let mut source = ParentStore::default();
        source.push(None);
        // Deliberately mix uniform sibling runs, chains, and disjoint
        // ancestor depths. Internal and external parents must both survive.
        for index in 1..PAGE_LEN * 40 + 71 {
            let parent = if index % 1031 == 0 { 0 }
                else if index % 8 < 4 { index - 1 }
                else { index - (index % 8) };
            source.push(Some(DispatchNodeId(parent)));
        }
        source.freeze();
        for start in [1, 7, PAGE_LEN-1, PAGE_LEN+19, PAGE_LEN*20+3] {
            let range = start..source.len()-7;
            let mut external = Vec::new();
            assert!(source.all_external_parents_boundary(range.clone(), |parent| {
                external.push(parent);
                true
            }));
            let expected = source.iter(range.clone()).map(|parent| {
                Some(parent.filter(|parent| range.contains(&parent.0))
                    .map_or(DispatchNodeId(0), |parent| DispatchNodeId(1+parent.0-range.start)))
            }).collect::<Vec<_>>();
            let mut target = ParentStore::default();
            target.push(None);
            target.replay_boundary(&source, range.clone(), |_| Some(DispatchNodeId(0)));
            assert_eq!(target.iter(1..target.len()).collect::<Vec<_>>(), expected);
            // The batched predicate must reject any external parent that
            // the scalar path would reject, irrespective of multiplicity.
            for parent in external {
                assert!(!source.all_external_parents_boundary(range.clone(), |candidate| candidate != parent));
            }
        }
    }

    #[test]
    fn external_parent_validation_matches_scalar_after_splicing() {
        let mut source = ParentStore::default();
        source.push(None);
        for index in 1..PAGE_LEN * 3 + 19 {
            let parent = if index % 1031 == 0 { 0 } else { index - 1 };
            source.push(Some(DispatchNodeId(parent)));
        }
        for start in [0, 1, PAGE_LEN - 1, PAGE_LEN, PAGE_LEN + 7, PAGE_LEN * 3 + 5] {
            for end in [start, (start + 11).min(source.len()), source.len()] {
                assert_external_parents(&source, start..end);
            }
        }

        let mut target = ParentStore::default();
        target.push(None);
        target.push(Some(DispatchNodeId(0)));
        target.replay(&source, 17..source.len() - 4, |_| Some(DispatchNodeId(1)));
        target.freeze();
        target.truncate(PAGE_LEN * 2 + 13);
        target.push(Some(DispatchNodeId(0)));
        for start in [0, 2, PAGE_LEN, PAGE_LEN + 5, target.len() - 1] {
            assert_external_parents(&target, start..target.len());
        }
    }

    #[test]
    fn partial_ranges_resolve_all_external_edges_after_repeated_relocation() {
        let mut source = ParentStore::default();
        source.push(None);
        for index in 1..PAGE_LEN * 3 + 7 {
            source.push(Some(DispatchNodeId(if index % 17 == 0 { 0 } else { index - 1 })));
        }
        let mut first = ParentStore::default();
        first.push(None);
        let range = 91..source.len() - 3;
        let expected: Vec<_> = source.iter(range.clone()).map(|parent| {
            Some(DispatchNodeId(parent.filter(|parent| range.contains(&parent.0))
                .map_or(0, |parent| 1 + parent.0 - range.start)))
        }).collect();
        first.replay(&source, range, |_| Some(DispatchNodeId(0)));
        assert_eq!(first.iter(1..first.len()).collect::<Vec<_>>(), expected);
        first.freeze();
        let mut second = ParentStore::default();
        second.replay(&first, 0..first.len(), |parent| parent);
        assert_eq!(first.iter(0..first.len()).collect::<Vec<_>>(),
            second.iter(0..second.len()).collect::<Vec<_>>());
    }
}
