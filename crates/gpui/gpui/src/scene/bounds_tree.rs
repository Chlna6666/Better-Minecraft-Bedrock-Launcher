use crate::{Bounds, ScaledPixels};
use smallvec::SmallVec;
use std::{
    cmp::{self, Ordering},
    fmt::Debug,
    ops::{Add, Range, Sub},
    sync::Arc,
};

// Adapted from Zed GPUI #67443: keep the exact corners of every
// subtree. Reconstructing a far corner from an aggregate width can
// round it inward and omit an overlapping primitive.
#[derive(Clone, Debug)]
struct NodeBounds<U: Coordinate> {
    min_x: U::Key,
    min_y: U::Key,
    max_x: U::Key,
    max_y: U::Key,
}

pub(crate) trait Coordinate:
    Copy + Debug + Default + Into<f32> + PartialOrd + Add<Output = Self> + Sub<Output = Self>
{
    type Key: Copy + Debug + PartialOrd;

    fn encode(self) -> Self::Key;
    fn decode(key: Self::Key) -> Self;
}

impl Coordinate for ScaledPixels {
    type Key = i32;

    #[inline]
    fn encode(self) -> i32 {
        // Store f32::total_cmp's signed key once, at insertion. Most tree
        // visits only compare existing endpoints and never decode them.
        let bits = self.0.to_bits() as i32;
        bits ^ ((bits >> 31) & i32::MAX)
    }

    #[inline]
    fn decode(key: i32) -> Self {
        Self(f32::from_bits((key ^ ((key >> 31) & i32::MAX)) as u32))
    }
}

#[cfg(test)]
impl Coordinate for f32 {
    type Key = f32;

    fn encode(self) -> f32 {
        self
    }

    fn decode(key: f32) -> Self {
        key
    }
}

impl<U: Coordinate> NodeBounds<U> {
    fn from_bounds(bounds: &Bounds<U>) -> Self {
        Self {
            min_x: bounds.origin.x.encode(),
            min_y: bounds.origin.y.encode(),
            max_x: (bounds.origin.x + bounds.size.width).encode(),
            max_y: (bounds.origin.y + bounds.size.height).encode(),
        }
    }

    fn intersects(&self, other: &Self) -> bool {
        self.min_x < other.max_x && self.max_x > other.min_x
            && self.min_y < other.max_y && self.max_y > other.min_y
    }

    fn shares_full_edge(&self, other: &Self) -> bool {
        if self.min_x == other.min_x && self.max_x == other.max_x {
            (self.max_y == other.min_y || other.max_y == self.min_y)
                && self.min_x < self.max_x
                && self.min_y < self.max_y
                && other.min_y < other.max_y
        } else if self.min_y == other.min_y && self.max_y == other.max_y {
            (self.max_x == other.min_x || other.max_x == self.min_x)
                && self.min_y < self.max_y
                && self.min_x < self.max_x
                && other.min_x < other.max_x
        } else {
            false
        }
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            min_x: min_value(self.min_x, other.min_x),
            min_y: min_value(self.min_y, other.min_y),
            max_x: max_value(self.max_x, other.max_x),
            max_y: max_value(self.max_y, other.max_y),
        }
    }

    fn half_perimeter(&self) -> U {
        (U::decode(self.max_x) - U::decode(self.min_x))
            + (U::decode(self.max_y) - U::decode(self.min_y))
    }
}

fn min_value<U: PartialOrd>(a: U, b: U) -> U {
    match a.partial_cmp(&b) {
        Some(Ordering::Greater) => b,
        Some(_) => a,
        None if a.partial_cmp(&a).is_some() => a,
        None => b,
    }
}

fn max_value<U: PartialOrd>(a: U, b: U) -> U {
    match a.partial_cmp(&b) {
        Some(Ordering::Less) => b,
        Some(_) => a,
        None if a.partial_cmp(&a).is_some() => a,
        None => b,
    }
}

// After a run of independent inserts, index small rectangles by screen tile.
// Each chain stores exact corners and a suffix maximum. Hash collisions and
// boundaries on tile edges can only cause extra intersection tests.
#[derive(Debug, Default)]
struct Tiles<U: Coordinate> {
    heads: Vec<u32>,
    items: Vec<TileItem<U>>,
    max_item: usize,
    small_run: usize,
}

#[derive(Debug)]
struct TileItem<U: Coordinate> {
    bounds: NodeBounds<U>,
    order: u32,
    max_order: u32,
    next: u32,
}

impl<U: Coordinate> Tiles<U> {
    // Only the bucket heads are fixed (8 KiB, allocated on first use).
    // Entries grow on demand and are never dropped on a hash collision.
    const SLOTS: usize = 2048;
    const EDGE: f32 = 24.;

