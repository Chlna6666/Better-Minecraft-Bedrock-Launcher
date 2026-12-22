//! GPUI owns the layout graph and its generational identities. Taffy supplies
//! only the official layout algorithms and the per-node cache implementation.
//! No TaffyTree, shadow graph, callback registration or rounded layout copy
//! participates in production layout. GPUI snaps absolute bounds itself.
use crate::{Bounds, LayoutId, Pixels};
use collections::FxHashSet;
use slotmap::{DefaultKey, SlotMap};
use smallvec::SmallVec;
use std::num::NonZeroU64;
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

// Stable generational identity and compact topology. Large calculation
// payloads occupy dense columns, not sparse generational slots.
struct NativeLayoutNode {
    dense: usize,
    // Native IDs from live generational slots are nonzero. Store that same
    // identity directly instead of repacking the key on every ancestor read.
    parent: Option<NonZeroU64>,
    robbed: bool,
    style_stale: bool,
    children: SmallVec<[NodeId; 1]>,
}

struct ColdLayout {
    hoisted: Vec<NodeId>,
    detailed: DetailedLayoutInfo,
}

impl Default for ColdLayout {
    fn default() -> Self {
        Self { hoisted: Vec::new(), detailed: DetailedLayoutInfo::None }
    }
}

#[derive(Default)]
pub(super) struct NativeLayoutTree {
    nodes: SlotMap<DefaultKey, NativeLayoutNode>,
    // The reverse identity column repairs only the relocated slot on removal.
    // All columns share a dense index and contain exactly the live payloads.
    identities: Vec<NodeId>,
    styles: Vec<Style>,
    layouts: Vec<Layout>,
    caches: Vec<Cache>,
    cold: Vec<Option<Box<ColdLayout>>>,
}

#[inline]
fn key(id: NodeId) -> DefaultKey {
    id.into()
}

impl NativeLayoutTree {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn new_leaf(&mut self, style: Style) -> Result<NodeId> {
        let dense = self.identities.len();
        let id = NodeId::from(self.nodes.insert(NativeLayoutNode {
            dense,
            parent: None,
            robbed: false,
            style_stale: false,
            children: SmallVec::new(),
        }));
        self.identities.push(id);
        self.styles.push(style);
        self.layouts.push(Layout::new());
        self.caches.push(Cache::new());
        self.cold.push(None);
        Ok(id)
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

    #[inline]
    fn dense(&self, id: NodeId) -> usize {
        self.nodes[key(id)].dense
    }

    pub(super) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(key(id)).and_then(|node| node.parent.map(|id| NodeId::from(id.get())))
    }

    pub(super) fn is_robbed(&self, id: NodeId) -> bool {
        self.nodes.get(key(id)).is_some_and(|node| node.robbed)
    }

    pub(super) fn has_stale_style(&self, id: NodeId) -> bool {
        self.nodes.get(key(id)).is_some_and(|node| node.style_stale)
    }

    pub(super) fn requires_request(&self, id: NodeId) -> bool {
        self.nodes.get(key(id)).is_none_or(|node| node.robbed || node.style_stale)
    }

    // A full request owns the node, so it consumes the old admission markers
    // and checks the current ordered edges in the same generational lookup.
    pub(super) fn begin_request(&mut self, id: NodeId, children: &[NodeId]) -> Result<(bool, bool)> {
        let node = self.node_mut(id)?;
        let stale = node.style_stale;
        if stale || node.robbed {
            node.style_stale = false;
            node.robbed = false;
        }
        Ok((stale, node.children.as_slice() == children))
    }

    // A percentage-passthrough parent may rewrite a child's actual
    // style without replacing the child's original style declaration.
    pub(super) fn set_style_from_parent(&mut self, id: NodeId, style: Style) -> Result<()> {
        let node = self.node_mut(id)?;
        node.style_stale = true;
        let dense = node.dense;
        self.styles[dense] = style;
        self.mark_dirty(id)
    }

    pub(super) fn remove(&mut self, id: NodeId) -> Result<NodeId> {
        let node = self.nodes.remove(key(id)).ok_or(TaffyError::InvalidInputNode(id))?;
        if let Some(parent) = node.parent.map(|id| NodeId::from(id.get())) {
            let previous = self.node_mut(parent)?;
            previous.children.retain(|child| *child != id);
            previous.robbed = true;
            self.mark_dirty(parent)?;
        }
        for child in node.children {
            self.node_mut(child)?.parent = None;
        }
        let dense = node.dense;
        let _ = self.identities.swap_remove(dense);
        let _ = self.styles.swap_remove(dense);
        let _ = self.layouts.swap_remove(dense);
        let _ = self.caches.swap_remove(dense);
        let _ = self.cold.swap_remove(dense);
        if let Some(&moved) = self.identities.get(dense) {
            self.nodes[key(moved)].dense = dense;
        }
        Ok(id)
    }

