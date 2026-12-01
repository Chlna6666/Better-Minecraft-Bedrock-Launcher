mod parents;

use parents::ParentStore;
use super::DispatchActionListener;
use crate::fast::interactivity::SharedListeners;
use crate::{
    ActionRegistry, App, DispatchPhase, EntityId, FocusId, KeyContext, Keymap,
    ModifiersChangedEvent, Window,
};
use collections::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use crate::window::native_occurrences::{OccurrenceDirectory, OccurrenceId, OccurrencePage, OccurrenceSpan, OccurrenceWriter};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    ops::{Index, Range},
    rc::Rc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct DispatchNodeId(pub(crate) usize);

pub(crate) struct DispatchTree {
    pub(super) node_stack: Vec<DispatchNodeId>,
    pub(crate) context_stack: Vec<KeyContext>,
    pub(super) view_stack: Vec<EntityId>,
    nodes: NodeStore,
    // Dense topology is independent of immutable listener/context payload.
    parents: ParentStore,
    // The sparse route stream owns occurrence runs in dispatch order.
    // The two authoritative maps use stable logical identities, never
    // ranks. No route is re-registered solely because its rank shifts.
    route_nodes: RouteOrder,
    focusable_node_ids: FxHashMap<FocusId, OccurrenceId>,
    view_node_ids: FxHashMap<EntityId, OccurrenceId>,
    // The normal unique-route case can undo a suffix without rebuilding
    // either map. Collisions (including deferred registrations) retain the
    // original logical-order restoration semantics.
    focus_routes_may_shadow: bool,
    view_routes_may_shadow: bool,
    pub(super) keymap: Rc<RefCell<Keymap>>,
    pub(super) action_registry: Rc<ActionRegistry>,
}

#[derive(Clone, Default)]
pub(crate) struct DispatchNode {
    pub(crate) key_listeners: SharedListeners<KeyListener>,
    pub(crate) action_listeners: SharedListeners<DispatchActionListener>,
    pub(crate) modifiers_changed_listeners: SharedListeners<ModifiersChangedListener>,
    pub(crate) context: Option<KeyContext>,
    pub(super) focus_id: Option<FocusId>,
    pub(super) view_id: Option<EntityId>,
}

// One reference per bounded page, never per node. Rc is intentional: event
// callbacks are UI-thread-owned and must not acquire atomic references.
const NODE_PAGE_LEN: usize = 128;
const NO_PARENT: u32 = u32::MAX;

#[derive(Clone)]
struct NodeSpan {
    owner: Rc<Vec<DispatchNode>>,
    start: usize,
    len: usize,
    first: OccurrenceId,
}

impl OccurrencePage for NodeSpan {
    fn len(&self) -> usize { self.len }
    fn first(&self) -> OccurrenceId { self.first }
    fn slice(&self, range: Range<usize>) -> Self {
        Self { owner: self.owner.clone(), start: self.start + range.start,
            len: range.len(), first: self.first.advance(range.start) }
    }
}

impl NodeSpan {
    #[cfg(test)]
    fn records(&self, base: usize, range: Range<usize>) -> &[DispatchNode] {
        let start = self.start + range.start.max(base) - base;
        let end = self.start + range.end.min(base+self.len) - base;
        &self.owner[start..end]
    }
}

#[derive(Default)]
struct NodeStore {
    spans: OccurrenceDirectory<NodeSpan>,
    pending: Vec<DispatchNode>,
    pending_first: Option<OccurrenceId>,
    writer: OccurrenceWriter,
    len: usize,
}

impl NodeStore {
    fn len(&self) -> usize { self.len }
    fn is_empty(&self) -> bool { self.len == 0 }
    fn capacity(&self) -> usize { self.spans.capacity() + self.pending.capacity() }

    fn identity_at(&self, index: usize) -> Option<OccurrenceId> {
        if index >= self.len { return None; }
        let sealed = self.spans.weight();
        if index >= sealed { return Some(self.pending_first?.advance(index - sealed)); }
        self.spans.identity_at(index)
    }

    fn resolve_identity(&self, id: OccurrenceId) -> Option<usize> {
        if let Some(first) = self.pending_first {
            if let Some(local) = first.local(id, self.pending.len()) { return Some(self.spans.weight() + local); }
        }
        self.spans.resolve(id)
    }

    fn push(&mut self, node: DispatchNode) {
        self.pack_sparse_tail();
        self.push_pending(node);
    }

    #[inline]
    fn push_pending(&mut self, node: DispatchNode) {
        let id = self.writer.reserve(1);
        if self.pending_first.is_some_and(|first| first.advance(self.pending.len()) != id) {
            self.seal_pending();
        }
        if self.pending.is_empty() { self.pending_first = Some(id); }
        self.pending.push(node);
        self.len += 1;
        if self.pending.len() == NODE_PAGE_LEN { self.seal_pending(); }
    }

    fn pack_sparse_tail(&mut self) {
        if !self.pending.is_empty() { return; }
        let Some(last) = self.spans.last() else { return; };
        if last.len * 4 >= last.owner.len() || !self.writer.can_append(last.first.advance(last.len), 1) { return; }
        let last = self.spans.pop_last().unwrap();
        self.pending_first = Some(last.first);
        self.pending.extend_from_slice(&last.owner[last.start..last.start+last.len]);
    }

    fn freeze(&mut self) {
        self.pack_sparse_tail();
        self.seal_pending();
    }

    fn seal_pending(&mut self) {
        if self.pending.is_empty() { return; }
        let nodes = std::mem::take(&mut self.pending);
        let len = nodes.len();
        self.spans.push(NodeSpan { owner: Rc::new(nodes), start: 0, len,
            first: self.pending_first.take().expect("pending dispatch identity") });
    }

    #[cfg(test)]
    fn slices(&self, range: Range<usize>) -> impl Iterator<Item = &[DispatchNode]> {
        assert!(range.start <= range.end && range.end <= self.len);
        let pending_start = self.len - self.pending.len();
        let tail = &self.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)];
        self.spans.range(range.clone()).map(move |(base, span)| span.records(base, range.clone()))
            .chain(std::iter::once(tail)).filter(|slice| !slice.is_empty())
    }

    #[cfg(test)]
    fn iter(&self) -> impl Iterator<Item = &DispatchNode> {
        self.slices(0..self.len).flatten()
    }

    fn share(&mut self, source: &Self, range: Range<usize>) {
        assert!(range.start <= range.end && range.end <= source.len);
        if range.is_empty() { return; }
        for (base, span) in source.spans.range(range.clone()) {
            let begin = range.start.max(base);
            let end = range.end.min(base+span.len);
            let start = span.start + begin - base;
            let len = end - begin;
            let adjacent = self.pending.is_empty() && self.spans.last().is_some_and(|last|
                Rc::ptr_eq(&last.owner, &span.owner) && last.start + last.len == start
                    && self.writer.can_append(last.first.advance(last.len), len));
            if adjacent {
                self.writer.reserve(len);
                self.len += len;
                self.spans.extend_last(|last| last.len += len);
                continue;
            }
            self.pack_sparse_tail();
            if !self.pending.is_empty() && len * 4 < span.owner.len() {
                for node in &span.owner[start..start+len] { self.push_pending(node.clone()); }
                continue;
            }
            self.seal_pending();
            self.len += len;
            self.spans.push(NodeSpan { owner: span.owner.clone(), start, len, first: self.writer.reserve(len) });
        }
        let pending_start = source.len - source.pending.len();
        for node in &source.pending[range.start.saturating_sub(pending_start)..range.end.saturating_sub(pending_start)] {
            self.push(node.clone());
        }
    }

    fn share_boundary(&mut self, source: &Self, range: Range<usize>) {
        debug_assert!(self.pending.is_empty() && source.pending.is_empty());
        self.len += range.len();
        self.spans.append_slice(&source.spans, range);
    }

    fn get(&self, index: usize) -> Option<&DispatchNode> {
        if index >= self.len { return None; }
        let pending_start = self.spans.weight();
        if index >= pending_start { return self.pending.get(index - pending_start); }
        let (span, offset) = self.spans.locate(index)?;
        span.owner.get(span.start + offset)
    }

    fn get_mut(&mut self, index: usize) -> &mut DispatchNode {
        assert!(index < self.len);
        let pending_start = self.spans.weight();
        if index >= pending_start { return &mut self.pending[index - pending_start]; }
        let (span, offset) = self.spans.payload_mut(index).expect("dispatch occurrence");
        // Detach just the owning native directory path and one payload page.
        &mut Rc::make_mut(&mut span.owner)[span.start + offset]
    }

    fn truncate(&mut self, len: usize) {
        assert!(len <= self.len);
        if len == self.len { return; }
        let pending_start = self.spans.weight();
        if len >= pending_start {
            self.pending.truncate(len - pending_start);
            if self.pending.is_empty() { self.pending_first = None; }
            else { self.seal_pending(); }
        } else {
            self.pending.clear();
            self.pending_first = None;
            self.spans.truncate(len);
        }
        self.len = len;
    }

    fn clear(&mut self) {
        self.pending.clear();
        let pending = &mut self.pending;
        self.spans.clear(|span| {
            if let Ok(mut nodes) = Rc::try_unwrap(span.owner)
                && nodes.capacity() > pending.capacity()
            {
                nodes.clear();
                *pending = nodes;
            }
        });
        self.pending_first = None;
        self.writer.clear();
        self.len = 0;
    }

    fn trim_for_reuse(&mut self, _current: &Self) {}
    fn trim(&mut self, aggressive: bool) {
        if aggressive { self.pending.shrink_to_fit(); }
    }
}