    #[inline]
    fn range(bounds: &NodeBounds<U>) -> Option<[i32; 4]> {
        let tile = |key| {
            let value: f32 = U::decode(key).into();
            value.is_finite().then(|| (value * (1. / Self::EDGE)).floor() as i32)
        };
        let x = tile(bounds.min_x)?;
        let y = tile(bounds.min_y)?;
        let right = tile(bounds.max_x)?;
        let bottom = tile(bounds.max_y)?;
        // Very large queries cost less as one scan. Invalid geometry follows
        // the same comparison rules as the tree without any quantization.
        (right.wrapping_sub(x) as u32 <= 12 && bottom.wrapping_sub(y) as u32 <= 12
            && bounds.min_x < bounds.max_x && bounds.min_y < bounds.max_y)
            .then_some([x, y, right, bottom])
    }

    #[inline]
    fn slot(x: i32, y: i32) -> usize {
        x.wrapping_add(y.wrapping_mul(71)) as usize & (Self::SLOTS - 1)
    }

    #[inline]
    fn query(&self, bounds: &NodeBounds<U>, range: Option<[i32; 4]>) -> u32 {
        let Some(top) = self.items.get(self.max_item) else { return 0 };
        if top.bounds.intersects(bounds) {
            return top.order;
        }
        let mut best = 0;
        if let Some([x, y, right, bottom]) = range {
            for row in y..=bottom {
                for col in x..=right {
                    let mut next = self.heads[Self::slot(col, row)];
                    while next != 0 {
                        let item = &self.items[next as usize - 1];
                        if item.max_order <= best {
                            break;
                        }
                        if item.order > best && item.bounds.intersects(bounds) {
                            best = item.order;
                        }
                        next = item.next;
                    }
                }
            }
        } else {
            for item in &self.items {
                if item.order > best && item.bounds.intersects(bounds) {
                    best = item.order;
                }
            }
        }
        best
    }

