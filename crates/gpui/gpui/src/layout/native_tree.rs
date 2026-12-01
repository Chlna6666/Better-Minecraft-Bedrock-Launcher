//! GPUI owns the layout graph and its generational identities. Taffy supplies
//! only the official layout algorithms and the per-node cache implementation.
//! No TaffyTree, shadow graph, callback registration or rounded layout copy
//! participates in production layout. GPUI snaps absolute bounds itself.
use crate::{Bounds, LayoutId, Pixels};
use slotmap::{DefaultKey, SlotMap};
use taffy::{
    AvailableSpace, Cache, CacheTree, ClearState, DetailedGridInfo, DetailedLayoutInfo,
    Display, Layout, LayoutBlockContainer, LayoutContainingBlock, LayoutFlexboxContainer,
    LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, NodeId, RunMode,
    Size, Style, TaffyError, TraversePartialTree, TraverseTree,
    compute::{BlockContext, compute_block_layout, compute_cached_layout,
        compute_flexbox_layout, compute_grid_layout, compute_hidden_layout,
        compute_oof_layout, compute_root_layout},
};
use super::layout_bounds::LayoutIdMap;

type Result<T> = std::result::Result<T, TaffyError>;

struct NativeLayoutNode {
    style: Style,
    layout: Layout,
    cache: Cache,
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    // CSS out-of-flow children are not necessarily direct children of their
    // containing block. Preserve Taffy's separate positioning relationship.
    hoisted: Vec<NodeId>,
    detailed: DetailedLayoutInfo,
}

impl NativeLayoutNode {
    fn new(style: Style) -> Self {
        Self {
            style,
            layout: Layout::new(),
            cache: Cache::new(),
            parent: None,
            children: Vec::new(),
            hoisted: Vec::new(),
            detailed: DetailedLayoutInfo::None,
        }
    }
}

#[derive(Default)]
pub(super) struct NativeLayoutTree {
    nodes: SlotMap<DefaultKey, NativeLayoutNode>,
}

#[inline]
fn key(id: NodeId) -> DefaultKey {
    id.into()
}

impl NativeLayoutTree {
    pub(super) fn new() -> Self {
        Self { nodes: SlotMap::with_key() }
    }

    pub(super) fn new_leaf(&mut self, style: Style) -> Result<NodeId> {
        Ok(self.nodes.insert(NativeLayoutNode::new(style)).into())
    }

    pub(super) fn new_with_children(&mut self, style: Style, children: &[NodeId]) -> Result<NodeId> {
        for &child in children {
            self.node(child)?;
        }
        let id = self.new_leaf(style)?;
        self.set_children(id, children)?;
        Ok(id)
    }

    #[inline]
    fn node(&self, id: NodeId) -> Result<&NativeLayoutNode> {
        self.nodes.get(key(id)).ok_or(TaffyError::InvalidInputNode(id))
    }

    #[inline]
    fn node_mut(&mut self, id: NodeId) -> Result<&mut NativeLayoutNode> {
        self.nodes.get_mut(key(id)).ok_or(TaffyError::InvalidInputNode(id))
    }