impl Index<usize> for NodeStore {
    type Output = DispatchNode;
    fn index(&self, index: usize) -> &DispatchNode {
        self.get(index).expect("valid dispatch node")
    }
}

/// Sparse, ordered runs of routed native nodes. This replaces the old
/// absolute rank vector; it is not an additional index of every node.
#[derive(Clone)]
struct RouteRun {
    first: OccurrenceId,
    len: usize,
}

impl OccurrencePage for RouteRun {
    fn len(&self) -> usize { self.len }
    fn first(&self) -> OccurrenceId { self.first }
    fn slice(&self, range: Range<usize>) -> Self {
        Self { first: self.first.advance(range.start), len: range.len() }
    }
}

#[derive(Default)]
struct RouteOrder(OccurrenceDirectory<RouteRun>);

impl RouteOrder {
    fn len(&self) -> usize { self.0.weight() }
    fn last_id(&self) -> Option<OccurrenceId> {
        self.0.last().map(|run| run.first.advance(run.len - 1))
    }
    fn capacity(&self) -> usize { self.0.capacity() }
    fn clear(&mut self) { self.0.clear(|_| {}); }

    fn lower_bound(&self, nodes: &NodeStore, rank: usize) -> usize {
        let mut lo = 0;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let id = self.0.identity_at(mid).expect("live route occurrence");
            let at = nodes.resolve_identity(id).expect("live routed node");
            if at < rank { lo = mid + 1; } else { hi = mid; }
        }
        lo
    }

    fn ordered_range(&self, nodes: &NodeStore, range: Range<usize>) -> Range<usize> {
        self.lower_bound(nodes, range.start)..self.lower_bound(nodes, range.end)
    }

    // A run certifies consecutive occurrence IDs *and* consecutive
    // logical node ranks. Fresh writer blocks can resume after adopting
    // an unrelated retained partition, so ID adjacency alone is not proof.
    fn append(&mut self, id: OccurrenceId, adjacent_rank: bool) {
        if adjacent_rank && self.0.last().is_some_and(|run| run.first.advance(run.len) == id) {
            self.0.extend_last(|run| run.len += 1);
        } else {
            self.0.push(RouteRun { first: id, len: 1 });
        }
    }

    fn register(&mut self, nodes: &NodeStore, rank: usize, id: OccurrenceId) {
        let previous = rank.checked_sub(1).and_then(|rank| nodes.identity_at(rank));
        let last = self.last_id();
        if rank + 1 == nodes.len()
            || last.is_none_or(|last| nodes.resolve_identity(last).expect("live route tail") < rank)
        {
            self.append(id, last.is_some() && last == previous);
            return;
        }
        // Deferred prepaint may register a route on an earlier node.
        let at = self.lower_bound(nodes, rank);
        if self.0.identity_at(at) != Some(id) {
            self.0.insert(at, RouteRun { first: id, len: 1 });
        }
    }

    fn append_retained(&mut self, source: &Self, nodes: &NodeStore, range: Range<usize>) {
        let ordered = source.ordered_range(nodes, range);
        self.0.append_slice(&source.0, ordered);
    }

    fn positions<'a>(&'a self, nodes: &'a NodeStore, range: Range<usize>) -> impl Iterator<Item = usize> + 'a {
        let ordered = self.ordered_range(nodes, range);
        self.0.range(ordered.clone()).flat_map(move |(base, run)| {
            let start = ordered.start.max(base) - base;
            let end = ordered.end.min(base + run.len) - base;
            let rank = nodes.resolve_identity(run.first.advance(start)).expect("live routed run");
            rank..rank + end - start
        })
    }

    fn truncate(&mut self, len: usize) { self.0.truncate(len); }

    #[cfg(test)]
    fn ranks(&self, nodes: &NodeStore) -> Vec<u32> {
        self.positions(nodes, 0..nodes.len()).map(|rank| rank as u32).collect()
    }
}

/// A detached boundary owns candidate topology and only entering routes.
/// Stable maps remain with the live frame until the publication lease
/// succeeds. No stable hash table is cloned, visited, or retained twice.
pub(crate) struct PreparedDispatch {
    tree: DispatchTree,
    retired_focus: FxHashSet<FocusId>,
    retired_views: FxHashSet<EntityId>,
}

impl PreparedDispatch {
    /// Candidate node/parent stores are complete. Route queries must use
    /// the committed tree until the delta has been adopted.
    pub(crate) fn tree(&self) -> &DispatchTree { &self.tree }

    /// The candidate route table contains only entering routes. Walk
    /// actual parent edges in each native source, not a rebuilt map of
    /// all stable views. A shadowed route cannot exclude any owner.
    pub(crate) fn visit_changed_view_ancestors(
        &self, old: &DispatchTree, mut visit: impl FnMut(EntityId),
    ) -> Option<()> {
        if old.view_routes_may_shadow || self.tree.view_routes_may_shadow { return None; }
        for &owner in &self.retired_views {
            let node = old.view_node_id(owner)?;
            for node in std::iter::successors(Some(node), |node| old.parent(*node)) {
                if let Some(owner) = old.node(node).view_id { visit(owner); }
            }
        }
        for &owner in self.tree.view_node_ids.keys() {
            let node = self.tree.view_node_id(owner)?;
            for node in std::iter::successors(Some(node), |node| self.tree.parent(*node)) {
                if let Some(owner) = self.tree.node(node).view_id { visit(owner); }
            }
        }
        Some(())
    }

    pub(crate) fn adopt(mut self, old: &mut DispatchTree) -> DispatchTree {
        let mut focus = std::mem::take(&mut old.focusable_node_ids);
        let mut views = std::mem::take(&mut old.view_node_ids);
        for key in self.retired_focus { focus.remove(&key); }
        for key in self.retired_views { views.remove(&key); }
        focus.extend(self.tree.focusable_node_ids.drain());
        views.extend(self.tree.view_node_ids.drain());
        self.tree.focusable_node_ids = focus;
        self.tree.view_node_ids = views;
        std::mem::replace(old, self.tree)
    }

    #[cfg(test)]
    fn route_updates(&self) -> usize {
        self.retired_focus.len() + self.retired_views.len()
            + self.tree.focusable_node_ids.len() + self.tree.view_node_ids.len()
    }

    #[cfg(test)]
    fn into_test_tree(mut self, old: &DispatchTree) -> DispatchTree {
        // Only the compatibility test helper materializes a standalone
        // candidate with an independent complete route table.
        let mut focus = old.focusable_node_ids.clone();
        let mut views = old.view_node_ids.clone();
        for key in self.retired_focus { focus.remove(&key); }
        for key in self.retired_views { views.remove(&key); }
        focus.extend(self.tree.focusable_node_ids.drain());
        views.extend(self.tree.view_node_ids.drain());
        self.tree.focusable_node_ids = focus;
        self.tree.view_node_ids = views;
        self.tree
    }

    #[cfg(test)]
    pub(crate) fn has_view_route(&self, old: &DispatchTree, owner: EntityId) -> bool {
        self.tree.view_node_ids.contains_key(&owner)
            || (!self.retired_views.contains(&owner) && old.has_view_route(owner))
    }
}

pub(crate) struct ReusedSubtree {
    pub(super) contains_focus: bool,
}

impl ReusedSubtree {

    pub fn contains_focus(&self) -> bool {
        self.contains_focus
    }
}

pub(crate) type KeyListener = Rc<dyn Fn(&dyn Any, DispatchPhase, &mut Window, &mut App)>;
pub(crate) type ModifiersChangedListener =
    Rc<dyn Fn(&ModifiersChangedEvent, &mut Window, &mut App)>;