    #[inline]
    fn push(&mut self, bounds: NodeBounds<U>, [x, y, right, bottom]: [i32; 4], order: u32) {
        if self.items.is_empty() {
            self.heads.resize(Self::SLOTS, 0);
        }
        if self.items.is_empty() || self.items[self.max_item].order <= order {
            self.max_item = self.items.len();
        }
        for row in y..=bottom {
            for col in x..=right {
                let head = &mut self.heads[Self::slot(col, row)];
                let max_order = if *head == 0 {
                    order
                } else {
                    self.items[*head as usize - 1].max_order.max(order)
                };
                self.items.push(TileItem { bounds: bounds.clone(), order, max_order, next: *head });
                *head = u32::try_from(self.items.len()).expect("tile index overflow");
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct BoundsTree<U: Coordinate> {
    root: Option<usize>,
    tiles: Tiles<U>,
    // A local leaf witnessing the root's greatest order. Shared pages can
    // raise the maximum without leaving a local witness.
    max_leaf: Option<usize>,
    // When set, stack holds the path to the most recent local insertion.
    // A touching rectangle of the same order can grow this leaf in place.
    last_leaf: Option<usize>,
    nodes: Vec<Node<U>>,
    stack: Vec<usize>,
    // Exact source Paint ranges index the native shared nodes in this tree.
    // No duplicate geometry or previous tree ownership is retained.
    ordered_runs: Vec<(Range<usize>, usize)>,
}

impl<U: Coordinate> BoundsTree<U> {
    pub fn clear(&mut self) {
        self.tiles.items.clear();
        self.tiles.heads.clear();
        self.tiles.small_run = 0;
        self.root = None;
        self.max_leaf = None;
        self.last_leaf = None;
        self.nodes.clear();
        self.stack.clear();
        self.ordered_runs.clear();
    }

    pub(crate) fn retained_capacity(&self) -> usize {
        self.nodes.capacity() + self.stack.capacity() + self.ordered_runs.capacity()
            + self.tiles.items.capacity() + self.tiles.heads.capacity()
    }

    pub(crate) fn trim_for_reuse(&mut self, current: &Self, floor: usize, multiplier: usize) {
        let multiplier = multiplier.max(1);
        let node_target = floor.max(current.nodes.len());
        if self.nodes.capacity() > node_target.saturating_mul(multiplier) {
            self.nodes.shrink_to(node_target);
        }
        let tile_target = floor.max(current.tiles.items.len());
        if self.tiles.items.capacity() > tile_target.saturating_mul(multiplier) {
            self.tiles.items.shrink_to(tile_target);
        }
        if current.tiles.items.is_empty() && self.tiles.items.is_empty() {
            self.tiles.heads.shrink_to_fit();
        }
        let run_target = floor.min(8).max(current.ordered_runs.len());
        if self.ordered_runs.capacity() > run_target.saturating_mul(multiplier) {
            self.ordered_runs.shrink_to(run_target);
        }
        let stack_target = floor.min(8).max(current.stack.len());
        if self.stack.capacity() > stack_target.saturating_mul(multiplier) {
            self.stack.shrink_to(stack_target);
        }
    }

    pub fn insert(&mut self, new_bounds: Bounds<U>) -> u32 {
        self.insert_internal(new_bounds, None)
    }

    pub(crate) fn insert_ordered(&mut self, new_bounds: Bounds<U>, order: u32) -> u32 {
        self.insert_internal(new_bounds, Some(order))
    }

    /// Find a previously admitted run starting at this exact Paint offset.
    /// The original leaves were imported from a sorted typed stream.
    pub(crate) fn sorted_run_orders(&self, range: Range<usize>) -> Option<(usize, u32, u32)> {
        let i = self.ordered_runs.partition_point(|(run, _)| run.start < range.start);
        let (run, node) = self.ordered_runs.get(i)?;
        if run.start != range.start || run.end > range.end {
            return None;
        }
        let Node::Shared { page } = &self.nodes[*node] else { return None; };
        Some((run.end, page.first()?.max_ordering(), page.last()?.max_ordering()))
    }

    /// Import a proven static range as one immutable contiguous node page.
    /// Matching source runs share the page; only local connecting nodes are
    /// built again. The page contains no references to earlier trees.
    pub(crate) fn extend_ordered(
        &mut self,
        range: Range<usize>,
        previous: Option<&Self>,
        mut leaves: impl Iterator<Item = (Bounds<U>, u32)>,
    ) {
        let count = range.len();
        if count == 0 {
            return;
        }
        if count == 1 {
            let (bounds, order) = leaves.next().expect("qualified ordering leaf");
            self.insert_ordered(bounds, order);
            return;
        }
        self.last_leaf = None;
        self.stack.clear();
        let page = previous.and_then(|old| {
            let i = old.ordered_runs.partition_point(|(run, _)| run.start < range.start);
            let (old_range, node) = old.ordered_runs.get(i)?;
            if *old_range != range {
                return None;
            }
            match &old.nodes[*node] {
                Node::Shared { page } => Some(Arc::clone(page)),
                _ => None,
            }
        }).unwrap_or_else(|| {
            let mut nodes = Vec::with_capacity(count.saturating_mul(2).saturating_sub(1));
            Self::build_ordered_subtree(&mut nodes, count, &mut leaves);
            debug_assert!(leaves.next().is_none());
            Arc::new(nodes)
        });
        let subtree = self.nodes.len();
        self.nodes.push(Node::Shared { page });
        debug_assert!(self.ordered_runs.last().is_none_or(|(old, _)| old.end <= range.start));
        self.ordered_runs.push((range, subtree));
        let Some(mut index) = self.root else {
            self.root = Some(subtree);
            return;
        };
        let bounds = self.nodes[subtree].bounds().clone();
        let order = self.nodes[subtree].max_ordering();
        if self.max_leaf.is_some() && order > self.nodes[index].max_ordering() {
            self.max_leaf = None;
        }
        while let Node::Internal { left, right, bounds: node_bounds, .. } = &mut self.nodes[index] {
            let left = *left as usize;
            let right = *right as usize;
            *node_bounds = node_bounds.union(&bounds);
            self.stack.push(index);
            let left_cost = bounds.union(self.nodes[left].bounds()).half_perimeter();
            let right_cost = bounds.union(self.nodes[right].bounds()).half_perimeter();
            index = if left_cost < right_cost { left } else { right };
        }
        let _ = self.attach_subtree(index, subtree, order);
        self.stack.clear();
    }

    fn build_ordered_subtree(
        nodes: &mut Vec<Node<U>>,
        count: usize,
        leaves: &mut impl Iterator<Item = (Bounds<U>, u32)>,
    ) -> usize {
        if count == 1 {
            let (bounds, order) = leaves.next().expect("qualified ordering leaf");
            nodes.push(Node::Leaf { bounds: NodeBounds::from_bounds(&bounds), order });
        } else {
            let left_count = count / 2;
            let left = Self::build_ordered_subtree(nodes, left_count, leaves);
            let right = Self::build_ordered_subtree(nodes, count - left_count, leaves);
            Self::push_internal(nodes, left, right);
        }
        nodes.len() - 1
    }

    fn insert_internal(&mut self, new_bounds: Bounds<U>, retained_order: Option<u32>) -> u32 {
        let size = new_bounds.size;
        let new_bounds = NodeBounds::from_bounds(&new_bounds);
        let mut nearby = 0;
        if retained_order.is_none() {
            if self.tiles.items.is_empty() {
                if size.width.into() <= 2. * Tiles::<U>::EDGE
                    && size.height.into() <= 2. * Tiles::<U>::EDGE
                {
                    self.tiles.small_run += 1;
                } else {
                    self.tiles.small_run = 0;
                }
            }
            // Keep touching strips in the coalescing tree. Once the grid is
            // active every new order must account for both sets of leaves.
            if self.tiles.small_run >= 64 {
                let range = Tiles::range(&new_bounds);
                nearby = self.tiles.query(&new_bounds, range);
                if let Some([x, y, right, bottom]) = range
                    && right - x <= 1
                    && bottom - y <= 1
                {
                    self.last_leaf = None;
                    let root = self.root.expect("tile index requires an existing tree");
                    let order = self.find_max_ordering(root, &new_bounds, nearby) + 1;
                    self.tiles.push(new_bounds, [x, y, right, bottom], order);
                    return order;
                }
            }
            if let Some(order) = self.extend_last_leaf(&new_bounds, nearby) {
                if self.tiles.items.is_empty() {
                    self.tiles.small_run = 0;
                }
                return order;
            }
        }
        self.stack.clear();
        self.last_leaf = None;

        // If the tree is empty, make the root the new leaf.
        let Some(mut index) = self.root else {
            let order = retained_order.unwrap_or(1);
            let new_node = self.push_leaf(new_bounds, order);
            self.root = Some(new_node);
            self.max_leaf = Some(new_node);
            self.last_leaf = retained_order.is_none().then_some(new_node);
            return order;
        };

        // Like GPUI Fast's max-leaf check, an intersection with a leaf at
        // the root's maximum order proves the answer before walking siblings.
        let max_order = self.nodes[index].max_ordering();
        let search_overlaps = retained_order.is_none();
        let mut max_intersecting_ordering = if search_overlaps
            && self
                .max_leaf
                .is_some_and(|leaf| new_bounds.intersects(self.nodes[leaf].bounds()))
        {
            max_order.max(nearby)
        } else {
            nearby
        };
        while let Node::Internal {
            left,
            right,
            bounds: node_bounds,
            ..
        } = &mut self.nodes[index]
        {
            let left = *left as usize;
            let right = *right as usize;
            *node_bounds = node_bounds.union(&new_bounds);
            self.stack.push(index);

            // Descend to the best-fit child, based on which one would increase
            // the surface area the least. This attempts to keep the tree balanced
            // in terms of surface area. If there is an intersection with the other child,
            // add its keys to the intersections vector.
            let left_cost = new_bounds.union(self.nodes[left].bounds()).half_perimeter();
            let right_cost = new_bounds
                .union(self.nodes[right].bounds())
                .half_perimeter();
            if left_cost < right_cost {
                if search_overlaps && max_intersecting_ordering < max_order {
                    max_intersecting_ordering =
                        self.find_max_ordering(right, &new_bounds, max_intersecting_ordering);
                }
                index = left;
            } else {
                if search_overlaps && max_intersecting_ordering < max_order {
                    max_intersecting_ordering =
                        self.find_max_ordering(left, &new_bounds, max_intersecting_ordering);
                }
                index = right;
            }
        }

        // We've found a leaf ('index' now refers to a leaf node).
        // We'll insert a new parent node above the leaf and attach our new leaf to it.
        let sibling = index;

        // A terminal may be a local leaf or a whole immutable subtree.
        if search_overlaps && max_intersecting_ordering < max_order {
            max_intersecting_ordering =
                self.find_max_ordering(index, &new_bounds, max_intersecting_ordering);
        }

        let ordering = retained_order.unwrap_or(max_intersecting_ordering + 1);
        let new_node = self.push_leaf(new_bounds, ordering);
        if ordering >= max_order {
            self.max_leaf = Some(new_node);
        }
        let parent = self.attach_subtree(sibling, new_node, ordering);
        if retained_order.is_none() && let Some(parent) = parent {
            self.stack.push(parent);
            self.last_leaf = Some(new_node);
        } else {
            self.stack.clear();
        }
        ordering
    }

    fn extend_last_leaf(&mut self, new_bounds: &NodeBounds<U>, best: u32) -> Option<u32> {
        let leaf = self.last_leaf?;
        let Node::Leaf { bounds, order } = &self.nodes[leaf] else {
            unreachable!()
        };
        if !bounds.shares_full_edge(new_bounds) {
            return None;
        }

        // Touching geometry contributes no overlap. The rest of the tree
        // must assign the same order before the union can represent both.
        let order = *order;
        if self.find_max_ordering(self.root?, new_bounds, best) + 1 != order {
            return None;
        }

        for index in self.stack.iter().copied().chain(std::iter::once(leaf)) {
            match &mut self.nodes[index] {
                Node::Internal { bounds, .. } | Node::Leaf { bounds, .. } => {
                    *bounds = bounds.union(new_bounds);
                }
                Node::Shared { .. } => unreachable!(),
            }
        }
        Some(order)
    }

    fn attach_subtree(&mut self, sibling: usize, subtree: usize, ordering: u32) -> Option<usize> {
        let new_parent = Self::push_internal(&mut self.nodes, sibling, subtree);
        self.replace_subtree(self.stack.last().copied(), sibling, new_parent);

        for &node_index in self.stack.iter().rev() {
            let Node::Internal {
                max_order: max_ordering,
                ..
            } = &mut self.nodes[node_index]
            else {
                unreachable!()
            };
            if *max_ordering >= ordering {
                break;
            }
            *max_ordering = ordering;
        }
        // Preserve the spatial insertion heuristic on ordinary trees. A
        // monotonic stream can instead descend through nearly every leaf.
        let leaves = self.nodes.len().div_ceil(2);
        if self.stack.len() + 1 > 2 * leaves.ilog2() as usize + 4 {
            self.rebalance_deep_path(new_parent);
            return None;
        }
        Some(new_parent)
    }

    fn replace_subtree(&mut self, parent: Option<usize>, old: usize, new: usize) {
        if let Some(parent) = parent {
            let Node::Internal { left, right, .. } = &mut self.nodes[parent] else {
                unreachable!();
            };
            let new = u32::try_from(new).expect("ordering tree index overflow");
            if *left as usize == old {
                *left = new;
            } else {
                debug_assert_eq!(*right as usize, old);
                *right = new;
            }
        } else {
            self.root = Some(new);
        }
    }

    fn rebalance_deep_path(&mut self, mut child: usize) {
        // Every sibling counted here is disjoint from the earlier ones.
        // Treat a shared page as one leaf of the outer tree.
        let mut leaves = 2;
        for (offset, &parent) in self.stack.iter().enumerate().rev() {
            let Node::Internal { left, right, .. } = self.nodes[parent] else {
                unreachable!();
            };
            let sibling = if left as usize == child { right } else { left };
            let total = leaves + self.leaf_count(sibling as usize);
            if leaves > total * 2 / 3 {
                let outer_parent = self.stack[..offset].last().copied();
                let mut indices = SmallVec::with_capacity(total * 2 - 1);
                self.collect_subtree(parent, &mut indices);
                let balanced = self.rebuild_subtree(&indices);
                self.replace_subtree(outer_parent, parent, balanced);
                return;
            }
            child = parent;
            leaves = total;
        }
    }

    fn leaf_count(&self, index: usize) -> usize {
        match self.nodes[index] {
            Node::Internal { left, right, .. } => {
                self.leaf_count(left as usize) + self.leaf_count(right as usize)
            }
            _ => 1,
        }
    }

    fn collect_subtree(&self, index: usize, indices: &mut SmallVec<[usize; 32]>) {
        match self.nodes[index] {
            Node::Internal { left, right, .. } => {
                self.collect_subtree(left as usize, indices);
                indices.push(index);
                self.collect_subtree(right as usize, indices);
            }
            _ => indices.push(index),
        }
    }

    fn rebuild_subtree(&mut self, indices: &[usize]) -> usize {
        if let [leaf] = indices {
            return *leaf;
        }
        // In-order traversal places internal slots at odd indices. Keep
        // the spatial ordering and reuse all original slots and payloads.
        let middle = (indices.len() / 2) | 1;
        let left = self.rebuild_subtree(&indices[..middle]);
        let right = self.rebuild_subtree(&indices[middle + 1..]);
        let index = indices[middle];
        self.nodes[index] = Node::internal(&self.nodes, left, right);
        index
    }

    fn find_max_ordering(&self, index: usize, bounds: &NodeBounds<U>, max_ordering: u32) -> u32 {
        Self::find_in_nodes(&self.nodes, index, bounds, max_ordering)
    }

    fn find_in_nodes(
        mut nodes: &[Node<U>],
        mut index: usize,
        bounds: &NodeBounds<U>,
        mut best: u32,
    ) -> u32 {
        loop {
            match &nodes[index] {
                Node::Shared { page } => {
                    nodes = page;
                    index = nodes.len() - 1;
                }
                Node::Leaf {
                    bounds: node_bounds,
                    order,
                } => {
                    return if *order > best && bounds.intersects(node_bounds) {
                        *order
                    } else {
                        best
                    };
                }
                Node::Internal {
                    left,
                    right,
                    bounds: node_bounds,
                    max_order,
                } => {
                    if *max_order <= best || !bounds.intersects(node_bounds) {
                        return best;
                    }
                    // One child owns the subtree maximum. Probe it first,
                    // then continue in the other child only if it can win.
                    let left = *left as usize;
                    let right = *right as usize;
                    let (first, second) = if nodes[right].max_ordering() == *max_order {
                        (right, left)
                    } else {
                        (left, right)
                    };
                    best = Self::find_in_nodes(nodes, first, bounds, best);
                    if best == *max_order {
                        return best;
                    }
                    index = second;
                }
            }
        }
    }

    fn push_leaf(&mut self, bounds: NodeBounds<U>, order: u32) -> usize {
        self.nodes.push(Node::Leaf { bounds, order });
        self.nodes.len() - 1
    }

    fn push_internal(nodes: &mut Vec<Node<U>>, left: usize, right: usize) -> usize {
        nodes.push(Node::internal(nodes, left, right));
        nodes.len() - 1
    }
}

impl<U: Coordinate> Default for BoundsTree<U> {
    fn default() -> Self {
        BoundsTree {
            root: None,
            tiles: Tiles::default(),
            max_leaf: None,
            last_leaf: None,
            nodes: Vec::new(),
            stack: Vec::new(),
            ordered_runs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
enum Node<U: Coordinate> {
    Leaf {
        bounds: NodeBounds<U>,
        order: u32,
    },
    Shared {
        page: Arc<Vec<Node<U>>>,
    },
    Internal {
        left: u32,
        right: u32,
        bounds: NodeBounds<U>,
        max_order: u32,
    },
}

impl<U: Coordinate> Node<U> {
    fn internal(nodes: &[Self], left: usize, right: usize) -> Self {
        let left_node = &nodes[left];
        let right_node = &nodes[right];
        Self::Internal {
            bounds: left_node.bounds().union(right_node.bounds()),
            left: u32::try_from(left).expect("ordering tree index overflow"),
            right: u32::try_from(right).expect("ordering tree index overflow"),
            max_order: cmp::max(left_node.max_ordering(), right_node.max_ordering()),
        }
    }

    fn bounds(&self) -> &NodeBounds<U> {
        match self {
            Node::Leaf { bounds, .. } => bounds,
            Node::Shared { page } => page.last().expect("nonempty page").bounds(),
            Node::Internal { bounds, .. } => bounds,
        }
    }

    fn max_ordering(&self) -> u32 {
        match self {
            Node::Leaf {
                order: ordering, ..
            } => *ordering,
            Node::Shared { page } => page.last().expect("nonempty page").max_ordering(),
            Node::Internal {
                max_order: max_ordering,
                ..
            } => *max_ordering,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bounds, Point, Size};
    use rand::{RngExt as _, SeedableRng};

    #[test]
    fn test_insert() {
        let mut tree = BoundsTree::<f32>::default();
        let bounds1 = Bounds {
            origin: Point { x: 0.0, y: 0.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };
        let bounds2 = Bounds {
            origin: Point { x: 5.0, y: 5.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };
        let bounds3 = Bounds {
            origin: Point { x: 10.0, y: 10.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };

        // Insert the bounds into the tree and verify the order is correct
        assert_eq!(tree.insert(bounds1), 1);
        assert_eq!(tree.insert(bounds2), 2);
        assert_eq!(tree.insert(bounds3), 3);

        // Insert non-overlapping bounds and verify they can reuse orders
        let bounds4 = Bounds {
            origin: Point { x: 20.0, y: 20.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };
        let bounds5 = Bounds {
            origin: Point { x: 40.0, y: 40.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };
        let bounds6 = Bounds {
            origin: Point { x: 25.0, y: 25.0 },
            size: Size {
                width: 10.0,
                height: 10.0,
            },
        };
        assert_eq!(tree.insert(bounds4), 1); // bounds4 does not overlap with bounds1, bounds2, or bounds3
        assert_eq!(tree.insert(bounds5), 1); // bounds5 does not overlap with any other bounds
        assert_eq!(tree.insert(bounds6), 2); // bounds6 overlaps with bounds4, so it should have a different order
    }

    #[test]
    fn touching_rows_share_one_leaf_and_keep_future_overlap_orders() {
        let rect = |x, y, width, height| {
            Bounds::new(Point { x, y }, Size { width, height })
        };
        let mut tree = BoundsTree::default();
        assert_eq!(tree.insert(rect(0.0f32, 0.0, 10.0, 4096.0)), 1);
        for y in 0..4096 {
            assert_eq!(tree.insert(rect(0.0, y as f32, 10.0, 1.0)), 2);
        }
        assert_eq!(tree.nodes.len(), 3);
        assert_eq!(tree.insert(rect(9.0, 4094.5, 2.0, 1.0)), 3);
        assert_eq!(tree.insert(rect(0.0, 4096.0, 10.0, 1.0)), 1);
        assert_eq!(tree.insert(rect(0.0, 4097.0, 10.0, 1.0)), 1);
        assert_eq!(tree.insert(rect(0.0, 4096.5, 1.0, 1.0)), 2);

        tree.clear();
        assert_eq!(tree.insert(rect(0.0, 0.0, 1.0, 1.0)), 1);
        assert_eq!(tree.insert(rect(1.0, 0.0, 1.0, 1.0)), 1);
        assert_eq!(tree.nodes.len(), 1);
        // A partial shared edge would fill the empty upper-right corner.
        assert_eq!(tree.insert(rect(2.0, 0.0, 1.0, 0.5)), 1);
        assert_eq!(tree.insert(rect(2.0, 0.5, 1.0, 0.5)), 1);
    }

    #[test]
    fn ordered_rectangles_keep_a_shallow_tree_and_exact_draw_order() {
        let mut tree = BoundsTree::default();
        for row in 0..4096 {
            let bounds = Bounds::new(
                Point { x: 0.0f32, y: row as f32 },
                Size { width: 600.0, height: 1.5 },
            );
            assert_eq!(tree.insert(bounds), row + 1);
        }
        let mut pending = vec![(tree.root.unwrap(), 0)];
        while let Some((index, depth)) = pending.pop() {
            assert!(depth <= 29);
            if let Node::Internal { left, right, .. } = tree.nodes[index] {
                pending.push((left as usize, depth + 1));
                pending.push((right as usize, depth + 1));
            }
        }
        let first_row = Bounds::new(Point { x: 0.0, y: 0.0 }, Size { width: 600.0, height: 1. });
        assert_eq!(tree.insert(first_row), 2);
    }

    #[test]
    fn deep_rebuild_keeps_shared_pages_addressable() {
        let mut tree = BoundsTree::default();
        let rect = |x| Bounds::new(Point { x, y: 0.0f32 }, Size { width: 1.0, height: 1.0 });
        for i in 0..256 {
            let x = 3.0 * i as f32;
            let order = i as u32 * 2 + 1;
            tree.extend_ordered(i * 3..i * 3 + 2, None, [(rect(x), order), (rect(x + 1.0), order + 1)].into_iter());
            assert_eq!(tree.insert(rect(x + 2.0)), 1);
        }
        for i in 0..256 {
            let order = i as u32 * 2 + 1;
            assert_eq!(tree.sorted_run_orders(i * 3..i * 3 + 2), Some((i * 3 + 2, order, order + 1)));
        }
        assert_eq!(tree.insert(rect(0.0)), 2);
        assert_eq!(tree.insert(rect(766.0)), 513);
    }

    #[test]
    fn test_random_iterations() {
        let max_bounds = 100;
        for seed in 1..=1000 {
            // let seed = 44;
            let mut tree = BoundsTree::default();
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed as u64);
            let mut expected_quads: Vec<(Bounds<f32>, u32)> = Vec::new();

            // Insert a random number of random AABBs into the tree.
            let num_bounds = rng.random_range(1..=max_bounds);
            for _ in 0..num_bounds {
                let min_x: f32 = rng.random_range(-100.0..100.0);
                let min_y: f32 = rng.random_range(-100.0..100.0);
                let width: f32 = rng.random_range(0.0..50.0);
                let height: f32 = rng.random_range(0.0..50.0);
                let bounds = Bounds {
                    origin: Point { x: min_x, y: min_y },
                    size: Size { width, height },
                };

                let expected_ordering = expected_quads
                    .iter()
                    .filter_map(|quad| quad.0.intersects(&bounds).then_some(quad.1))
                    .max()
                    .unwrap_or(0)
                    + 1;
                expected_quads.push((bounds, expected_ordering));

                // Insert the AABB into the tree and collect intersections.
                let actual_ordering = tree.insert(bounds);
                assert_eq!(actual_ordering, expected_ordering);
            }
        }
    }

    #[test]
    fn shared_subtree_keeps_far_corner_at_large_coordinate_span() {
        let rect = |x, width| Bounds::new(Point { x, y: 0.0f32 }, Size { width, height: 1.0 });
        let left = rect(-16_777_216.0, 1.0);
        let right = rect(0.5, 0.5);
        let query = rect(0.5, 0.25);
        assert!(right.intersects(&query));
        let mut tree = BoundsTree::default();
        tree.extend_ordered(0..2, None, [(left, 1), (right, 2)].into_iter());
        assert_eq!(tree.insert(query), 3);
    }

    #[test]
    fn unordered_leaf_does_not_poison_shared_subtree_bounds() {
        let rect = |x| Bounds::new(Point { x, y: 0.0f32 }, Size { width: 1.0, height: 1.0 });
        for leaves in [
            [(rect(f32::NAN), 1), (rect(2.0), 2)],
            [(rect(2.0), 2), (rect(f32::NAN), 1)],
        ] {
            let mut tree = BoundsTree::default();
            tree.extend_ordered(0..2, None, leaves.into_iter());
            assert_eq!(tree.insert(rect(2.0)), 3);
        }
    }

    #[test]
    fn ordered_subtrees_preserve_future_intersection_orders() {
        for seed in 0..100 {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            let mut tree = BoundsTree::default();
            let mut reference = Vec::<(Bounds<f32>, u32)>::new();
            let mut random_bounds = || Bounds::new(
                Point { x: rng.random_range(-100.0..100.0), y: rng.random_range(-100.0..100.0) },
                Size { width: rng.random_range(1.0..40.0), height: rng.random_range(1.0..40.0) },
            );
            for count in [0, 1, 2, 7, 32, 3, 64, 11] {
                let mut batch = Vec::new();
                for _ in 0..count {
                    let bounds = random_bounds();
                    let order = reference.iter()
                        .filter(|(old, _)| old.intersects(&bounds))
                        .map(|(_, order)| *order)
                        .max().unwrap_or(0) + 1;
                    reference.push((bounds, order));
                    batch.push((bounds, order));
                }
                let end = reference.len();
                tree.extend_ordered(end - batch.len()..end, None, batch.into_iter());
                for _ in 0..8 {
                    let bounds = random_bounds();
                    let expected = reference.iter()
                        .filter(|(old, _)| old.intersects(&bounds))
                        .map(|(_, order)| *order)
                        .max().unwrap_or(0) + 1;
                    assert_eq!(tree.insert(bounds), expected, "seed={seed}");
                    reference.push((bounds, expected));
                }
            }
        }
    }

    #[test]
    fn tile_orders_match_linear_scan_across_collisions_pages_and_large_overlaps() {
        let mut tree = BoundsTree::default();
        let mut reference = Vec::<(Bounds<f32>, u32)>::new();
        let mut rng = rand::rngs::StdRng::seed_from_u64(631);
        for i in 0..1800 {
            if i == 500 {
                let page = [(reference[31].0, 750), (reference[51].0, 755)];
                tree.extend_ordered(500..502, None, page.into_iter());
                reference.extend(page);
            }
            let size = match i {
                100.. if i % 41 == 0 => 590.,
                100.. if i % 19 == 0 => 91.,
                _ => rng.random_range(0.5..20.),
            };
            let x = rng.random_range(-160.0..160.0);
            let y = rng.random_range(-120.0..120.0);
            let offset = if i % 7 == 0 { 2048. * 24. } else { 0. };
            let bounds = Bounds::new(
                Point { x: x + offset, y },
                Size { width: size, height: size },
            );
            let expected = reference.iter()
                .filter(|(old, _)| old.intersects(&bounds))
                .map(|(_, order)| *order)
                .max().unwrap_or(0) + 1;
            assert_eq!(tree.insert(bounds), expected, "insert {i}");
            reference.push((bounds, expected));
        }
        assert!(!tree.tiles.items.is_empty());
        tree.clear();
        assert_eq!(tree.insert(reference[0].0), 1);
    }

    #[test]
    fn retained_page_can_supersede_the_maximum_local_leaf() {
        let bounds = |x| {
            Bounds::new(
                Point { x, y: 0.0 },
                Size {
                    width: 10.0,
                    height: 10.0,
                },
            )
        };
        let mut tree = BoundsTree::default();
        assert_eq!(tree.insert(bounds(0.0)), 1);
        tree.extend_ordered(
            0..2,
            None,
            [(bounds(0.0), 7), (bounds(40.0), 8)].into_iter(),
        );
        assert_eq!(tree.insert(bounds(0.0)), 8);
        assert_eq!(tree.insert(bounds(40.0)), 9);
        assert_eq!(tree.insert(bounds(40.0)), 10);
    }

    #[test]
    fn retained_order_pages_share_without_retaining_old_connections() {
        let bounds = |x: f32| Bounds::new(
            Point { x, y: 0.0 },
            Size { width: 10.0, height: 10.0 },
        );
        let mut previous = BoundsTree::default();
        previous.extend_ordered(0..32, None, (0..32).map(|i| (bounds(i as f32), i + 1)));
        previous.insert(bounds(100.0));
        let mut current = BoundsTree::default();
        current.extend_ordered(0..32, Some(&previous), std::iter::empty());
        let Node::Shared { page: old } = &previous.nodes[previous.ordered_runs[0].1] else { panic!("page") };
        let Node::Shared { page: new } = &current.nodes[current.ordered_runs[0].1] else { panic!("page") };
        assert!(Arc::ptr_eq(old, new));
        previous.clear();
        assert_eq!(current.insert(bounds(30.0)), 33);
        assert_eq!(current.insert(bounds(100.0)), 1);
        assert_eq!(current.insert(bounds(30.0)), 34);
    }

    #[test]
    fn retained_orders_preserve_future_insert_order() {
        let bounds = [
            Bounds::new(
                Point { x: 0.0, y: 0.0 },
                Size {
                    width: 12.0,
                    height: 12.0,
                },
            ),
            Bounds::new(
                Point { x: 4.0, y: 4.0 },
                Size {
                    width: 12.0,
                    height: 12.0,
                },
            ),
            Bounds::new(
                Point { x: 30.0, y: 30.0 },
                Size {
                    width: 5.0,
                    height: 5.0,
                },
            ),
        ];
        let following = Bounds::new(
            Point { x: 8.0, y: 8.0 },
            Size {
                width: 12.0,
                height: 12.0,
            },
        );

        let mut original = BoundsTree::default();
        let orders = bounds.map(|bounds| original.insert(bounds));
        let expected_following_order = original.insert(following);

        let mut retained = BoundsTree::default();
        for (bounds, order) in bounds.into_iter().zip(orders) {
            retained.insert_ordered(bounds, order);
        }

        assert_eq!(retained.insert(following), expected_following_order);
    }

    #[test]
    fn scaled_coordinate_keys_preserve_order_and_exact_bits() {
        let values = [
            f32::from_bits(0xffc0_0001),
            f32::NEG_INFINITY,
            -1.25,
            -0.0,
            0.0,
            0.25,
            f32::INFINITY,
            f32::from_bits(0x7fc0_0001),
        ];
        for a in values {
            let key = ScaledPixels(a).encode();
            assert_eq!(ScaledPixels::decode(key).0.to_bits(), a.to_bits());
            for b in values {
                assert_eq!(key.cmp(&ScaledPixels(b).encode()), a.total_cmp(&b));
            }
        }
        assert!(size_of::<Node<ScaledPixels>>() <= 32);
    }
}