    pub(super) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(key(id)).and_then(|node| node.parent)
    }

    pub(super) fn remove(&mut self, id: NodeId) -> Result<NodeId> {
        let node = self.nodes.remove(key(id)).ok_or(TaffyError::InvalidInputNode(id))?;
        if let Some(parent) = node.parent {
            self.node_mut(parent)?.children.retain(|child| *child != id);
            self.mark_dirty(parent)?;
        }
        for child in node.children {
            self.node_mut(child)?.parent = None;
        }
        Ok(id)
    }

    pub(super) fn remove_child(&mut self, parent: NodeId, child: NodeId) -> Result<NodeId> {
        let node = self.node_mut(parent)?;
        let index = node.children.iter().position(|id| *id == child)
            .ok_or(TaffyError::InvalidChildNode(child))?;
        node.children.remove(index);
        self.node_mut(child)?.parent = None;
        self.mark_dirty(parent)?;
        Ok(child)
    }

    pub(super) fn set_children(&mut self, parent: NodeId, children: &[NodeId]) -> Result<()> {
        // Validate handles before mutating links. The GPUI request path ensures
        // an acyclic, uniquely parented tree; it also tracks robbed parents.
        self.node(parent)?;
        for &child in children {
            self.node(child)?;
        }

        // Reuse the existing allocation instead of creating a second child list.
        let mut old = std::mem::take(&mut self.node_mut(parent)?.children);
        for child in old.drain(..) {
            self.node_mut(child)?.parent = None;
        }
        for &child in children {
            if let Some(previous) = self.parent(child) {
                self.remove_child(previous, child)?;
            }
            self.node_mut(child)?.parent = Some(parent);
            old.push(child);
        }
        self.node_mut(parent)?.children = old;
        self.mark_dirty(parent)
    }

    pub(super) fn style(&self, id: NodeId) -> Result<&Style> {
        Ok(&self.node(id)?.style)
    }

    pub(super) fn set_style(&mut self, id: NodeId, style: Style) -> Result<()> {
        self.node_mut(id)?.style = style;
        self.mark_dirty(id)
    }

    pub(super) fn layout(&self, id: NodeId) -> Result<&Layout> {
        Ok(&self.node(id)?.layout)
    }

    // Independent subtree layout may replace the root's parent-assigned
    // location and order. Retain the new box size and measurement results.
    pub(super) fn restore_placement(&mut self, id: NodeId, placement: &Layout) {
        let layout = &mut self.nodes[key(id)].layout;
        layout.location = placement.location;
        layout.order = placement.order;
    }

    pub(super) fn dirty(&self, id: NodeId) -> Result<bool> {
        Ok(self.node(id)?.cache.is_empty())
    }

    pub(super) fn mark_dirty(&mut self, mut id: NodeId) -> Result<()> {
        // Preserve the official tree's cache invalidation contract. An already
        // dirty node has already propagated invalidation to its ancestors.
        loop {
            let node = self.node_mut(id)?;
            if matches!(node.cache.clear(), ClearState::AlreadyEmpty) {
                break;
            }
            let Some(parent) = node.parent else { break; };
            id = parent;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn total_node_count(&self) -> usize {
        self.nodes.len()
    }

    #[cfg(test)]
    pub(super) fn children(&self, id: NodeId) -> Result<&[NodeId]> {
        Ok(&self.node(id)?.children)
    }

    #[cfg(test)]
    pub(super) fn child_at_index(&self, id: NodeId, index: usize) -> Result<NodeId> {
        self.node(id)?.children.get(index).copied().ok_or(TaffyError::ChildIndexOutOfBounds {
            parent: id,
            child_index: index,
            child_count: self.node(id)?.children.len(),
        })
    }

    pub(super) fn compute<M>(
        &mut self,
        root: NodeId,
        available: Size<AvailableSpace>,
        measure: M,
        writes: Option<BoundsWrites<'_>>,
    ) -> Result<()>
    where
        M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
    {
        self.node(root)?;
        let mut pass = NativeLayoutPass { tree: self, measure, writes };
        compute_root_layout(&mut pass, root, available);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn compute_layout(&mut self, root: NodeId, available: Size<AvailableSpace>) -> Result<()> {
        self.compute(root, available, |inputs, _, style| {
            taffy::compute_leaf_layout(inputs, style, |_, _| 0., |_, _| Size::ZERO)
        }, None)
    }
}

impl TraversePartialTree for NativeLayoutTree {
    type ChildIter<'a> = std::iter::Copied<std::slice::Iter<'a, NodeId>> where Self: 'a;

    #[inline]
    fn child_ids(&self, id: NodeId) -> Self::ChildIter<'_> {
        self.nodes[key(id)].children.iter().copied()
    }

    #[inline]
    fn child_count(&self, id: NodeId) -> usize {
        self.nodes[key(id)].children.len()
    }

    #[inline]
    fn get_child_id(&self, id: NodeId, index: usize) -> NodeId {
        self.nodes[key(id)].children[index]
    }
}

impl TraverseTree for NativeLayoutTree {}

/// A frame-local write record, not another layout representation.
pub(super) struct BoundsMutation {
    pub(super) id: LayoutId,
    pub(super) moved: bool,
}

/// The existing GPUI coordinate caches are borrowed only during computation.
/// No persistent observer, trait object, or post-layout tree scan.
pub(super) struct BoundsWrites<'a> {
    pub(super) origins: &'a LayoutIdMap<(f32, f32)>,
    pub(super) bounds: &'a LayoutIdMap<Bounds<Pixels>>,
    pub(super) mutations: &'a mut Vec<BoundsMutation>,
}