impl DispatchTree {
    const MIN_RETAINED_CAPACITY: usize = 32;

    pub fn new(keymap: Rc<RefCell<Keymap>>, action_registry: Rc<ActionRegistry>) -> Self {
        Self {
            node_stack: Vec::new(),
            context_stack: Vec::new(),
            view_stack: Vec::new(),
            nodes: NodeStore::default(),
            parents: ParentStore::default(),
            route_nodes: RouteOrder::default(),
            focusable_node_ids: FxHashMap::default(),
            view_node_ids: FxHashMap::default(),
            focus_routes_may_shadow: false,
            view_routes_may_shadow: false,
            keymap,
            action_registry,
        }
    }

    pub fn clear(&mut self) {
        self.node_stack.clear();
        self.context_stack.clear();
        self.view_stack.clear();
        self.nodes.clear();
        self.parents.clear();
        self.route_nodes.clear();
        self.focusable_node_ids.clear();
        self.view_node_ids.clear();
        self.focus_routes_may_shadow = false;
        self.view_routes_may_shadow = false;
    }

    pub(crate) fn retained_capacity(&self) -> usize {
        self.node_stack.capacity()
            + self.context_stack.capacity()
            + self.view_stack.capacity()
            + self.nodes.capacity()
            + self.parents.capacity()
            + self.route_nodes.capacity()
            + self.focusable_node_ids.capacity()
            + self.view_node_ids.capacity()
    }

    pub(crate) fn trim_for_reuse(&mut self, current: &Self) {
        const WATERMARK_MULTIPLIER: usize = 4;
        macro_rules! trim_vec {
            ($field:ident) => {{
                let target = Self::MIN_RETAINED_CAPACITY.max(current.$field.len());
                if self.$field.capacity() > target.saturating_mul(WATERMARK_MULTIPLIER) {
                    self.$field.shrink_to(target);
                }
            }};
        }
        trim_vec!(node_stack);
        trim_vec!(context_stack);
        trim_vec!(view_stack);
        self.parents.trim_for_reuse(&current.parents);
        self.nodes.trim_for_reuse(&current.nodes);

        let focusable_target = Self::MIN_RETAINED_CAPACITY.max(current.focusable_node_ids.len());
        if self.focusable_node_ids.capacity()
            > focusable_target.saturating_mul(WATERMARK_MULTIPLIER)
        {
            self.focusable_node_ids.shrink_to(focusable_target);
        }
        let view_target = Self::MIN_RETAINED_CAPACITY.max(current.view_node_ids.len());
        if self.view_node_ids.capacity() > view_target.saturating_mul(WATERMARK_MULTIPLIER) {
            self.view_node_ids.shrink_to(view_target);
        }
    }