    /// A detached column owns paint order until the next ordinary layout
    /// rebuilds the child list. Remove a retired slot without shifting its tail.
    pub(super) fn detach_unordered(&mut self, id: NodeId, parent: NodeId) {
        let index = self.layouts[self.dense(id)].order as usize;
        let previous = &mut self.nodes[key(parent)];
        previous.robbed = true;
        let siblings = &mut previous.children;
        if siblings.get(index) != Some(&id) { return; } // remove() will locate it.
        siblings.swap_remove(index);
        if let Some(&moved) = siblings.get(index) {
            self.layouts[self.nodes[key(moved)].dense].order = index as u32;
        }
        self.nodes[key(id)].parent = None;
        self.mark_dirty(parent).expect("live column");
    }

    pub(super) fn remove_child(&mut self, parent: NodeId, child: NodeId) -> Result<NodeId> {
        let node = self.node_mut(parent)?;
        let index = node.children.iter().position(|id| *id == child)
            .ok_or(TaffyError::InvalidChildNode(child))?;
        node.children.remove(index);
        node.robbed = true;
        self.node_mut(child)?.parent = None;
        self.mark_dirty(parent)?;
        Ok(child)
    }

    pub(super) fn set_children(&mut self, parent: NodeId, children: &[NodeId]) -> Result<()> {
        // Acyclic, unique children are guaranteed by the GPUI request path.
        // Preserve common ends and never detach retained children on reorder.
        let old = self.node(parent)?.children.as_slice();
        let prefix = old.iter().zip(children).take_while(|(a, b)| a == b).count();
        if prefix == old.len() && prefix == children.len() {
            return Ok(());
        }
        let suffix = old[prefix..].iter().rev().zip(children[prefix..].iter().rev())
            .take_while(|(a, b)| a == b).count();
        let old_end = old.len() - suffix;
        let new_end = children.len() - suffix;
        let entering = &children[prefix..new_end];
        for &child in entering {
            self.node(child)?;
        }

        // Only large replaced middles need a temporary membership index.
        // Small edits, append, truncate and single swaps allocate nothing here.
        let mut old = std::mem::take(&mut self.node_mut(parent)?.children);
        let leaving = &old[prefix..old_end];
        let membership = if leaving.len().saturating_mul(entering.len()) > 256 {
            Some(entering.iter().copied().collect::<FxHashSet<_>>())
        } else {
            None
        };
        for &child in leaving {
            let retained = membership.as_ref().map_or_else(
                || entering.contains(&child),
                |set| set.contains(&child),
            );
            if !retained {
                self.node_mut(child)?.parent = None;
            }
        }
        for &child in entering {
            match self.parent(child) {
                Some(previous) if previous == parent => continue,
                Some(previous) => { self.remove_child(previous, child)?; }
                None => {}
            }
            self.node_mut(child)?.parent = Some(
                NonZeroU64::new(parent.into()).expect("live parent slot is nonzero"),
            );
        }

        // Rewrite only the changed middle; relocate a stable suffix once if
        // its index actually shifts. Keep the existing child allocation.
        if children.len() > old.len() {
            old.resize(children.len(), parent);
        }
        if suffix != 0 && old_end != new_end {
            old.copy_within(old_end..old_end + suffix, new_end);
        }
        old[prefix..new_end].copy_from_slice(entering);
        old.truncate(children.len());
        self.node_mut(parent)?.children = old;
        self.mark_dirty(parent)
    }

    pub(super) fn style(&self, id: NodeId) -> Result<&Style> {
        Ok(&self.styles[self.node(id)?.dense])
    }

    pub(super) fn set_style(&mut self, id: NodeId, style: Style) -> Result<()> {
        let dense = self.node(id)?.dense;
        self.styles[dense] = style;
        self.mark_dirty(id)
    }

    pub(super) fn layout(&self, id: NodeId) -> Result<&Layout> {
        Ok(&self.layouts[self.node(id)?.dense])
    }

    // Independent subtree layout may replace the root's parent-assigned
    // location and order. Retain the new box size and measurement results.
    pub(super) fn restore_placement(&mut self, id: NodeId, placement: &Layout) {
        let dense = self.dense(id);
        let layout = &mut self.layouts[dense];
        layout.location = placement.location;
        layout.order = placement.order;
    }

    pub(super) fn dirty(&self, id: NodeId) -> Result<bool> {
        Ok(self.caches[self.node(id)?.dense].is_empty())
    }