/// Short-lived borrow of the authoritative graph plus the measurement
/// context. The algorithms operate directly on the native nodes.
struct NativeLayoutPass<'a, M> {
    tree: &'a mut NativeLayoutTree,
    measure: M,
    writes: Option<BoundsWrites<'a>>,
}

impl<M> TraversePartialTree for NativeLayoutPass<'_, M> {
    type ChildIter<'a> = std::iter::Copied<std::slice::Iter<'a, NodeId>> where Self: 'a;

    #[inline]
    fn child_ids(&self, id: NodeId) -> Self::ChildIter<'_> {
        self.tree.child_ids(id)
    }

    #[inline]
    fn child_count(&self, id: NodeId) -> usize {
        self.tree.child_count(id)
    }

    #[inline]
    fn get_child_id(&self, id: NodeId, index: usize) -> NodeId {
        self.tree.get_child_id(id, index)
    }
}

impl<M> TraverseTree for NativeLayoutPass<'_, M> {}

impl<M> NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    fn dispatch(&mut self, id: NodeId, input: LayoutInput, block: Option<&mut BlockContext<'_>>) -> LayoutOutput {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let node = &tree.tree.nodes[key(id)];
            let mut output = match (node.style.display, !node.children.is_empty()) {
                (Display::None, _) => compute_hidden_layout(tree, id),
                (Display::Block, true) => compute_block_layout(tree, id, input, block),
                (Display::FlowRoot, true) => compute_block_layout(tree, id, input, None),
                (Display::Flex, true) => compute_flexbox_layout(tree, id, input),
                (Display::Grid, true) => compute_grid_layout(tree, id, input),
                (_, false) => (tree.measure)(input, id, &node.style),
            };
            // Full layout alone positions absolute/fixed descendants. Preserve
            // the out-of-flow candidates in the official cache output.
            if input.run_mode == RunMode::PerformLayout {
                compute_oof_layout(tree, id, &mut output);
            }
            output
        })
    }
}

impl<M> LayoutPartialTree for NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    type CoreContainerStyle<'a> = &'a Style where Self: 'a;
    type CustomIdent = String;

    #[inline]
    fn get_core_container_style(&self, id: NodeId) -> &Style {
        &self.tree.nodes[key(id)].style
    }

    #[inline]
    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        let previous = &mut self.tree.nodes[key(id)].layout;
        if let Some(writes) = &mut self.writes {
            let moved = previous.location != layout.location;
            let resized = previous.size != layout.size;
            if moved || resized {
                let id = LayoutId::from(id);
                if (moved && writes.origins.get(&id).is_some())
                    || (resized && writes.bounds.get(&id).is_some())
                {
                    writes.mutations.push(BoundsMutation { id, moved });
                }
            }
        }
        *previous = *layout;
    }

    #[inline]
    fn compute_child_layout(&mut self, id: NodeId, input: LayoutInput) -> LayoutOutput {
        self.dispatch(id, input, None)
    }
}

impl<M> CacheTree for NativeLayoutPass<'_, M> {
    #[inline]
    fn cache_get(&mut self, id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        self.tree.nodes[key(id)].cache.get(input)
    }

    #[inline]
    fn cache_store(&mut self, id: NodeId, input: &LayoutInput, output: LayoutOutput) {
        self.tree.nodes[key(id)].cache.store(input, output);
    }

    #[inline]
    fn cache_clear(&mut self, id: NodeId) {
        self.tree.nodes[key(id)].cache.clear();
    }
}