    pub(crate) fn trim_retained_capacity(&mut self, aggressive: bool) {
        let floor = if aggressive {
            0
        } else {
            Self::MIN_RETAINED_CAPACITY
        };
        self.node_stack.shrink_to(floor.max(self.node_stack.len()));
        self.context_stack
            .shrink_to(floor.max(self.context_stack.len()));
        self.view_stack.shrink_to(floor.max(self.view_stack.len()));
        self.parents.trim(aggressive);
        self.nodes.trim(aggressive);
        self.focusable_node_ids
            .shrink_to(floor.max(self.focusable_node_ids.len()));
        self.view_node_ids
            .shrink_to(floor.max(self.view_node_ids.len()));
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn push_node(&mut self) -> DispatchNodeId {
        let parent = self.node_stack.last().copied();
        let node_id = DispatchNodeId(self.nodes.len());

        assert!(node_id.0 < NO_PARENT as usize, "dispatch node index overflow");
        self.parents.push(parent);
        self.nodes.push(DispatchNode::default());
        self.node_stack.push(node_id);
        node_id
    }

    pub fn set_active_node(&mut self, node_id: DispatchNodeId) {
        let next_node_parent = self.parent(node_id);
        while self.node_stack.last().copied() != next_node_parent && !self.node_stack.is_empty() {
            self.pop_node();
        }

        if self.node_stack.last().copied() == next_node_parent {
            self.node_stack.push(node_id);
            let active_node = &self.nodes[node_id.0];
            if let Some(view_id) = active_node.view_id {
                self.view_stack.push(view_id)
            }
            if let Some(context) = active_node.context.clone() {
                self.context_stack.push(context);
            }
        } else {
            debug_assert_eq!(self.node_stack.len(), 0);

            let mut current_node_id = Some(node_id);
            while let Some(node_id) = current_node_id {
                let node = &self.nodes[node_id.0];
                if let Some(context) = node.context.clone() {
                    self.context_stack.push(context);
                }
                if let Some(view_id) = node.view_id {
                    self.view_stack.push(view_id);
                }
                self.node_stack.push(node_id);
                current_node_id = self.parent(node_id);
            }

            self.context_stack.reverse();
            self.view_stack.reverse();
            self.node_stack.reverse();
        }
    }

    pub fn set_key_context(&mut self, context: KeyContext) {
        self.active_node().context = Some(context.clone());
        self.context_stack.push(context);
    }

    fn record_route_node(&mut self, node_id: DispatchNodeId) {
        let id = self.nodes.identity_at(node_id.0).expect("live dispatch node");
        self.route_nodes.register(&self.nodes, node_id.0, id);
    }

    fn view_node_id(&self, view: EntityId) -> Option<DispatchNodeId> {
        self.nodes.resolve_identity(*self.view_node_ids.get(&view)?).map(DispatchNodeId)
    }

    fn focus_node_id(&self, focus: FocusId) -> Option<DispatchNodeId> {
        self.nodes.resolve_identity(*self.focusable_node_ids.get(&focus)?).map(DispatchNodeId)
    }

    pub fn set_focus_id(&mut self, focus_id: FocusId) {
        let node_id = *self.node_stack.last().unwrap();
        let node = self.nodes.get_mut(node_id.0);
        let new_route = node.focus_id.is_none() && node.view_id.is_none();
        self.focus_routes_may_shadow |= node.focus_id.is_some_and(|old| old != focus_id);
        node.focus_id = Some(focus_id);
        if new_route { self.record_route_node(node_id); }
        let id = self.nodes.identity_at(node_id.0).expect("live focus node");
        self.focus_routes_may_shadow |= self.focusable_node_ids
            .insert(focus_id, id).is_some_and(|old| old != id);
    }

    pub fn set_view_id(&mut self, view_id: EntityId) {
        if self.view_stack.last().copied() != Some(view_id) {
            let node_id = *self.node_stack.last().unwrap();
            let node = self.nodes.get_mut(node_id.0);
            let new_route = node.focus_id.is_none() && node.view_id.is_none();
            self.view_routes_may_shadow |= node.view_id.is_some_and(|old| old != view_id);
            node.view_id = Some(view_id);
            if new_route { self.record_route_node(node_id); }
            let id = self.nodes.identity_at(node_id.0).expect("live view node");
            self.view_routes_may_shadow |= self.view_node_ids
                .insert(view_id, id).is_some_and(|old| old != id);
            self.view_stack.push(view_id);
        }
    }

    pub fn pop_node(&mut self) {
        let node = &self.nodes[self.active_node_id().unwrap().0];
        if node.context.is_some() {
            self.context_stack.pop();
        }
        if node.view_id.is_some() {
            self.view_stack.pop();
        }
        self.node_stack.pop();
    }

    /// Validate disjoint removed dispatch intervals and the wrapper of each
    /// gap. Every copied parent must be in the clean partition or the anchor.
    pub(crate) fn can_splice_gaps(&self, outer: Range<usize>, gaps: &[(Range<usize>, EntityId)]) -> bool {
        if outer.start > outer.end || outer.end > self.nodes.len() || gaps.is_empty() {
            return false;
        }
        let anchor = outer.start.checked_sub(1).map(DispatchNodeId);
        let mut cursor = outer.start;
        for (gap, owner) in gaps {
            if cursor >= gap.start || gap.start > gap.end || gap.end > outer.end {
                return false;
            }
            let wrapper = DispatchNodeId(gap.start - 1);
            if self.nodes[wrapper.0].view_id != Some(*owner)
                || self.view_node_id(*owner) != Some(wrapper)
            {
                return false;
            }
            cursor = gap.end;
        }
        // Validate only retained partitions. Most parent edges stay within
        // the same partition and need neither a gap search nor a node lookup.
        let mut start = outer.start;
        for end_and_gap in gaps.iter().map(|(gap, _)| (gap.start, gap.end))
            .chain(std::iter::once((outer.end, outer.end)))
        {
            let (end, next) = end_and_gap;
            if !self.parents.all_external_parents(start..end, |parent| {
                if parent == anchor {
                    return true;
                }
                let Some(parent) = parent else { return false; };
                parent.0 >= outer.start
                    && !gaps.get(gaps.partition_point(|(gap, _)| gap.end <= parent.0))
                        .is_some_and(|(gap, _)| gap.contains(&parent.0))
            }) {
                return false;
            }
            start = next;
        }
        true
    }

    /// Prepare an independent subtree replacement without consuming committed
    /// listener ownership. The new forest must have no parents outside each
    /// replacement range; its roots are attached to an explicit retained node.
    /// Retained external edges must still resolve after all edits.
    #[cfg(test)]
    pub(crate) fn with_spliced_records(
        &self,
        replacement: &Self,
        plan: &crate::window::RecordSplicePlan,
        replacement_parent: DispatchNodeId,
    ) -> Option<Self> {
        self.with_spliced_forests(replacement, plan, &[(None, replacement_parent)])
    }

    /// Each detached forest attaches to its own retained parent. Anchors
    /// belong to the scratch tree and must never appear in the published
    /// tree. The same validation and replay path handles a single forest.
    #[cfg(test)]
    pub(crate) fn with_spliced_forests(
        &self,
        replacement: &Self,
        plan: &crate::window::RecordSplicePlan,
        attachments: &[(Option<DispatchNodeId>, DispatchNodeId)],
    ) -> Option<Self> {
        Some(self.prepare_spliced_forests(replacement, plan, attachments)?.into_test_tree(self))
    }

    pub(crate) fn prepare_spliced_forests(
        &self,
        replacement: &Self,
        plan: &crate::window::RecordSplicePlan,
        attachments: &[(Option<DispatchNodeId>, DispatchNodeId)],
    ) -> Option<PreparedDispatch> {
        use crate::window::SpliceSource;
        if !self.node_stack.is_empty() || !replacement.node_stack.is_empty()
            || !self.nodes.pending.is_empty() || !replacement.nodes.pending.is_empty()
            || !Rc::ptr_eq(&self.keymap, &replacement.keymap)
            || !Rc::ptr_eq(&self.action_registry, &replacement.action_registry)
            || self.focus_routes_may_shadow || self.view_routes_may_shadow
            || replacement.focus_routes_may_shadow || replacement.view_routes_may_shadow
            || !plan.matches_sources(self.len(), replacement.len())
            || plan.len() > NO_PARENT as usize
            || plan.retained_range(0..1) != Some(0..1)
        {
            return None;
        }
        let remap = |node: DispatchNodeId| {
            let end = node.0.checked_add(1)?;
            plan.retained_range(node.0..end).map(|range| DispatchNodeId(range.start))
        };
        let mut parents = SmallVec::<[(Option<DispatchNodeId>, DispatchNodeId); 2]>::new();
        for &(anchor, parent) in attachments {
            // An explicit anchor must exist in the scratch tree. It can
            // have a scratch parent for multiple forests beneath a shared
            // temporary root, but cannot be adopted as part of any edit.
            if anchor.is_some_and(|anchor| anchor.0 >= replacement.len())
                || parents.iter().any(|(previous, _)| *previous == anchor)
            {
                return None;
            }
            parents.push((anchor, remap(parent)?));
        }
        let mut replacement_parents = SmallVec::<[DispatchNodeId; 4]>::new();
        let mut offset = 0;
        let mut valid = true;
        plan.visit_ranges(|source, range| {
            if !valid { return; }
            valid = match source {
                SpliceSource::Retained => self.parents.all_external_parents_boundary(range.clone(), |old| {
                    old.is_none_or(|old| remap(old).is_some_and(|new| new.0 < offset))
                }),
                SpliceSource::Replacement => {
                    let anchor = replacement.parent(DispatchNodeId(range.start));
                    if let Some((_, parent)) = parents.iter().copied()
                        .find(|(candidate, _)| *candidate == anchor)
                    {
                        let admitted = parent.0 < offset
                            && !attachments.iter().any(|(anchor, _)| {
                                anchor.is_some_and(|anchor| range.contains(&anchor.0))
                            })
                            && replacement.parents.all_external_parents_boundary(range.clone(), |old| {
                                old == anchor
                            });
                        if admitted {
                            replacement_parents.push(parent);
                        }
                        admitted
                    } else {
                        false
                    }
                }
            };
            offset += range.len();
        });
        if !valid { return None; }

        // Resolve only routes in retired source ranges. The retained map
        // entries are never iterated. Deletion keys also certify which
        // entering routes may legitimately replace an existing key.
        let mut retired_focus = FxHashSet::default();
        let mut retired_views = FxHashSet::default();
        for range in plan.edited_ranges(false) {
            for rank in self.route_nodes.positions(&self.nodes, range) {
                let node = &self.nodes[rank];
                if let Some(id) = node.focus_id { retired_focus.insert(id); }
                if let Some(id) = node.view_id { retired_views.insert(id); }
            }
        }
        let mut result = Self::new(Rc::clone(&self.keymap), Rc::clone(&self.action_registry));
        let mut replacement_parents = replacement_parents.into_iter();
        plan.visit_ranges(|source, range| {
            match source {
                SpliceSource::Retained => {
                    result.parents.replay_boundary(&self.parents, range.clone(), |old| old.map(|old| {
                        remap(old).expect("validated retained parent")
                    }));
                    result.nodes.seal_pending();
                    result.nodes.share_boundary(&self.nodes, range.clone());
                    result.route_nodes.append_retained(&self.route_nodes, &self.nodes, range);
                }
                SpliceSource::Replacement => {
                    let parent = replacement_parents.next().expect("validated forest attachment");
                    result.replay_segment(range, replacement, None, |_| Some(parent));
                }
            }
        });
        debug_assert!(replacement_parents.next().is_none());
        // Do not silently change focus or view route precedence when an
        // independently materialized subtree conflicts with a retained one.
        if result.focus_routes_may_shadow || result.view_routes_may_shadow
            || result.focusable_node_ids.keys().any(|key| {
                self.focusable_node_ids.contains_key(key) && !retired_focus.contains(key)
            })
            || result.view_node_ids.keys().any(|key| {
                self.view_node_ids.contains_key(key) && !retired_views.contains(key)
            })
        { return None; }
        result.freeze();
        debug_assert_eq!(result.len(), plan.len());
        Some(PreparedDispatch { tree: result, retired_focus, retired_views })
    }

    /// Append a contiguous dispatch segment, translating in-segment parents
    /// by offset. The caller resolves parents outside the segment (including
    /// across splice gaps). No active key-context or view stack is traversed.
    /// Share immutable listener payloads with the committed source. A failed
    /// candidate cannot consume callbacks from the visible frame.
    pub(crate) fn replay_segment(
        &mut self,
        old_range: Range<usize>,
        source: &Self,
        focus: Option<FocusId>,
        external_parent: impl FnMut(Option<DispatchNodeId>) -> Option<DispatchNodeId>,
    ) -> ReusedSubtree {
        let mut external_parent = external_parent;
        let start = self.nodes.len();
        let new_range = start..start + old_range.len();
        let mut contains_focus = false;
        assert!(new_range.end <= NO_PARENT as usize, "dispatch node index overflow");
        self.parents.replay(&source.parents, old_range.clone(), &mut external_parent);
        // Ordinary replay generates distinct identities. The payload must
        // be installed before registering the sparse route occurrences.
        self.nodes.share(&source.nodes, old_range.clone());
        let mut previous_route = start.checked_sub(1).filter(|&rank| {
            self.route_nodes.last_id().is_some_and(|last| self.nodes.identity_at(rank) == Some(last))
        });
        for old_rank in source.route_nodes.positions(&source.nodes, old_range.clone()) {
            let rank = start + old_rank - old_range.start;
            let id = self.nodes.identity_at(rank).expect("replayed route occurrence");
            let node = &source.nodes[old_rank];
            self.route_nodes.append(id, previous_route.is_some_and(|previous: usize| previous + 1 == rank));
            previous_route = Some(rank);
            if let Some(focus_id) = node.focus_id {
                self.focus_routes_may_shadow |= self.focusable_node_ids
                    .insert(focus_id, id).is_some_and(|old| old != id);
                contains_focus |= Some(focus_id) == focus;
            }
            if let Some(view_id) = node.view_id {
                self.view_routes_may_shadow |= self.view_node_ids
                    .insert(view_id, id).is_some_and(|old| old != id);
            }
        }
        ReusedSubtree { contains_focus }
    }

    #[cfg(test)]
    pub fn reuse_subtree(
        &mut self,
        old_range: Range<usize>,
        source: &Self,
        focus: Option<FocusId>,
    ) -> ReusedSubtree {
        let parent = self.active_node_id();
        self.replay_segment(old_range, source, focus, |_| parent)
    }

    pub fn truncate(&mut self, index: usize) {
        while self.active_node_id().is_some_and(|node| node.0 >= index) {
            self.pop_node();
        }
        let first_removed = self.route_nodes.lower_bound(&self.nodes, index);
        let mut restore_focus = false;
        let mut restore_views = false;
        for rank in self.route_nodes.positions(&self.nodes, index..self.nodes.len()) {
            let node = &self.nodes[rank];
            if let Some(focus) = node.focus_id {
                if self.focus_routes_may_shadow {
                    restore_focus = true;
                } else {
                    self.focusable_node_ids.remove(&focus);
                }
            }
            if let Some(view) = node.view_id {
                if self.view_routes_may_shadow {
                    restore_views = true;
                } else {
                    self.view_node_ids.remove(&view);
                }
            }
        }
        self.route_nodes.truncate(first_removed);
        self.nodes.truncate(index);
        self.parents.truncate(index);

        // Only a route kind with possible shadowed IDs needs the original
        // logical-order rebuild. Unique routes never touch the clean prefix.
        if restore_focus {
            self.focusable_node_ids.clear();
            self.focus_routes_may_shadow = false;
        }
        if restore_views {
            self.view_node_ids.clear();
            self.view_routes_may_shadow = false;
        }
        if restore_focus || restore_views {
            for rank in self.route_nodes.positions(&self.nodes, 0..self.nodes.len()) {
                let node = &self.nodes[rank];
                let node_id = self.nodes.identity_at(rank).expect("retained route occurrence");
                if restore_focus && let Some(id) = node.focus_id {
                    self.focus_routes_may_shadow |= self.focusable_node_ids.insert(id, node_id).is_some();
                }
                if restore_views && let Some(id) = node.view_id {
                    self.view_routes_may_shadow |= self.view_node_ids.insert(id, node_id).is_some();
                }
            }
        }
    }

    pub fn on_key_event(&mut self, listener: KeyListener) {
        self.active_node().key_listeners.push(listener);
    }

    pub fn on_modifiers_changed(&mut self, listener: ModifiersChangedListener) {
        self.active_node()
            .modifiers_changed_listeners
            .push(listener);
    }

    pub fn on_action(
        &mut self,
        action_type: TypeId,
        listener: Rc<dyn Fn(&dyn Any, DispatchPhase, &mut Window, &mut App)>,
    ) {
        self.active_node()
            .action_listeners
            .push(DispatchActionListener {
                action_type,
                listener,
            });
    }

    pub fn focus_contains(&self, parent: FocusId, child: FocusId) -> bool {
        if parent == child {
            return true;
        }

        if let Some(parent_node_id) = self.focus_node_id(parent) {
            let mut current_node_id = self.focus_node_id(child);
            while let Some(node_id) = current_node_id {
                if node_id == parent_node_id {
                    return true;
                }
                current_node_id = self.parent(node_id);
            }
        }
        false
    }

    pub fn dispatch_path(&self, target: DispatchNodeId) -> SmallVec<[DispatchNodeId; 32]> {
        let mut dispatch_path: SmallVec<[DispatchNodeId; 32]> = SmallVec::new();
        let mut current_node_id = Some(target);
        while let Some(node_id) = current_node_id {
            dispatch_path.push(node_id);
            current_node_id = self.parents.parent(node_id.0);
        }
        dispatch_path.reverse(); // Reverse the path so it goes from the root to the focused node.
        dispatch_path
    }

    pub fn focus_path(&self, focus_id: FocusId) -> SmallVec<[FocusId; 8]> {
        let mut focus_path: SmallVec<[FocusId; 8]> = SmallVec::new();
        let mut current_node_id = self.focus_node_id(focus_id);
        while let Some(node_id) = current_node_id {
            let node = self.node(node_id);
            if let Some(focus_id) = node.focus_id {
                focus_path.push(focus_id);
            }
            current_node_id = self.parent(node_id);
        }
        focus_path.reverse(); // Reverse the path so it goes from the root to the focused node.
        focus_path
    }

    /// A retained owner has a route iff its view node is in this frame.
    pub(crate) fn has_view_route(&self, view_id: EntityId) -> bool {
        self.view_node_ids.contains_key(&view_id)
    }

    pub(crate) fn node_identity(&self, node: DispatchNodeId) -> Option<OccurrenceId> {
        self.nodes.identity_at(node.0)
    }

    pub(crate) fn resolve_node_identity(&self, id: OccurrenceId) -> Option<DispatchNodeId> {
        self.nodes.resolve_identity(id).map(DispatchNodeId)
    }

    /// A retained row root's native parent is a real external edge.
    /// Boundary dispatch adoption already validates and relocates this
    /// edge, so no parallel builder-parent directory is needed.
    pub(crate) fn row_parent_matches(&self, range: Range<usize>, parent: OccurrenceId) -> bool {
        if range.start >= range.end || range.end > self.len() { return false; }
        self.resolve_node_identity(parent).is_some_and(|parent| {
            parent.0 < range.start && self.parent(DispatchNodeId(range.start)) == Some(parent)
        })
    }

    pub(crate) fn capture_span(&self, range: Range<usize>) -> Option<OccurrenceSpan> {
        OccurrenceSpan::capture(self.nodes.len(), range, |index| self.nodes.identity_at(index))
    }

    pub(crate) fn resolve_span(&self, span: OccurrenceSpan) -> Option<Range<usize>> {
        span.resolve(|id| self.nodes.resolve_identity(id))
    }

    /// Exact native owner route used to exclude affected ancestors from a
    /// certified record subtree. A shadowed route cannot certify coverage.
    pub(crate) fn unique_view_route_position(&self, view: EntityId) -> Option<usize> {
        if self.view_routes_may_shadow { return None; }
        self.view_node_id(view).map(|node| node.0)
    }

    /// Iterates the view path from the requested view toward the root without allocating.
    pub fn view_path_reversed(&self, view_id: EntityId) -> impl Iterator<Item = EntityId> + '_ {
        let current_node_id = self.view_node_id(view_id);
        std::iter::successors(current_node_id, |node_id| self.parent(*node_id))
            .filter_map(|node_id| self.node(node_id).view_id)
    }