    pub(super) fn mark_dirty(&mut self, mut id: NodeId) -> Result<()> {
        // Preserve the official tree's cache invalidation contract. An already
        // dirty node has already propagated invalidation to its ancestors.
        loop {
            let node = self.node(id)?;
            let (dense, parent) = (node.dense, node.parent);
            if matches!(self.caches[dense].clear(), ClearState::AlreadyEmpty) {
                break;
            }
            let Some(parent) = parent else { break; };
            id = parent.get().into();
        }
        Ok(())
    }

    // Only explicit memory pressure shrinks the dense columns. Stable node
    // identities and all topology links remain valid after reallocations.
    pub(super) fn trim_payload_capacity(&mut self, floor: usize) {
        let target = floor.max(self.identities.len());
        self.identities.shrink_to(target);
        self.styles.shrink_to(target);
        self.layouts.shrink_to(target);
        self.caches.shrink_to(target);
        self.cold.shrink_to(target);
    }

    pub(super) fn total_node_count(&self) -> usize {
        self.nodes.len()
    }

    pub(super) fn children(&self, id: NodeId) -> Result<&[NodeId]> {
        Ok(self.node(id)?.children.as_slice())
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
    #[inline]
    fn dispatch(&mut self, id: NodeId, input: LayoutInput, block: Option<&mut BlockContext<'_>>) -> LayoutOutput {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let node = &tree.tree.nodes[key(id)];
            let dense = node.dense;
            let mut output = match (tree.tree.styles[dense].display, !node.children.is_empty()) {
                (Display::None, _) => compute_hidden_layout(tree, id),
                (Display::Block, true) => compute_block_layout(tree, id, input, block),
                (Display::FlowRoot, true) => compute_block_layout(tree, id, input, None),
                (Display::Flex, true) => compute_flexbox_layout(tree, id, input),
                (Display::Grid, true) => compute_grid_layout(tree, id, input),
                (_, false) => (tree.measure)(input, id, &tree.tree.styles[dense]),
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
        &self.tree.styles[self.tree.dense(id)]
    }

    #[inline]
    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        let dense = self.tree.dense(id);
        let previous = &mut self.tree.layouts[dense];
        if let Some(writes) = &mut self.writes {
            let moved = previous.location != layout.location;
            let id = LayoutId::from(id);
            if (moved && writes.origins.get(&id).is_some())
                || (previous.size != layout.size && writes.bounds.get(&id).is_some())
            {
                writes.mutations.push(BoundsMutation { id, moved });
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
    fn cache_get(&self, id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        let dense = self.tree.dense(id);
        self.tree.caches[dense].get(input)
    }

    #[inline]
    fn cache_store(&mut self, id: NodeId, input: &LayoutInput, output: LayoutOutput) {
        let dense = self.tree.dense(id);
        self.tree.caches[dense].store(input, output);
    }

    #[inline]
    fn cache_clear(&mut self, id: NodeId) {
        let dense = self.tree.dense(id);
        self.tree.caches[dense].clear();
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
        let dense = self.tree.dense(id);
        if let Some(cold) = &mut self.tree.cold[dense] {
            cold.hoisted.clear();
        }
    }

    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        if !hoisted.is_empty() {
            let dense = self.tree.dense(id);
            self.tree.cold[dense].get_or_insert_with(Default::default).hoisted.extend_from_slice(hoisted);
        }
    }

    fn get_detailed_layout_info(&self, id: NodeId) -> &DetailedLayoutInfo {
        self.tree.cold[self.tree.dense(id)].as_deref()
            .map_or(&DetailedLayoutInfo::None, |cold| &cold.detailed)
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
        let dense = self.tree.dense(id);
        self.tree.cold[dense].get_or_insert_with(Default::default).detailed = DetailedLayoutInfo::Grid(Box::new(detail));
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
    fn request_consumes_actual_node_markers_and_checks_child_order_once() {
        let mut tree = NativeLayoutTree::new();
        let left = tree.new_leaf(Style::default()).unwrap();
        let right = tree.new_leaf(Style::default()).unwrap();
        let parent = tree.new_with_children(Style::default(), &[left, right]).unwrap();
        let _other = tree.new_with_children(Style::default(), &[left]).unwrap();
        tree.set_style_from_parent(parent, Style {
            size: Size { width: taffy::Dimension::percent(1.), height: taffy::Dimension::auto() },
            ..Style::default()
        }).unwrap();

        assert!(tree.is_robbed(parent));
        assert!(tree.has_stale_style(parent));
        assert_eq!(tree.begin_request(parent, &[left, right]).unwrap(), (true, false));
        assert!(!tree.requires_request(parent));
        assert_eq!(tree.begin_request(parent, &[right]).unwrap(), (false, true));

        tree.set_style_from_parent(parent, Style::default()).unwrap();
        tree.remove(parent).unwrap();
        let new = tree.new_leaf(Style::default()).unwrap();
        assert_ne!(new, parent);
        assert!(tree.begin_request(parent, &[]).is_err());
        assert_eq!(tree.begin_request(new, &[]).unwrap(), (false, true));
    }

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
    fn dense_retirement_preserves_live_payloads_and_identity() {
        let mut tree = NativeLayoutTree::new();
        let retired = tree.new_leaf(sized(Display::Flex, 1., 2.)).unwrap();
        let child = tree.new_leaf(sized(Display::Flex, 19., 27.)).unwrap();
        let root = tree.new_with_children(Style::default(), &[child]).unwrap();
        tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
        let root_layout = *tree.layout(root).unwrap();
        let child_layout = *tree.layout(child).unwrap();
        tree.remove(retired).unwrap();
        assert!(tree.layout(retired).is_err());
        assert_eq!(tree.dense(root), 0);
        assert_eq!(tree.layout(root).unwrap(), &root_layout);
        assert_eq!(tree.layout(child).unwrap(), &child_layout);
        assert!(!tree.dirty(root).unwrap());
        assert_eq!(tree.parent(child), Some(root));
        assert_eq!(tree.children(root).unwrap(), &[child]);
        let new = tree.new_leaf(Style::default()).unwrap();
        assert_ne!(new, retired);
        assert_eq!(tree.identities.len(), tree.total_node_count());
        assert_eq!(tree.styles.len(), tree.identities.len());
        assert_eq!(tree.layouts.len(), tree.identities.len());
        assert_eq!(tree.caches.len(), tree.identities.len());
        assert_eq!(tree.cold.len(), tree.identities.len());
    }

    #[test]
    fn sparse_children_edits_keep_retained_links_and_cache() {
        let mut tree = NativeLayoutTree::new();
        let children: Vec<_> = (0..40).map(|_| tree.new_leaf(Style::default()).unwrap()).collect();
        let root = tree.new_with_children(Style::default(), &children).unwrap();
        tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
        tree.set_children(root, &children).unwrap();
        assert!(!tree.dirty(root).unwrap());
        let extra = tree.new_leaf(Style::default()).unwrap();
        let mut next = children.clone();
        next.insert(3, extra);
        tree.set_children(root, &next).unwrap();
        assert_eq!(tree.children(root).unwrap(), next.as_slice());
        assert_eq!(tree.parent(extra), Some(root));
        next.remove(3);
        next.reverse();
        tree.set_children(root, &next).unwrap();
        assert_eq!(tree.children(root).unwrap(), next.as_slice());
        assert_eq!(tree.parent(extra), None);
        for child in children {
            assert_eq!(tree.parent(child), Some(root));
        }
        let other = tree.new_leaf(Style::default()).unwrap();
        tree.set_children(other, &[next[0]]).unwrap();
        assert_eq!(tree.parent(next[0]), Some(other));
        assert_eq!(tree.children(root).unwrap(), &next[1..]);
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

    #[test]
    fn child_parent_cache_known_cross_min_height_matches_full_layout() {
        // Isolate the upstream Flex size-only versus full-layout discrepancy
        // through the same NativeLayoutPass used in GPUI, with no cached root.
        let mut tree = NativeLayoutTree::new();
        let child = tree.new_leaf(sized(Display::Flex, 11., 9.)).unwrap();
        let parent = tree.new_leaf(Style {
            display: Display::Flex,
            min_size: Size { width: LengthPercentageAuto::auto(), height: LengthPercentageAuto::length(30.) },
            ..Style::default()
        }).unwrap();
        tree.set_children(parent, &[child]).unwrap();
        let mut pass = NativeLayoutPass {
            tree: &mut tree,
            measure: |_: LayoutInput, _: NodeId, _: &Style| LayoutOutput::from_outer_size(Size::ZERO),
            writes: None,
        };
        let inputs = LayoutInput {
            known_dimensions: Size { width: Some(100.), height: Some(20.) },
            axis: taffy::RequestedAxis::Both,
            run_mode: RunMode::PerformLayout,
            ..LayoutInput::HIDDEN
        };
        let full = compute_flexbox_layout(&mut pass, parent, inputs).size;
        let measure = compute_flexbox_layout(&mut pass, parent, LayoutInput {
            run_mode: RunMode::ComputeSize,
            ..inputs
        }).size;
        assert_eq!(full, Size { width: 100., height: 30. });
        assert_eq!(measure, full, "a size-only child measurement must enforce the same min-height");
    }
}