impl<M> LayoutContainingBlock for NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    type OofItemStyle<'a> = &'a Style where Self: 'a;

    fn get_oof_item_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn clear_hoisted_children(&mut self, id: NodeId) {
        self.tree.nodes[key(id)].hoisted.clear();
    }

    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        self.tree.nodes[key(id)].hoisted.extend_from_slice(hoisted);
    }

    fn get_detailed_layout_info(&self, id: NodeId) -> &DetailedLayoutInfo {
        &self.tree.nodes[key(id)].detailed
    }
}

impl<M> LayoutBlockContainer for NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    type BlockContainerStyle<'a> = &'a Style where Self: 'a;
    type BlockItemStyle<'a> = &'a Style where Self: 'a;

    fn get_block_container_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn get_block_child_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn compute_block_child_layout(&mut self, id: NodeId, input: LayoutInput, block: Option<&mut BlockContext<'_>>) -> LayoutOutput {
        self.dispatch(id, input, block)
    }
}

impl<M> LayoutFlexboxContainer for NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    type FlexboxContainerStyle<'a> = &'a Style where Self: 'a;
    type FlexboxItemStyle<'a> = &'a Style where Self: 'a;

    fn get_flexbox_container_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn get_flexbox_child_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }
}

impl<M> LayoutGridContainer for NativeLayoutPass<'_, M>
where M: FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput,
{
    type GridContainerStyle<'a> = &'a Style where Self: 'a;
    type GridItemStyle<'a> = &'a Style where Self: 'a;

    fn get_grid_container_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn get_grid_child_style(&self, id: NodeId) -> &Style {
        self.get_core_container_style(id)
    }

    fn set_detailed_grid_info(&mut self, id: NodeId, detail: DetailedGridInfo) {
        self.tree.nodes[key(id)].detailed = DetailedLayoutInfo::Grid(Box::new(detail));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taffy::{Dimension, LengthPercentageAuto, Position, TaffyTree};
    use taffy::style_helpers::{TaffyMaxContent, TaffyMinContent};

    fn sized(display: Display, width: f32, height: f32) -> Style {
        Style {
            display,
            size: Size { width: Dimension::length(width), height: Dimension::length(height) },
            ..Style::default()
        }
    }

    // The official high-level tree is a test oracle only. Both paths run the
    // same published algorithms with rounding disabled, just as GPUI does.
    #[test]
    fn mixed_layout_matches_official_tree_after_mutation() {
        let mut official = TaffyTree::<()>::new();
        official.disable_rounding();
        let mut native = NativeLayoutTree::new();
        let mut pairs = Vec::new();
        let mut absolute = sized(Display::Flex, 19.5, 11.);
        absolute.position = Position::Absolute;
        absolute.inset.left = LengthPercentageAuto::percent(0.25);
        let mut fixed = sized(Display::Block, 8., 9.);
        fixed.position = Position::Fixed;
        for style in [sized(Display::Flex, 35., 17.), absolute, fixed, sized(Display::None, 9., 13.)] {
            pairs.push((native.new_leaf(style.clone()).unwrap(), official.new_leaf(style).unwrap()));
        }
        let mut nested = pairs[3];
        for display in [Display::Block, Display::FlowRoot, Display::Grid, Display::Flex] {
            let style = sized(display, 133.5, 72.25);
            let mut children = vec![nested];
            if display == Display::Block {
                // Hoist through an unpositioned block to the positioned root.
                children.push(pairs[1]);
            }
            if display == Display::Grid {
                children.push(pairs[2]);
            }
            let actual_children: Vec<_> = children.iter().map(|pair| pair.0).collect();
            let expected_children: Vec<_> = children.iter().map(|pair| pair.1).collect();
            let node = native.new_with_children(style.clone(), &actual_children).unwrap();
            let expected = official.new_with_children(style, &expected_children).unwrap();
            nested = (node, expected);
            pairs.push(nested);
        }
        let mut style = sized(Display::Flex, 300., 200.);
        style.position = Position::Relative;
        let children = [pairs[0], nested];
        let root = native.new_with_children(style.clone(), &children.map(|p| p.0)).unwrap();
        let expected_root = official.new_with_children(style, &children.map(|p| p.1)).unwrap();
        pairs.push((root, expected_root));
        let available = Size { width: AvailableSpace::Definite(300.), height: AvailableSpace::Definite(200.) };
        for iteration in 0..2 {
            if iteration == 1 {
                let style = sized(Display::Flex, 61.25, 33.5);
                native.set_style(pairs[0].0, style.clone()).unwrap();
                official.set_style(pairs[0].1, style).unwrap();
            }
            native.compute_layout(root, available).unwrap();
            official.compute_layout(expected_root, available).unwrap();
            for &(actual, expected) in &pairs {
                assert_eq!(native.layout(actual).unwrap(), official.layout(expected).unwrap());
            }
        }
    }

    #[test]
    fn measured_leaf_matches_official_constraints() {
        fn measured(inputs: LayoutInput, style: &Style) -> LayoutOutput {
            taffy::compute_leaf_layout(inputs, style, |_, _| 0., |known, available| {
                let width = known.width.unwrap_or_else(|| match available.width {
                    AvailableSpace::Definite(width) => width.min(91.),
                    AvailableSpace::MinContent => 13.,
                    AvailableSpace::MaxContent => 91.,
                });
                Size { width, height: known.height.unwrap_or(23.) }
            })
        }
        let mut native = NativeLayoutTree::new();
        let mut official = TaffyTree::<()>::new();
        official.disable_rounding();
        let leaf = native.new_leaf(Style::default()).unwrap();
        let expected = official.new_leaf(Style::default()).unwrap();
        for available in [
            Size::MIN_CONTENT,
            Size::MAX_CONTENT,
            Size { width: AvailableSpace::Definite(42.5), height: AvailableSpace::Definite(80.) },
        ] {
            native.compute(leaf, available, |inputs, _, style| measured(inputs, style), None).unwrap();
            official.compute_layout_with_measure(expected, available, |inputs, _, _, style| {
                measured(inputs, style)
            }).unwrap();
            assert_eq!(native.layout(leaf).unwrap(), official.layout(expected).unwrap());
        }
    }

    #[test]
    fn native_write_records_only_cached_geometry_changes() {
        let mut tree = NativeLayoutTree::new();
        let leaf = tree.new_leaf(sized(Display::Flex, 20., 30.)).unwrap();
        tree.compute_layout(leaf, Size::MAX_CONTENT).unwrap();
        let id = LayoutId::from(leaf);
        let origins = LayoutIdMap::default();
        let mut bounds = LayoutIdMap::default();
        bounds.insert(id, Bounds::<Pixels>::default());
        let mut mutations = Vec::new();
        tree.set_style(leaf, sized(Display::Flex, 25., 30.)).unwrap();
        for changed in [true, false] {
            mutations.clear();
            tree.compute(
                leaf,
                Size::MAX_CONTENT,
                |inputs, _, style| taffy::compute_leaf_layout(inputs, style, |_, _| 0., |_, _| Size::ZERO),
                Some(BoundsWrites { origins: &origins, bounds: &bounds, mutations: &mut mutations }),
            ).unwrap();
            assert_eq!(mutations.len(), if changed { 1 } else { 0 });
            if changed {
                assert!(mutations[0].id == id);
                assert!(!mutations[0].moved);
            }
        }
    }

    #[test]
    fn dirty_ancestors_and_generation_reuse() {
        let mut tree = NativeLayoutTree::new();
        let a = tree.new_leaf(Style::default()).unwrap();
        let b = tree.new_with_children(Style::default(), &[a]).unwrap();
        let root = tree.new_with_children(Style::default(), &[b]).unwrap();
        tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
        assert!(!tree.dirty(root).unwrap());
        tree.set_style(a, sized(Display::Flex, 9., 11.)).unwrap();
        assert!(tree.dirty(a).unwrap());
        assert!(tree.dirty(b).unwrap());
        assert!(tree.dirty(root).unwrap());
        tree.remove(a).unwrap();
        assert!(tree.layout(a).is_err());
        assert_eq!(tree.child_count(b), 0);
        let next = tree.new_leaf(Style::default()).unwrap();
        assert_ne!(a, next);
    }
}