    pub fn view_path(&self, view_id: EntityId) -> SmallVec<[EntityId; 8]> {
        let mut view_path: SmallVec<[EntityId; 8]> = self.view_path_reversed(view_id).collect();
        view_path.reverse(); // Reverse the path so it goes from the root to the view node.
        view_path
    }

    fn parent(&self, id: DispatchNodeId) -> Option<DispatchNodeId> {
        self.parents.parent(id.0)
    }

    pub(crate) fn freeze(&mut self) {
        debug_assert_eq!(self.nodes.len(), self.parents.len());
        // Deferred paint can leave its active ancestor path selected. The
        // published tree routes input through its frozen topology, so discard
        // the construction cursor before it can block a detached splice.
        self.node_stack.clear();
        self.context_stack.clear();
        self.view_stack.clear();
        self.nodes.freeze();
        self.parents.freeze();
    }

    pub fn node(&self, node_id: DispatchNodeId) -> &DispatchNode {
        &self.nodes[node_id.0]
    }

    fn active_node(&mut self) -> &mut DispatchNode {
        let active_node_id = self.active_node_id().unwrap();
        self.nodes.get_mut(active_node_id.0)
    }

    pub fn focusable_node_id(&self, target: FocusId) -> Option<DispatchNodeId> {
        self.focus_node_id(target)
    }

    pub fn root_node_id(&self) -> DispatchNodeId {
        debug_assert!(!self.nodes.is_empty());
        DispatchNodeId(0)
    }

    /// A static detached-row domain may own ordinary topology nodes, but
    /// cannot retire focus/view routes or input callbacks. More complex
    /// rows continue through the existing regular Frame traversal.
    pub(crate) fn inert_row_range(&self, mut range: Range<usize>) -> bool {
        range.start <= range.end && range.end <= self.len()
            && range.all(|index| {
                let node = &self.nodes[index];
                node.focus_id.is_none() && node.view_id.is_none()
                    && node.context.is_none()
                    && node.key_listeners.is_empty()
                    && node.action_listeners.is_empty()
                    && node.modifiers_changed_listeners.is_empty()
            })
    }

    /// Every captured visual owner has exactly one real dispatch route
    /// in the row forest, in prepaint order, with no input/focus semantics.
    pub(crate) fn visual_row_range(&self, range: Range<usize>, owners: &[EntityId]) -> bool {
        if range.start >= range.end || range.end > self.len() || owners.is_empty()
            || self.view_routes_may_shadow { return false; }
        let mut found = owners.iter().copied();
        for index in range {
            let node = &self.nodes[index];
            if node.focus_id.is_some() || node.context.is_some()
                || !node.key_listeners.is_empty() || !node.action_listeners.is_empty()
                || !node.modifiers_changed_listeners.is_empty()
            { return false; }
            if let Some(view) = node.view_id {
                if found.next() != Some(view) { return false; }
            }
        }
        found.next().is_none()
    }

    pub fn active_node_id(&self) -> Option<DispatchNodeId> {
        self.node_stack.last().copied()
    }

}

#[cfg(test)]
mod retained_dispatch_replay_tests {
    use super::*;

    #[test]
    fn detached_forests_adopt_distinct_parents_and_view_routes() {
        use crate::window::RecordSplicePlan;

        let keymap = Rc::new(RefCell::new(Keymap::default()));
        let actions = Rc::new(ActionRegistry::default());
        let mut old = DispatchTree::new(keymap.clone(), actions.clone());
        let mut fresh = DispatchTree::new(keymap, actions);
        let left = EntityId::from(11_u64);
        let retired = EntityId::from(12_u64);
        let right = EntityId::from(13_u64);
        let entered_left = EntityId::from(14_u64);
        let entered_right = EntityId::from(15_u64);
        let root = old.push_node();
        let left_parent = old.push_node();
        old.set_view_id(left);
        old.push_node();
        old.set_view_id(retired);
        old.pop_node();
        old.pop_node();
        let right_parent = old.push_node();
        old.set_view_id(right);
        old.push_node();
        old.pop_node();
        old.pop_node();
        old.pop_node();
        old.freeze();

        fresh.push_node();
        let left_anchor = fresh.push_node();
        fresh.push_node();
        fresh.set_view_id(entered_left);
        fresh.push_node();
        fresh.pop_node();
        fresh.pop_node();
        fresh.pop_node();
        let right_anchor = fresh.push_node();
        fresh.push_node();
        fresh.set_view_id(entered_right);
        fresh.pop_node();
        fresh.pop_node();
        fresh.pop_node();
        fresh.freeze();

        let plan = RecordSplicePlan::new(5, 6, &[(2..3, 2..4), (4..5, 5..6)]).unwrap();
        let attachments = [(Some(left_anchor), left_parent), (Some(right_anchor), right_parent)];
        let candidate = old.prepare_spliced_forests(&fresh, &plan, &attachments).unwrap();
        let mut affected = Vec::new();
        candidate.visit_changed_view_ancestors(&old, |owner| affected.push(owner.as_u64())).unwrap();
        affected.sort_unstable();
        affected.dedup();
        assert_eq!(affected, [11, 12, 13, 14, 15]);
        // Candidate routes are sparse; the retained ancestor owners
        // above come from native parent edges, not a full route map.
        assert_eq!(candidate.tree.view_node_ids.len(), 2);
        drop(candidate);
        let result = old.with_spliced_forests(&fresh, &plan, &attachments).unwrap();
        assert_eq!(result.len(), 6);
        assert_eq!(result.view_path(entered_left).as_slice(), &[left, entered_left]);
        assert_eq!(result.view_path(entered_right).as_slice(), &[right, entered_right]);
        assert_eq!(result.dispatch_path(DispatchNodeId(3)).as_slice(),
            &[root, left_parent, DispatchNodeId(2), DispatchNodeId(3)]);
        assert!(!result.has_view_route(retired));
        assert!(old.has_view_route(retired));
        assert!(!old.has_view_route(entered_left));
        assert!(old.with_spliced_forests(&fresh, &plan, &attachments[..1]).is_none());
        assert!(old.with_spliced_forests(&fresh, &plan,
            &[(Some(left_anchor), left_parent), (Some(left_anchor), right_parent)]).is_none());
        assert!(old.with_spliced_forests(&fresh, &plan,
            &[(Some(left_anchor), DispatchNodeId(2)), (Some(right_anchor), right_parent)]).is_none());
    }

    #[test]
    fn split_dispatch_replay_relocates_suffix_parent() {
        let keymap = Rc::new(RefCell::new(Keymap::default()));
        let actions = Rc::new(ActionRegistry::default());
        let mut source = DispatchTree::new(keymap.clone(), actions.clone());
        let mut target = DispatchTree::new(keymap, actions);
        source.push_node();
        let clean = source.push_node();
        let owner = EntityId::from(7_u64);
        source.push_node();
        source.set_view_id(owner);
        source.push_node();
        source.pop_node();
        source.pop_node();
        source.push_node();
        source.pop_node();
        source.pop_node();
        source.pop_node();
        assert!(source.can_splice_gaps(1..5, &[(3..4, owner)]));
        let root = target.push_node();
        target.replay_segment(1..3, &source, None, |_| Some(root));
        target.set_active_node(DispatchNodeId(2));
        target.push_node();
        target.pop_node();
        target.push_node();
        target.pop_node();
        target.set_active_node(root);
        target.replay_segment(4..5, &source, None, |parent| {
            assert_eq!(parent, Some(clean));
            Some(DispatchNodeId(1))
        });
        assert_eq!(target.parent(DispatchNodeId(5)), Some(DispatchNodeId(1)));
        assert_eq!(target.active_node_id(), Some(root));
    }

    #[test]
    fn retained_dispatch_subtree_replay_keeps_committed_listeners_after_abort() {
        use std::any::TypeId;
        let keymap = Rc::new(RefCell::new(Keymap::default()));
        let actions = Rc::new(ActionRegistry::default());
        let mut committed = DispatchTree::new(keymap.clone(), actions.clone());
        let mut candidate = DispatchTree::new(keymap, actions);
        committed.push_node();
        committed.on_key_event(Rc::new(|_, _, _, _| {}));
        committed.on_modifiers_changed(Rc::new(|_, _, _| {}));
        committed.on_action(TypeId::of::<u8>(), Rc::new(|_, _, _, _| {}));
        committed.pop_node();

        committed.freeze();
        candidate.reuse_subtree(0..1, &committed, None);
        for tree in [&committed, &candidate] {
            assert_eq!(tree.nodes[0].key_listeners.len(), 1);
            assert_eq!(tree.nodes[0].modifiers_changed_listeners.len(), 1);
            assert_eq!(tree.nodes[0].action_listeners.len(), 1);
        }
        assert!(Rc::ptr_eq(
            &committed.nodes[0].key_listeners[0],
            &candidate.nodes[0].key_listeners[0]
        ));
        assert!(std::ptr::eq(candidate.node(DispatchNodeId(0)), committed.node(DispatchNodeId(0))));
        candidate.clear();
        assert_eq!(committed.nodes[0].action_listeners.len(), 1);
        assert_eq!(committed.nodes[0].key_listeners.len(), 1);
    }

}


#[cfg(test)]
mod node_page_tests {
    use super::*;

    #[test]
    fn retained_payload_pages_share_and_detach_without_editing_source() {
        let mut source = NodeStore::default();
        for _ in 0..NODE_PAGE_LEN * 2 + 3 { source.push(DispatchNode::default()); }
        source.freeze();
        let mut target = NodeStore::default();
        target.push(DispatchNode::default());
        target.share(&source, 0..NODE_PAGE_LEN * 2);
        assert!(std::ptr::eq(&source[0], &target[1]));
        assert!(std::ptr::eq(&source[NODE_PAGE_LEN], &target[NODE_PAGE_LEN + 1]));
        target.get_mut(1).view_id = Some(EntityId::from(7_u64));
        assert!(source[0].view_id.is_none());
        assert_eq!(target[1].view_id, Some(EntityId::from(7_u64)));
        assert!(std::ptr::eq(&source[NODE_PAGE_LEN], &target[NODE_PAGE_LEN + 1]));
        target.truncate(NODE_PAGE_LEN + 2);
        assert_eq!(target.iter().count(), NODE_PAGE_LEN + 2);
        source.clear();
        assert_eq!(target[1].view_id, Some(EntityId::from(7_u64)));
    }

    #[test]
    fn row_root_parent_is_an_external_native_edge() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut tree = DispatchTree::new(keymap, actions);
        let root = tree.push_node();
        let parent = tree.push_node();
        let row = tree.push_node();
        tree.pop_node();
        tree.pop_node();
        tree.pop_node();
        tree.freeze();
        let id = tree.node_identity(parent).unwrap();
        assert!(tree.row_parent_matches(row.0..row.0 + 1, id));
        assert!(!tree.row_parent_matches(row.0..row.0 + 1, tree.node_identity(root).unwrap()));
        assert!(!tree.row_parent_matches(row.0..row.0, id));
    }

    #[test]
    fn boundary_node_payloads_preserve_native_identity_and_normal_replay_does_not() {
        let mut old = NodeStore::default();
        for _ in 0..NODE_PAGE_LEN * 4 { old.push(DispatchNode::default()); }
        old.freeze();
        let saved = OccurrenceSpan::capture(old.len(), NODE_PAGE_LEN*2..NODE_PAGE_LEN*2+2,
            |index| old.identity_at(index)).unwrap();
        let retired = OccurrenceSpan::capture(old.len(), 1..2, |index| old.identity_at(index)).unwrap();
        let mut next = NodeStore::default();
        next.share_boundary(&old, 0..1);
        next.share(&old, 1..4);
        next.seal_pending();
        next.share_boundary(&old, 2..old.len());
        next.freeze();
        assert_eq!(saved.resolve(|id| next.resolve_identity(id)), Some(NODE_PAGE_LEN*2+2..NODE_PAGE_LEN*2+4));
        assert!(retired.resolve(|id| next.resolve_identity(id)).is_none());
        let mut whole = NodeStore::default();
        whole.share_boundary(&old, 0..old.len());
        assert!(whole.spans.shared_root(&old.spans));
        let end = next.len();
        next.push(DispatchNode::default());
        let removed = next.identity_at(end).unwrap();
        next.truncate(end);
        next.push(DispatchNode::default());
        assert_ne!(next.identity_at(end), Some(removed));
    }

    #[test]
    fn single_node_replays_share_contiguous_page() {
        let mut source = NodeStore::default();
        for _ in 0..NODE_PAGE_LEN { source.push(DispatchNode::default()); }
        source.freeze();
        let mut target = NodeStore::default();
        for index in 0..NODE_PAGE_LEN { target.share(&source, index..index+1); }
        target.freeze();
        assert_eq!(target.spans.len(), 1);
        assert!(Rc::ptr_eq(&source.spans[0].owner, &target.spans[0].owner));
        assert_eq!(target.len(), NODE_PAGE_LEN);
    }

    #[test]
    fn sparse_fragments_do_not_pin_large_payload_pages() {
        let mut source = NodeStore::default();
        for _ in 0..NODE_PAGE_LEN * 2 { source.push(DispatchNode::default()); }
        let mut target = NodeStore::default();
        target.share(&source, 0..1);
        target.share(&source, NODE_PAGE_LEN..NODE_PAGE_LEN + 1);
        assert_eq!(target.pending.len(), 2);
        assert!(source.spans.iter().all(|span| Rc::strong_count(&span.owner) == 1));
    }
}


#[cfg(test)]
mod sparse_route_tests {
    use super::*;

    #[test]
    fn replay_relocates_sparse_routes_and_truncate_restores_shadowed_ids() {
        let keymap = Rc::new(RefCell::new(Keymap::default()));
        let actions = Rc::new(ActionRegistry::default());
        let mut source = DispatchTree::new(keymap.clone(), actions.clone());
        let owner = EntityId::from(42_u64);
        source.push_node();
        source.set_view_id(owner);
        for _ in 0..256 {
            source.push_node();
            source.pop_node();
        }
        source.pop_node();
        let last = source.push_node();
        source.set_view_id(owner);
        source.pop_node();
        source.freeze();
        assert_eq!(source.route_nodes.ranks(&source.nodes), vec![0, last.0 as u32]);
        let mut target = DispatchTree::new(keymap, actions);
        target.push_node();
        target.replay_segment(0..source.len(), &source, None, |_| Some(DispatchNodeId(0)));
        assert_eq!(target.route_nodes.ranks(&target.nodes), vec![1, last.0 as u32 + 1]);
        assert_eq!(target.view_node_id(owner), Some(DispatchNodeId(last.0 + 1)));
        target.truncate(last.0 + 1);
        assert_eq!(target.view_node_id(owner), Some(DispatchNodeId(1)));
        assert_eq!(target.route_nodes.ranks(&target.nodes), vec![1]);
    }

    #[test]
    fn unique_route_suffix_removal_keeps_clean_prefix() {
        let mut tree = DispatchTree::new(
            Rc::new(RefCell::new(Keymap::default())), Rc::new(ActionRegistry::default()));
        for id in 1..=1024_u64 {
            tree.push_node();
            tree.set_view_id(EntityId::from(id));
            tree.pop_node();
        }
        assert!(!tree.view_routes_may_shadow);
        tree.truncate(1022);
        assert!(!tree.view_routes_may_shadow);
        assert_eq!(tree.view_node_ids.len(), 1022);
        assert_eq!(tree.route_nodes.len(), 1022);
        for id in 1..=1022_u64 {
            assert_eq!(tree.view_node_id(EntityId::from(id)), Some(DispatchNodeId(id as usize - 1)));
        }
        assert!(!tree.view_node_ids.contains_key(&EntityId::from(1023_u64)));
        tree.clear();
        assert!(!tree.view_routes_may_shadow);
    }

    #[test]
    fn shadowed_route_rebuild_can_return_to_unique_fast_path() {
        let mut tree = DispatchTree::new(
            Rc::new(RefCell::new(Keymap::default())), Rc::new(ActionRegistry::default()));
        let owner = EntityId::from(1_u64);
        for id in [owner, EntityId::from(2_u64), owner] {
            tree.push_node();
            tree.set_view_id(id);
            tree.pop_node();
        }
        assert!(tree.view_routes_may_shadow);
        tree.truncate(2);
        assert!(!tree.view_routes_may_shadow);
        assert_eq!(tree.view_node_id(owner), Some(DispatchNodeId(0)));
        tree.truncate(1);
        assert_eq!(tree.view_node_ids.len(), 1);
        assert_eq!(tree.view_node_id(owner), Some(DispatchNodeId(0)));
    }

    fn routed_siblings(count: usize) -> DispatchTree {
        let mut tree = DispatchTree::new(
            Rc::new(RefCell::new(Keymap::default())), Rc::new(ActionRegistry::default()));
        tree.push_node();
        for index in 0..count {
            tree.push_node();
            tree.set_view_id(EntityId::from((index + 1) as u64));
            tree.pop_node();
        }
        tree.pop_node();
        tree.freeze();
        tree
    }

    fn replacement_routes(old: &DispatchTree, keys: impl IntoIterator<Item = u64>) -> DispatchTree {
        let mut fresh = DispatchTree::new(old.keymap.clone(), old.action_registry.clone());
        for key in keys {
            fresh.push_node();
            fresh.set_view_id(EntityId::from(key));
            fresh.pop_node();
        }
        fresh.freeze();
        fresh
    }

    #[test]
    fn variable_boundary_routes_adopt_only_changed_keys_and_keep_old_map_until_commit() {
        use crate::window::RecordSplicePlan;
        let mut old = routed_siblings(4096);
        let owner = EntityId::from(4000_u64);
        let original = old.view_node_ids[&owner];
        let fresh = replacement_routes(&old, [2, 5000, 5001, 5002, 5003]);
        let plan = RecordSplicePlan::new(old.len(), fresh.len(), &[(2..6, 0..5)]).unwrap();

        // A candidate can be discarded without consuming any committed route.
        let prepared = old.prepare_spliced_forests(&fresh, &plan, &[(None, DispatchNodeId(0))]).unwrap();
        assert_eq!(prepared.route_updates(), 9);
        assert_eq!(prepared.tree.view_node_ids.len(), 5);
        assert_eq!(old.view_node_ids.len(), 4096);
        assert_eq!(old.view_node_id(owner), Some(DispatchNodeId(4000)));
        assert_eq!(prepared.tree.nodes.resolve_identity(original), Some(4001));
        drop(prepared);
        assert_eq!(old.view_node_id(EntityId::from(3_u64)), Some(DispatchNodeId(3)));

        let duplicate = replacement_routes(&old, [4000, 5000, 5001, 5002, 5003]);
        assert!(old.prepare_spliced_forests(&duplicate, &plan, &[(None, DispatchNodeId(0))]).is_none());
        assert_eq!(old.view_node_ids[&owner], original);

        let prepared = old.prepare_spliced_forests(&fresh, &plan, &[(None, DispatchNodeId(0))]).unwrap();
        let retired = prepared.adopt(&mut old);
        assert!(retired.view_node_ids.is_empty());
        assert_eq!(old.view_node_ids[&owner], original);
        assert_eq!(old.view_node_id(owner), Some(DispatchNodeId(4001)));
        assert_eq!(old.view_node_ids.len(), 4097);
        assert_eq!(old.route_nodes.len(), 4097);
        // Hash-table capacity may reflect tombstones even when the
        // original allocation survives; no capacity equality assumption.
        assert!(!old.has_view_route(EntityId::from(3_u64)));
        assert_eq!(old.view_node_id(EntityId::from(2_u64)), Some(DispatchNodeId(2)));

        // A second boundary is prepared against the adopted sparse order.
        let empty = replacement_routes(&old, []);
        let delete = RecordSplicePlan::new(old.len(), 0, &[(2..7, 0..0)]).unwrap();
        let candidate = old.prepare_spliced_forests(&empty, &delete, &[]).unwrap();
        assert_eq!(candidate.route_updates(), 5);
        drop(candidate.adopt(&mut old));
        assert_eq!(old.view_node_id(owner), Some(DispatchNodeId(3996)));
        assert_eq!(old.view_node_ids[&owner], original);
        assert_eq!(old.route_nodes.ranks(&old.nodes), (1..old.len() as u32).collect::<Vec<_>>());
    }

    #[test]
    fn sparse_boundary_focus_routes_preserve_stable_occurrences_and_reject_shadowing() {
        use crate::window::RecordSplicePlan;
        let mut keys = slotmap::SlotMap::<FocusId, ()>::with_key();
        let root_focus = keys.insert(());
        let removed_focus = keys.insert(());
        let stable_focus = keys.insert(());
        let entered_focus = keys.insert(());
        let mut old = DispatchTree::new(
            Rc::new(RefCell::new(Keymap::default())), Rc::new(ActionRegistry::default()));
        let root = old.push_node();
        old.set_focus_id(root_focus);
        old.push_node();
        old.set_focus_id(removed_focus);
        old.pop_node();
        old.push_node();
        old.set_focus_id(stable_focus);
        old.pop_node();
        old.pop_node();
        old.freeze();
        let stable_id = old.focusable_node_ids[&stable_focus];
        let mut fresh = DispatchTree::new(old.keymap.clone(), old.action_registry.clone());
        fresh.push_node();
        fresh.set_focus_id(entered_focus);
        fresh.pop_node();
        fresh.push_node();
        fresh.set_focus_id(removed_focus);
        fresh.pop_node();
        fresh.freeze();
        let plan = RecordSplicePlan::new(3, 2, &[(1..2, 0..2)]).unwrap();
        let prepared = old.prepare_spliced_forests(&fresh, &plan, &[(None, root)]).unwrap();
        assert_eq!(prepared.route_updates(), 3);
        assert_eq!(old.focus_node_id(stable_focus), Some(DispatchNodeId(2)));
        drop(prepared.adopt(&mut old));
        assert_eq!(old.focus_node_id(stable_focus), Some(DispatchNodeId(3)));
        assert_eq!(old.focusable_node_ids[&stable_focus], stable_id);
        assert_eq!(old.focus_node_id(entered_focus), Some(DispatchNodeId(1)));
        assert_eq!(old.focus_node_id(removed_focus), Some(DispatchNodeId(2)));
        assert!(old.focus_contains(root_focus, stable_focus));
        assert_eq!(old.focus_path(stable_focus).as_slice(), &[root_focus, stable_focus]);

        let mut collision = DispatchTree::new(old.keymap.clone(), old.action_registry.clone());
        collision.push_node();
        collision.set_focus_id(stable_focus);
        collision.pop_node();
        collision.freeze();
        let plan = RecordSplicePlan::new(4, 1, &[(1..2, 0..1)]).unwrap();
        assert!(old.prepare_spliced_forests(&collision, &plan, &[(None, root)]).is_none());
        assert_eq!(old.focusable_node_ids[&stable_focus], stable_id);
    }

    #[test]
    fn fresh_route_ids_do_not_merge_across_unrouted_retained_partition() {
        use crate::window::RecordSplicePlan;
        let mut old = routed_siblings(4);
        // Build a route-free gap with its own node occurrence between
        // two independently inserted forests.
        old.clear();
        old.push_node();
        for _ in 0..4 { old.push_node(); old.pop_node(); }
        old.pop_node();
        old.freeze();
        let fresh = replacement_routes(&old, [10, 11]);
        let plan = RecordSplicePlan::new(5, 2, &[(1..1, 0..1), (4..4, 1..2)]).unwrap();
        let prepared = old.prepare_spliced_forests(&fresh, &plan, &[(None, DispatchNodeId(0))]).unwrap();
        drop(prepared.adopt(&mut old));
        assert_eq!(old.route_nodes.ranks(&old.nodes), vec![1, 5]);
        assert_eq!(old.view_node_id(EntityId::from(10_u64)), Some(DispatchNodeId(1)));
        assert_eq!(old.view_node_id(EntityId::from(11_u64)), Some(DispatchNodeId(5)));
        old.truncate(5);
        assert_eq!(old.route_nodes.ranks(&old.nodes), vec![1]);
        assert!(!old.has_view_route(EntityId::from(11_u64)));
    }

    /// Run in an optimized native test build with --ignored --nocapture.
    /// Root-owned sibling edges exercise uniform native parent adoption.
    #[test]
    #[ignore = "manual native dispatch boundary scaling benchmark"]
    fn sparse_dispatch_route_scaling() {
        use crate::window::RecordSplicePlan;
        use std::time::Instant;
        for count in [1024usize, 4096, 16384, 65536, 262144] {
            let mut old = routed_siblings(count);
            let stable_owner = EntityId::from(count as u64);
            let stable_id = old.view_node_ids[&stable_owner];
            let mut samples = Vec::with_capacity(64);
            let mut capacity_changes = 0;
            let mut max_stable_parent_edge_visits = 0;
            let mut max_parent_uniform_runs = 0;
            for iteration in 0..68u64 {
                // Alternate +1 and -1 while changing only a fixed prefix.
                let (removed, entered) = if iteration % 2 == 0 { (4, 5) } else { (5, 4) };
                let fresh = replacement_routes(&old,
                    (0..entered).map(|index| 1_000_000 + iteration * 8 + index as u64));
                let plan = RecordSplicePlan::new(old.len(), fresh.len(), &[(2..2+removed, 0..entered)]).unwrap();
                let capacity = old.view_node_ids.capacity();
                let started = Instant::now();
                let prepared = old.prepare_spliced_forests(&fresh, &plan, &[(None, DispatchNodeId(0))]).unwrap();
                assert_eq!(prepared.route_updates(), removed + entered);
                let parent_work = prepared.tree.parents.boundary_work();
                max_stable_parent_edge_visits = max_stable_parent_edge_visits.max(parent_work.visited_edges);
                max_parent_uniform_runs = max_parent_uniform_runs.max(parent_work.uniform_runs);
                assert!(parent_work.visited_edges <= 512, "stable sibling suffix must not require per-edge replay");
                drop(prepared.adopt(&mut old));
                let elapsed = started.elapsed().as_nanos();
                if iteration >= 4 {
                    samples.push(elapsed);
                    capacity_changes += usize::from(old.view_node_ids.capacity() != capacity);
                }
                assert_eq!(old.view_node_ids[&stable_owner], stable_id);
            }
            samples.sort_unstable();
            let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
            eprintln!("views={count} dispatch_route_updates=9 stable_route_updates=0 p50_ns={} p95_ns={} p99_ns={} route_capacity_changes={capacity_changes} max_parent_edge_visits={max_stable_parent_edge_visits} max_parent_uniform_runs={max_parent_uniform_runs}",
                percentile(50), percentile(95), percentile(99));
        }
    }

    #[test]
    fn deferred_registration_inserts_route_in_logical_order() {
        let mut tree = DispatchTree::new(
            Rc::new(RefCell::new(Keymap::default())), Rc::new(ActionRegistry::default()));
        let root = tree.push_node();
        let first = tree.push_node();
        tree.pop_node();
        tree.push_node();
        tree.set_view_id(EntityId::from(8_u64));
        tree.pop_node();
        tree.set_active_node(first);
        tree.set_view_id(EntityId::from(7_u64));
        tree.set_active_node(root);
        assert_eq!(tree.route_nodes.ranks(&tree.nodes), vec![1, 2]);
    }
}
