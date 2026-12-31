use crate::{
    App, Bounds, GpuiMemoryTrimLevel, Length, Pixels,
    Size, Style, Window, point, relative, size,
};
use collections::{FxHashMap, FxHashSet, FxHasher};
use std::{
    hash::{Hash, Hasher},
    ops::Range,
    time::{Duration, Instant},
};
use slotmap::{DefaultKey, KeyData, SecondaryMap};
use taffy::TraversePartialTree as _;

use super::{
    ClaimBlockMap, LayoutClaimBlocks, SpanRelocations,
    convert::ToTaffy,
    fingerprint::{
        hash_absolute_length, hash_display, hash_edges_absolute_length, hash_edges_definite_length,
        hash_edges_length, hash_flex_direction, hash_flex_wrap, hash_grid_location, hash_length,
        hash_optional_align_content, hash_optional_align_items, hash_overflow_point, hash_position,
        hash_size_definite_length, hash_size_length,
    },
    metrics::{AvailableSpace, AvailableSpaceKey, LayoutId},
    layout_bounds::LayoutIdMap,
    native_tree::{BoundsMutation, BoundsWrites, NativeLayoutTree},
};

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

/// Visit removed siblings in their original order, without allocating an index
/// for small local changes. Check all retained ranges even if a malformed
/// input repeated a child (native layout itself expects unique children).
fn for_each_removed_child(
    old: &[taffy::NodeId],
    children: &[taffy::NodeId],
    mut visit: impl FnMut(taffy::NodeId),
) {
    if children.len() <= 32 {
        for &child in old {
            if !children.contains(&child) {
                visit(child);
            }
        }
        return;
    }
    let prefix = old.iter().zip(children).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(children[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let leaving = &old[prefix..old.len() - suffix];
    if leaving.is_empty() {
        return;
    }
    let new_end = children.len() - suffix;
    let entering = &children[prefix..new_end];
    let membership = (leaving.len() > 8)
        .then(|| children.iter().copied().collect::<FxHashSet<_>>());
    for &child in leaving {
        let retained = membership.as_ref().map_or_else(
            || {
                entering.contains(&child)
                    || children[..prefix].contains(&child)
                    || children[new_end..].contains(&child)
            },
            |set| set.contains(&child),
        );
        if !retained {
            visit(child);
        }
    }
}

type MeasureFn =
    dyn FnMut(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>;
pub(super) type NodeMeasureFn = StackSafe<Box<MeasureFn>>;

// The common text leaf always requests the default layout style. Its
// native style and fingerprint depend only on rem size and device scale.
struct DefaultMeasuredStyle {
    rem_size: Pixels,
    scale_bits: u32,
    native: taffy::Style,
    fingerprint: u64,
}

/// Native measurement identity. Text already computed its geometry and paint
/// keys; do not hash them again or conflate a fresh mutable text state with an
/// adopted state. The previous closure owns the state behind the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SizeMeasurement {
    Intrinsic(Size<Pixels>),
    List(Size<Pixels>),
}

impl SizeMeasurement {
    fn measure(self, known: Size<Option<Pixels>>, available: Size<AvailableSpace>) -> Size<Pixels> {
        match self {
            Self::Intrinsic(size) => size,
            Self::List(content) => size(
                known.width.unwrap_or(match available.width {
                    AvailableSpace::Definite(width) => width,
                    _ => content.width,
                }),
                match available.height {
                    AvailableSpace::Definite(height) => content.height.min(height),
                    _ => content.height,
                },
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MeasurementKey {
    Size(SizeMeasurement),
    Text {
        state: usize,
        geometry: u64,
        paint: u64,
        geometry_only: bool,
    },
}

impl MeasurementKey {
    pub(crate) fn compatible(self, previous: Self) -> bool {
        match (self, previous) {
            (
                Self::Text { state, geometry, paint, geometry_only },
                Self::Text { state: old_state, geometry: old_geometry, paint: old_paint, geometry_only: old_geometry_only },
            ) => state == old_state && geometry == old_geometry
                && (paint == old_paint || (geometry_only && old_geometry_only)),
            _ => self == previous,
        }
    }

    fn adopts(self, previous: Self) -> bool {
        matches!(self, Self::Size(_) | Self::Text { geometry_only: true, .. }) && self == previous
    }
}

pub(super) struct NodeContext {
    measure: Option<NodeMeasureFn>,
    // Plain text belongs to its native layout slot, not the frame state map.
    plain_text: Option<crate::TextLayout>,
    key: Option<MeasurementKey>,
    replayable: bool,
    measure_log: MeasureLog,
    replay_pending: bool,
}

impl NodeContext {
    fn measure(&mut self, known: Size<Option<Pixels>>, available: Size<AvailableSpace>, scale: f32, window: &mut Window, cx: &mut App) -> Size<Pixels> {
        if let Some(MeasurementKey::Size(input)) = self.key {
            return input.measure(known, available).map(|axis| Pixels((axis.0.max(0.0) * scale).ceil() / scale));
        }
        (self.measure.as_mut().expect("dynamic measurement callback"))(known, available, window, cx)
    }
}

// Keep the new callback on the stack until native adoption has failed.
struct MeasureRequest<F> {
    key: Option<MeasurementKey>,
    replayable: bool,
    state_ready: bool,
    build: F,
}

impl<F: FnOnce() -> Option<NodeMeasureFn>> MeasureRequest<F> {
    fn into_context(self) -> NodeContext {
        NodeContext {
            measure: (self.build)(),
            plain_text: None,
            key: self.key,
            replayable: self.replayable,
            measure_log: MeasureLog::Empty,
            replay_pending: false,
        }
    }
}

fn boxed_measure(
    measure: impl FnMut(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels> + 'static,
) -> NodeMeasureFn {
    let measure = Box::new(measure) as Box<MeasureFn>;
    #[cfg(feature = "stacker")]
    let measure = StackSafe::new(measure);
    measure
}

// Adapted from longbridge/gpui-fast fast/layout.rs (Apache-2.0).
// Copyright 2022-2025 Zed Industries, Inc.; Copyright 2026 Longbridge.
// Keep one entry inline; allocate only when Taffy actually asks for more
// constraints. A conflicting result or overflow cannot vouch for its cache.
type MeasureEntry = (Size<Option<Pixels>>, Size<AvailableSpace>, Size<Pixels>);
const MEASURE_LOG_CAPACITY: usize = 16;

#[derive(Default)]
enum MeasureLog {
    #[default]
    Empty,
    Single(MeasureEntry),
    Multiple(Vec<MeasureEntry>),
    Invalid,
}

impl MeasureLog {
    fn entries(&self) -> &[MeasureEntry] {
        match self {
            Self::Single(entry) => std::slice::from_ref(entry),
            Self::Multiple(entries) => entries,
            _ => &[],
        }
    }

    fn record(&mut self, known: Size<Option<Pixels>>, available: Size<AvailableSpace>, measured: Size<Pixels>) {
        let entry = (known, available, measured);
        match self {
            Self::Empty => *self = Self::Single(entry),
            Self::Single(old) => {
                if old.0 == known && old.1 == available {
                    if old.2 != measured {
                        *self = Self::Invalid;
                    }
                } else {
                    *self = Self::Multiple(vec![*old, entry]);
                }
            }
            Self::Multiple(entries) => {
                if let Some(index) = entries.iter().position(|old| old.0 == known && old.1 == available) {
                    if entries[index].2 != measured {
                        *self = Self::Invalid;
                        return;
                    }
                    entries.remove(index);
                } else if entries.len() == MEASURE_LOG_CAPACITY {
                    *self = Self::Invalid;
                    return;
                }
                entries.push(entry);
            }
            Self::Invalid => {}
        }
    }
}

pub(super) const EXPECT_MESSAGE: &str =
    "we should avoid taffy layout errors by construction if possible";

// Adapt gpui-fast #169: bound offscreen native layout retention by both age
// and node count. Bound spare nodes relative to the current mounted
// working set as well, so small lists do not accumulate thousands of nodes.
const ROW_NODE_LINGER_FRAMES: usize = 240;
const ROW_NODE_LINGER_MAX: usize = 8192;
const ROW_NODE_LINGER_MIN: usize = 256;

/// A retained slot and its generational Taffy identity. Unlike a hash-only
/// key, a claim cannot silently bind to a replacement node after eviction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct LayoutClaim {
    key: u64,
    pub(crate) id: LayoutId,
}

/// A column borrows the original frame's claims. Rows added between full
/// traversals own just their current claims, never a growing history of edits.
pub(crate) enum PatchNodes {
    Committed(Range<usize>),
    Inserted(Box<[Option<LayoutClaim>]>),
}

/// GPUI Fast's held native layouts (fast/layout.rs, retained_layouts and
/// layouts_unchanged), with the claim and parent needed by the current
/// multi-slot retained layout representation.
pub(crate) type HeldLayout = (LayoutClaim, taffy::tree::Layout, Option<LayoutId>);

struct PersistentLayoutNode {
    id: LayoutId,
    measured: bool,
    claimed_in_frame: u64,
    lingers: bool,
    offscreen: bool,
    /// Fingerprint of the layout style this node currently holds.
    ///
    /// An unchanged style is the common case, and converting a style to Taffy's
    /// representation is not free. Keeping the fingerprint lets an unchanged request skip
    /// that conversion and the full-struct comparison entirely.
    style_fingerprint: Option<u64>,
}

// Keep the youngest complete age buckets. Dropping a whole tied bucket avoids
// sorting or depending on hash-map iteration order when the budget is exceeded.
fn row_linger_budget(mounted: usize) -> usize {
    mounted.clamp(ROW_NODE_LINGER_MIN, ROW_NODE_LINGER_MAX)
}

fn row_linger_limit(by_age: &[usize; ROW_NODE_LINGER_FRAMES], budget: usize) -> usize {
    let mut count = 0usize;
    for (age, nodes) in by_age.iter().enumerate().skip(1) {
        count = count.saturating_add(*nodes);
        if count > budget {
            return age;
        }
    }
    ROW_NODE_LINGER_FRAMES
}

/// Temporary detached-row transaction, allocated only while entering rows
/// are built. Existing native layout IDs are never copied into a second tree.
struct DetachedBoundary {
    retired: Vec<Range<usize>>,
    created: FxHashSet<LayoutId>,
    created_keys: Vec<u64>,
    // A colliding key is diverted to a temporary node; an external native
    // write requires full layout recovery rather than pretending to undo it.
    rejected: bool,
    touched_existing: bool,
}

pub struct TaffyLayoutEngine {
    pub(super) native_layout: NativeLayoutTree,
    // Zed GPUI #67223: measurement ownership uses the native generational node key.
    // Index directly by the layout node rather than Taffy's separate context key.
    contexts: SecondaryMap<DefaultKey, NodeContext>,
    persistent_nodes: FxHashMap<u64, PersistentLayoutNode>,
    anonymous_nodes: Vec<LayoutId>,
    persistent_layout_reuses: usize,
    request_frame: u64,
    claimed_this_frame: usize,
    claimed_key_log: Vec<Option<LayoutClaim>>,
    committed_claim_log: Vec<Option<LayoutClaim>>,
    detached_boundary: Option<DetachedBoundary>,
    // The committed claim log has stable coordinates between ordinary
    // draws. A successful append-only boundary preserves its proof.
    detached_claim_proof: Option<(u64, u64)>,
    claim_relocations: SpanRelocations,
    pending_replays: Vec<LayoutId>,
    layout_changes: u64,
    remeasures: u64,
    default_measured_style: Option<DefaultMeasuredStyle>,
    pub(super) absolute_layout_bounds: LayoutIdMap<Bounds<Pixels>>,
    unrounded_layout_origins: LayoutIdMap<(f32, f32)>,
    // Rounded logical bounds depend on the window's device scale.
    bounds_scale_bits: Option<u32>,
    pub(super) computed_layouts: FxHashSet<LayoutId>,
    // Taffy stores device-pixel geometry; equal logical constraints at a new
    // DPI must not reuse the previous physical layout.
    root_constraints: FxHashMap<LayoutId, (Size<AvailableSpaceKey>, u32)>,
    layout_bounds_scratch_space: Vec<LayoutId>,
    bounds_mutations: Vec<BoundsMutation>,
    pub(super) nodes_requested: usize,
    pub(super) measured_nodes_requested: usize,
    pub(super) roots_computed: usize,
    pub(super) bounds_cache_hits: usize,
    pub(super) bounds_cache_misses: usize,
    pub(super) layout_cache_hits: usize,
    pub(super) layout_cache_misses: usize,
    pub(super) layout_cache_reused_roots: usize,
    layout_time: Duration,
}

fn promote_percentage_axis(wrapper: &mut Length, child: taffy::style::Dimension) -> bool {
    if !matches!(wrapper, Length::Auto) {
        return false;
    }
    let taffy::style::ExpandedDimension::Percent(fraction) = child.expand() else {
        return false;
    };
    if !fraction.is_finite() || fraction < 0.0 {
        return false;
    }
    *wrapper = relative(fraction).into();
    true
}

// Adapted from Zed GPUI 79af38b26c7571fbbdf84b8dd1f19d4426e58df7 (Apache-2.0).
// Copyright 2022-2025 Zed Industries, Inc.
#[inline]
fn node_key(id: taffy::NodeId) -> DefaultKey {
    KeyData::from_ffi(id.into()).into()
}

impl TaffyLayoutEngine {
    const MIN_RETAINED_CAPACITY: usize = 32;

    #[cfg(test)]
    pub(super) fn has_measure_context(&self, id: LayoutId) -> bool {
        self.contexts.get(node_key(id.into())).is_some()
    }

    pub fn new() -> Self {
        // Taffy's rounded sizes use cumulative coordinates, while its rounded locations remain
        // parent-relative. GPUI needs both values from the same absolute coordinate system.
        let native_layout = NativeLayoutTree::new();
        TaffyLayoutEngine {
            native_layout,
            contexts: SecondaryMap::new(),
            persistent_nodes: FxHashMap::default(),
            anonymous_nodes: Vec::new(),
            persistent_layout_reuses: 0,
            request_frame: 1,
            claimed_this_frame: 0,
            claimed_key_log: Vec::new(),
            committed_claim_log: Vec::new(),
            detached_boundary: None,
            detached_claim_proof: None,
            claim_relocations: SpanRelocations::default(),
            pending_replays: Vec::new(),
            layout_changes: 0,
            remeasures: 0,
            default_measured_style: None,
            absolute_layout_bounds: LayoutIdMap::default(),
            unrounded_layout_origins: LayoutIdMap::default(),
            bounds_scale_bits: None,
            computed_layouts: FxHashSet::default(),
            root_constraints: FxHashMap::default(),
            layout_bounds_scratch_space: Vec::new(),
            bounds_mutations: Vec::new(),
            nodes_requested: 0,
            measured_nodes_requested: 0,
            roots_computed: 0,
            bounds_cache_hits: 0,
            bounds_cache_misses: 0,
            layout_cache_hits: 0,
            layout_cache_misses: 0,
            layout_cache_reused_roots: 0,
            layout_time: Duration::ZERO,
        }
    }

    /// Fast's native claim-based release: no query of the rendered element
    /// tree. Stable frames with all slots claimed do not sweep the map.
    fn release_unclaimed_nodes(&mut self) {
        if self.persistent_nodes.len() == self.claimed_this_frame {
            return;
        }
        let frame = self.request_frame;
        let mut by_age = [0usize; ROW_NODE_LINGER_FRAMES];
        for node in self.persistent_nodes.values() {
            let age = frame.wrapping_sub(node.claimed_in_frame);
            if node.lingers && age > 0 && age < ROW_NODE_LINGER_FRAMES as u64 {
                by_age[age as usize] += 1;
            }
        }
        let limit = row_linger_limit(&by_age, row_linger_budget(self.claimed_this_frame));
        let mut removed = Vec::new();
        let native_layout = &mut self.native_layout;
        let contexts = &mut self.contexts;
        self.persistent_nodes.retain(|_, node| {
            if node.claimed_in_frame == frame {
                return true;
            }
            let age = frame.wrapping_sub(node.claimed_in_frame);
            if !node.lingers || age >= limit as u64 {
                removed.push(node.id);
                return false;
            }
            // Offscreen row caches must not pin a frame-local measuring closure.
            // Intrinsic text keeps only its size, not an offscreen shaped-line state.
            if let Some(context) = contexts.get_mut(node_key(node.id.into())) {
                if matches!(context.key, Some(MeasurementKey::Size(_))) {
                    context.plain_text = None;
                }
            }
            if node.measured && contexts.get_mut(node_key(node.id.into()))
                .is_some_and(|context| context.key.is_none())
            {
                contexts.remove(node_key(node.id.into()));
                native_layout.mark_dirty(node.id.into()).expect(EXPECT_MESSAGE);
                node.measured = false;
            }
            node.offscreen = true;
            true
        });
        for id in removed {
            self.remove_native_node(id);
        }
        let target = Self::MIN_RETAINED_CAPACITY.max(self.persistent_nodes.len());
        if self.persistent_nodes.capacity() > target.saturating_mul(4) {
            self.persistent_nodes.shrink_to(target);
        }
    }

    fn remove_native_node(&mut self, id: LayoutId) {
        // Removing a parent can detach surviving children. Revoke the
        // old origin proof before Taffy changes their parent links.
        Self::invalidate_origin_subtree(
            &self.native_layout, &mut self.unrounded_layout_origins,
            &mut self.absolute_layout_bounds, &mut self.layout_bounds_scratch_space, id,
        );
        self.contexts.remove(node_key(id.into()));
        self.native_layout.remove(id.into()).expect(EXPECT_MESSAGE);
        self.root_constraints.remove(&id);
        self.layout_changes = self.layout_changes.wrapping_add(1);
    }

    /// An aborted candidate may have overwritten native styles, child edges
    /// and measurement closures. Do not publish that speculative state as
    /// committed. Discard native nodes (preserving Taffy's generational IDs)
    /// and let the next request rebuild them; the committed paint stays intact.
    pub(crate) fn abort_frame(&mut self) {
        self.detached_boundary = None;
        let ids: Vec<_> = self.persistent_nodes.drain().map(|(_, node)| node.id).collect();
        for id in ids {
            self.remove_native_node(id);
        }
        self.claimed_this_frame = 0;
        // An aborted candidate can have performed speculative native writes.
        self.absolute_layout_bounds.clear();
        self.unrounded_layout_origins.clear();
        self.bounds_scale_bits = None;
        self.clear();
        self.committed_claim_log.clear();
    }

    pub fn clear(&mut self) {
        debug_assert!(self.detached_boundary.is_none(), "unfinished detached boundary");
        self.detached_claim_proof = None;
        // Observe the frame that just finished before clearing it. This is the real active layout
        // working set and lets a large-to-small page transition return excess buckets without
        // disturbing stable large pages.
        let computed_layout_count = self.computed_layouts.len();
        let node_working_set = self.nodes_requested;

        if log::log_enabled!(log::Level::Trace) {
            log::trace!(
                target: "gpui::diagnostics",
                "GPUI persistent Taffy nodes: reused={} requested={} live={} claimed={} layout_changes={} remeasures={}",
                self.persistent_layout_reuses,
                self.nodes_requested,
                self.persistent_nodes.len(),
                self.claimed_this_frame,
                self.layout_changes,
                self.remeasures,
            );
        }
        self.persistent_layout_reuses = 0;
        std::mem::swap(&mut self.claimed_key_log, &mut self.committed_claim_log);
        self.claimed_key_log.clear();
        self.claim_relocations.clear();
        for id in self.pending_replays.drain(..) {
            if let Some(context) = self.contexts.get_mut(node_key(id.into())) {
                context.replay_pending = false;
                context.measure_log = MeasureLog::Empty;
                self.native_layout.mark_dirty(id.into()).expect(EXPECT_MESSAGE);
            }
        }
        let mut transient = std::mem::take(&mut self.anonymous_nodes);
        for id in transient.drain(..) {
            self.remove_native_node(id);
        }
        self.anonymous_nodes = transient;
        self.release_unclaimed_nodes();
        self.claimed_this_frame = 0;
        self.request_frame = self.request_frame.wrapping_add(1);
        // Native placement writes and topology edits revoke affected entries
        // when they happen. Surviving nodes keep their device-space origins
        // and logical bounds across the frame boundary.
        self.computed_layouts.clear();

        macro_rules! trim_to_working_set {
            ($collection:expr, $count:expr) => {{
                let collection = &mut $collection;
                let target = Self::MIN_RETAINED_CAPACITY.max($count);
                if collection.capacity() > target.saturating_mul(4) {
                    collection.shrink_to(target);
                }
            }};
        }
        self.absolute_layout_bounds.trim_empty(Self::MIN_RETAINED_CAPACITY);
        self.unrounded_layout_origins.trim_empty(Self::MIN_RETAINED_CAPACITY);
        trim_to_working_set!(self.computed_layouts, computed_layout_count);
        trim_to_working_set!(self.root_constraints, self.persistent_nodes.len());
        trim_to_working_set!(self.claimed_key_log, self.committed_claim_log.len());
        let claim_count = self.committed_claim_log.len();
        trim_to_working_set!(self.committed_claim_log, claim_count);
        trim_to_working_set!(self.layout_bounds_scratch_space, node_working_set);
        trim_to_working_set!(self.bounds_mutations, node_working_set);
        self.reset_frame_metrics();
    }

    fn reset_frame_metrics(&mut self) {
        self.nodes_requested = 0;
        self.measured_nodes_requested = 0;
        self.roots_computed = 0;
        self.bounds_cache_hits = 0;
        self.bounds_cache_misses = 0;
        self.layout_cache_hits = 0;
        self.layout_cache_misses = 0;
        self.layout_cache_reused_roots = 0;
        self.layout_time = Duration::ZERO;
    }

    pub(crate) fn trim_retained_capacity(&mut self, level: GpuiMemoryTrimLevel) {
        // Idle trimming cannot retire native slots while a boundary is open.
        if self.detached_boundary.is_some() { return; }
        if !matches!(level, GpuiMemoryTrimLevel::Light) { self.detached_claim_proof = None; }
        let floor = match level {
            GpuiMemoryTrimLevel::Light => Self::MIN_RETAINED_CAPACITY,
            GpuiMemoryTrimLevel::Moderate | GpuiMemoryTrimLevel::Aggressive => 0,
        };
        self.computed_layouts
            .shrink_to(floor.max(self.computed_layouts.len()));
        self.layout_bounds_scratch_space
            .shrink_to(floor.max(self.layout_bounds_scratch_space.len()));
        self.bounds_mutations.shrink_to(floor.max(self.bounds_mutations.len()));
        if matches!(level, GpuiMemoryTrimLevel::Aggressive) {
            self.anonymous_nodes.shrink_to_fit();
            self.claimed_key_log.shrink_to_fit();
            self.committed_claim_log.shrink_to_fit();
            self.pending_replays.shrink_to_fit();
        }
        if matches!(level, GpuiMemoryTrimLevel::Moderate | GpuiMemoryTrimLevel::Aggressive)
        {
            let native_layout = &mut self.native_layout;
            let contexts = &mut self.contexts;
            let root_constraints = &mut self.root_constraints;
            let layout_changes = &mut self.layout_changes;
            let origins = &mut self.unrounded_layout_origins;
            let bounds = &mut self.absolute_layout_bounds;
            let stack = &mut self.layout_bounds_scratch_space;
            self.persistent_nodes.retain(|_, node| {
                if node.offscreen {
                    // Memory pressure may detach a surviving child just like
                    // normal retirement. Invalidate before removing the node.
                    Self::invalidate_origin_subtree(native_layout, origins, bounds, stack, node.id);
                    contexts.remove(node_key(node.id.into()));
                    native_layout.remove(node.id.into()).expect(EXPECT_MESSAGE);
                    root_constraints.remove(&node.id);
                    *layout_changes = layout_changes.wrapping_add(1);
                    false
                } else {
                    true
                }
            });
        }
        self.native_layout.trim_payload_capacity(floor);
        // Retire dead high slots after offscreen node removal. Never move
        // a live entry to a different slot or scan these tables every frame.
        if matches!(level, GpuiMemoryTrimLevel::Light) {
            self.absolute_layout_bounds.trim_empty(floor);
            self.unrounded_layout_origins.trim_empty(floor);
        } else {
            self.absolute_layout_bounds.trim_dead_tail(floor);
            self.unrounded_layout_origins.trim_dead_tail(floor);
        }
        self.root_constraints
            .shrink_to(floor.max(self.root_constraints.len()));
        self.persistent_nodes
            .shrink_to(floor.max(self.persistent_nodes.len()));
    }

    // Nested recording and all-or-nothing claim transaction adapted from
    // longbridge/gpui-fast 1100a214532bdeac0282acd1c5c6d2062d8ab1a7, fast/layout.rs.
    // Copyright 2022 - 2025 Zed Industries, Inc. Copyright 2026 Longbridge.
    // SPDX-License-Identifier: Apache-2.0
    /// Every native claim is recorded once. Nested views retain ranges, not arrays.
    pub(crate) fn claim_log_len(&self) -> usize {
        self.claimed_key_log.len()
    }

    /// Start from an idle native engine. Existing claim offsets stay stable:
    /// retired intervals will become tombstones and fresh claims are appended
    /// only on commit. Return the offset for new row claim blocks.
    #[allow(dead_code)]
    pub(crate) fn begin_detached_boundary(
        &mut self, retired: &[(LayoutId, LayoutClaimBlocks)],
    ) -> Option<usize> {
        if self.detached_boundary.is_some() || !self.claimed_key_log.is_empty()
            || self.claimed_this_frame != 0 || !self.anonymous_nodes.is_empty()
            || !self.pending_replays.is_empty()
            || !self.bounds_mutations.is_empty()
            // Bound tombstone accumulation; normal full traversal compacts it.
            || self.committed_claim_log.len() > self.persistent_nodes.len().max(32).saturating_mul(2)
        {
            return None;
        }
        // Validate the committed domain once per ordinary frame or
        // external native mutation, not once per scroll boundary.
        let proof = (self.request_frame, self.layout_changes);
        if self.detached_claim_proof != Some(proof) {
            if !self.claims_valid(&self.committed_claim_log) { return None; }
            self.detached_claim_proof = Some(proof);
        }
        let mut ranges = Vec::with_capacity(retired.len());
        for (root, blocks) in retired {
            if !blocks.request_blocks().is_empty() || blocks.prepaint_blocks().len() != 1 {
                return None;
            }
            let range = blocks.prepaint_blocks()[0].clone();
            let claims = self.committed_claim_log.get(range.clone())?;
            if claims.is_empty() || !self.claims_valid(claims) { return None; }
            let mut roots = 0usize;
            let mut edges = 0usize;
            for claim in claims {
                let claim = claim.as_ref()?;
                let node = self.persistent_nodes.get(&claim.key)?;
                if !node.lingers || self.native_layout.has_stale_style(claim.id.into()) { return None; }
                if claim.id == *root {
                    if self.layout_parent(*root).is_some() { return None; }
                    roots += 1;
                } else if !self.layout_reaches(*root, claim.id) {
                    return None;
                }
                edges = edges.checked_add(self.native_layout.child_count(claim.id.into()))?;
            }
            if roots != 1 || edges != claims.len() - 1 { return None; }
            ranges.push(range);
        }
        ranges.sort_unstable_by_key(|range| range.start);
        if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) { return None; }
        let offset = self.committed_claim_log.len();
        self.detached_boundary = Some(DetachedBoundary {
            retired: ranges, created: FxHashSet::default(), created_keys: Vec::new(),
            rejected: false, touched_existing: false,
        });
        Some(offset)
    }

    /// Detect writes to pre-existing native state before executing them.
    /// The ordinary path is one predictable None check.
    fn observe_boundary_write(&mut self, id: LayoutId) {
        if let Some(boundary) = self.detached_boundary.as_mut() {
            if !boundary.created.contains(&id) {
                boundary.rejected = true;
                boundary.touched_existing = true;
            }
        } else {
            // Non-boundary native writes revoke cached admission even
            // if they only change bounds and not layout_changes.
            self.detached_claim_proof = None;
        }
    }

    /// Cancel an append-only candidate without destroying committed nodes.
    /// False means full native recovery was necessary; the caller must
    /// invalidate retained layout admission and rebuild before publication.
    #[allow(dead_code)]
    pub(crate) fn cancel_detached_boundary(&mut self) -> bool {
        let Some(boundary) = self.detached_boundary.take() else { return false; };
        self.detached_claim_proof = None;
        if boundary.touched_existing {
            self.abort_frame();
            return false;
        }
        for key in boundary.created_keys {
            self.persistent_nodes.remove(&key);
        }
        for id in boundary.created {
            self.computed_layouts.remove(&id);
            self.remove_native_node(id);
        }
        self.anonymous_nodes.clear();
        self.claimed_key_log.clear();
        self.claimed_this_frame = 0;
        self.pending_replays.clear();
        self.claim_relocations.clear();
        self.bounds_mutations.clear();
        true
    }

    /// Borrow the complete native boundary domain for a single-list
    /// transaction. Both coordinates remain stable until final adoption.
    #[cfg(test)]
    pub(crate) fn detached_boundary_claim_domain(&self) -> Option<(&[Range<usize>], Range<usize>)> {
        let boundary = self.detached_boundary.as_ref()?;
        (!boundary.rejected).then_some((boundary.retired.as_slice(), 0..self.claimed_key_log.len()))
    }

    /// Project an enclosing View's layout ownership into stable committed
    /// coordinates. The caller certifies exactly the retired and entered
    /// domains it encloses; independent lists need not share a View path.
    #[allow(dead_code)]
    pub(crate) fn detached_boundary_ancestor_claims(
        &self,
        old: &LayoutClaimBlocks,
        retired: &[Range<usize>],
        entered: &[Range<usize>],
    ) -> Option<LayoutClaimBlocks> {
        let boundary = self.detached_boundary.as_ref()?;
        let old_len = self.committed_claim_log.len();
        if boundary.rejected || old.iter().any(|span| span.start > span.end || span.end > old_len)
            || entered.iter().any(|span| span.start > span.end || span.end > self.claimed_key_log.len())
            || entered.windows(2).any(|pair| pair[0].end > pair[1].start)
        {
            return None;
        }

        // The native retirement table is already sorted and disjoint.
        // Reject any selected range which is not an exact native edit.
        let all = boundary.retired.as_slice();
        let complete = std::ptr::eq(retired, all);
        if !complete && retired.iter().any(|span| {
            all.binary_search_by_key(&span.start, |range| range.start)
                .ok().is_none_or(|index| &all[index] != span)
        }) {
            return None;
        }
        // Retired lazy rows cannot overlap request-phase ownership.
        let overlaps = |block: &Range<usize>| {
            let start = all.partition_point(|span| span.end <= block.start);
            let end = all.partition_point(|span| span.start < block.end);
            &all[start..end.max(start)]
        };
        if old.request_blocks().iter().any(|block| !overlaps(block).is_empty()) {
            return None;
        }
        // An ancestor may not silently retain a retired range just
        // because its caller omitted that domain from the certificate.
        if !complete && old.prepaint_blocks().iter().any(|block| {
            overlaps(block).iter().any(|span| {
                retired.binary_search_by_key(&span.start, |range| range.start).is_err()
            })
        }) {
            return None;
        }
        let mut kept = smallvec::SmallVec::<[Range<usize>; 5]>::new();
        Self::subtract_claim_blocks(old.prepaint_blocks(), retired, &mut kept)?;
        let mut result = LayoutClaimBlocks::default();
        for span in old.request_blocks() { result.push_request(span.clone()); }
        for span in kept { result.push_prepaint(span); }
        for span in entered {
            result.push_prepaint(old_len.checked_add(span.start)?..old_len.checked_add(span.end)?);
        }
        result.normalize();
        Some(result)
    }

    /// Resolve one freshly materialized row's local claim coordinates
    /// into the append-only committed log without touching the nodes.
    #[allow(dead_code)]
    pub(crate) fn detached_boundary_row_claims(
        &self, root: LayoutId, local: &LayoutClaimBlocks,
    ) -> Option<LayoutClaimBlocks> {
        let boundary = self.detached_boundary.as_ref()?;
        if boundary.rejected || !local.request_blocks().is_empty() || local.prepaint_blocks().len() != 1 {
            return None;
        }
        let span = &local.prepaint_blocks()[0];
        self.capture_detached_row_claims(span.clone(), root)?;
        let offset = self.committed_claim_log.len();
        Some(LayoutClaimBlocks::prepaint(offset.checked_add(span.start)?..offset.checked_add(span.end)?))
    }

    /// Final native adoption, after all other Frame candidates are validated.
    /// Existing indices are unchanged, retired slots are tombstoned, and
    /// new row claims use begin_detached_boundary's returned offset.
    /// A rejected candidate remains open for cancel_detached_boundary.
    #[allow(dead_code)]
    pub(crate) fn prepare_detached_boundary_commit(&mut self) -> Option<()> {
        let boundary = self.detached_boundary.as_ref()?;
        if boundary.rejected || !self.anonymous_nodes.is_empty()
            || !self.pending_replays.is_empty()
            || self.claimed_this_frame != self.claimed_key_log.len()
            || boundary.created.len() != self.claimed_key_log.len()
            || boundary.created_keys.len() != self.claimed_key_log.len()
            || !self.claimed_key_log.iter().all(|entry| entry.as_ref().is_some_and(|claim| {
                boundary.created.contains(&claim.id)
                    && self.persistent_nodes.get(&claim.key).is_some_and(|node| {
                        node.id == claim.id && node.claimed_in_frame == self.request_frame
                    })
            }))
        {
            return None;
        }
        // Complete the only fallible allocation before updating any epoch.
        self.committed_claim_log.try_reserve(self.claimed_key_log.len()).ok()?;
        Some(())
    }

    pub(crate) fn commit_detached_boundary(&mut self) -> Option<()> {
        self.prepare_detached_boundary_commit()?;
        let boundary = self.detached_boundary.take().expect("validated boundary");
        // Keep the ordinary traversal epoch unchanged. Its next request
        // must still be able to claim every surviving node. Only entered
        // nodes need their current-frame claim stamp converted to the
        // previously committed epoch.
        for claim in self.claimed_key_log.iter().flatten() {
            self.persistent_nodes.get_mut(&claim.key).expect("validated entered claim")
                .claimed_in_frame = self.request_frame.wrapping_sub(1);
        }
        // The admission proof established complete detached subtrees.
        // Retire them immediately instead of scanning the entire native
        // map to age offscreen nodes. A reverse scroll can recreate the
        // same key without colliding with an offscreen lingering slot.
        for range in boundary.retired {
            for index in range {
                let claim = self.committed_claim_log[index].take().expect("validated retired claim");
                self.persistent_nodes.remove(&claim.key).expect("validated retired node");
                self.remove_native_node(claim.id);
            }
        }
        self.committed_claim_log.append(&mut self.claimed_key_log);
        self.claimed_this_frame = 0;
        self.claim_relocations.clear();
        self.computed_layouts.clear();
        self.bounds_mutations.clear();
        self.persistent_layout_reuses = 0;
        self.nodes_requested = 0;
        self.measured_nodes_requested = 0;
        self.roots_computed = 0;
        self.bounds_cache_hits = 0;
        self.bounds_cache_misses = 0;
        self.layout_cache_hits = 0;
        self.layout_cache_misses = 0;
        self.layout_cache_reused_roots = 0;
        self.layout_time = Duration::ZERO;
        self.detached_claim_proof = Some((self.request_frame, self.layout_changes));
        Some(())
    }

    /// A row layout is a detached native subtree. Record its actual claim
    /// range only if every node belongs to that subtree and every child is
    /// represented. Transient nodes or external child edges disqualify it.
    pub(crate) fn capture_detached_row_claims(
        &self, range: Range<usize>, root: LayoutId,
    ) -> Option<LayoutClaimBlocks> {
        if range.is_empty() || self.layout_parent(root).is_some() { return None; }
        let records = self.claimed_key_log.get(range.clone())?;
        let mut roots = 0;
        let mut edges = 0usize;
        for record in records {
            let claim = record.as_ref()?;
            let node = self.persistent_nodes.get(&claim.key)?;
            if node.id != claim.id || node.claimed_in_frame != self.request_frame
                || !node.lingers || node.offscreen
                || self.native_layout.requires_request(claim.id.into())
            {
                return None;
            }
            if claim.id == root {
                roots += 1;
            } else if !self.layout_reaches(root, claim.id) {
                return None;
            }
            edges = edges.checked_add(self.native_layout.child_count(claim.id.into()))?;
        }
        if roots != 1 || edges != records.len() - 1 { return None; }
        // Lazy rows request layout during the enclosing view's prepaint.
        Some(LayoutClaimBlocks::prepaint(range))
    }

    /// Native request order is children-before-parent. Avoid asking the
    /// Element to request layout a second time just to recover its root.
    pub(crate) fn capture_detached_row_range(
        &self, range: Range<usize>,
    ) -> Option<(LayoutId, LayoutClaimBlocks)> {
        if range.is_empty() { return None; }
        let root = self.claimed_key_log.get(range.end.checked_sub(1)?)?.as_ref()?.id;
        let claims = self.capture_detached_row_claims(range, root)?;
        Some((root, claims))
    }

    /// Use the existing all-or-nothing native claim mechanism. A row may
    /// already have been claimed by another retained owner; in that case
    /// do not publish a second claim proof.
    pub(crate) fn try_keep_detached_row_claims(
        &mut self, spans: &LayoutClaimBlocks, root: LayoutId,
    ) -> Option<LayoutClaimBlocks> {
        if !spans.request_blocks().is_empty() || spans.prepaint_blocks().is_empty() {
            return None;
        }
        // A previous paint can outlive a discarded native layout engine
        // generation. Check the authoritative persistent slot before
        // accessing Taffy's generational node ID.
        let mut root_live = false;
        for span in spans.prepaint_blocks() {
            let claims = self.committed_claim_log.get(span.clone())?;
            root_live |= claims.iter().flatten().any(|claim| {
                claim.id == root && self.persistent_nodes.get(&claim.key)
                    .is_some_and(|node| node.id == root && !node.offscreen)
            });
        }
        if !root_live || self.layout_parent(root).is_some() { return None; }
        self.try_keep_retained(spans, root)
    }

    /// Validate every committed interval before taking any ownership.
    /// Preserve tombstones and order for normal retained-span rebasing.
    pub(crate) fn try_keep_retained(
        &mut self,
        spans: &LayoutClaimBlocks,
        root: LayoutId,
    ) -> Option<LayoutClaimBlocks> {
        // The frequent case for sibling views is one short native request
        // packet, with no lazy Prepaint claims. Admit it without scanning or
        // looking up its native owners twice.
        if self.detached_boundary.is_none()
            && let ([span], []) = (spans.request_blocks(), spans.prepaint_blocks())
            && let Some(adopted) = self.try_keep_short_request(span.clone(), root)
        {
            return Some(LayoutClaimBlocks::request(adopted));
        }

        let start = self.claimed_key_log.len();
        let first_len: usize = spans.request_blocks().iter().map(Range::len).sum();
        let intervals: smallvec::SmallVec<[Range<usize>; 4]> = spans.iter().cloned().collect();
        let kept = self.try_keep_intervals(&intervals, root)?;
        let middle = start + first_len;
        let mut result = LayoutClaimBlocks::request(start..middle);
        result.push_prepaint(middle..kept.end);
        Some(result)
    }

    fn try_keep_short_request(
        &mut self, span: Range<usize>, root: LayoutId,
    ) -> Option<Range<usize>> {
        const INLINE_CLAIMS: usize = 12;
        let source = self.committed_claim_log.get(span)?;
        if source.is_empty() || source.len() > INLINE_CLAIMS { return None; }

        let mut previous = [0; INLINE_CLAIMS];
        let mut visited = 0;
        let mut has_root = false;
        let mut committed = 0;
        for (index, entry) in source.iter().enumerate() {
            if let Some(claim) = entry {
                let Some(node) = self.persistent_nodes.get_mut(&claim.key) else { break; };
                if node.id != claim.id || node.offscreen || node.claimed_in_frame == self.request_frame
                    || self.native_layout.is_robbed(node.id.into())
                {
                    break;
                }
                previous[index] = node.claimed_in_frame;
                node.claimed_in_frame = self.request_frame;
                has_root |= node.id == root;
                committed += 1;
            }
            visited = index + 1;
        }
        if visited != source.len() || !has_root {
            // A missing/stale root or duplicate must leave precisely the old
            // generations behind. No layout or claim-log order has changed.
            // The slow path also preserves the accepted duplicate-log case.
            for (entry, &generation) in source[..visited].iter().zip(&previous) {
                if let Some(claim) = entry {
                    self.persistent_nodes.get_mut(&claim.key).expect("visited claim").claimed_in_frame = generation;
                }
            }
            return None;
        }

        let start = self.claimed_key_log.len();
        self.claimed_this_frame += committed;
        self.claimed_key_log.extend_from_slice(source);
        Some(start..self.claimed_key_log.len())
    }

    fn claims_valid(&self, claims: &[Option<LayoutClaim>]) -> bool {
        claims.iter().flatten().all(|claim| self.persistent_nodes.get(&claim.key).is_some_and(|node| {
            node.id == claim.id && node.claimed_in_frame != self.request_frame
                && !node.offscreen && !self.native_layout.is_robbed(node.id.into())
        }))
    }

    fn try_keep_intervals(&mut self, intervals: &[Range<usize>], root: LayoutId) -> Option<Range<usize>> {
        if self.detached_boundary.is_some() { return None; }
        // Reject overlapping blocks before claiming any nodes.
        let mut ordered: smallvec::SmallVec<[&Range<usize>; 4]> = intervals.iter().collect();
        ordered.sort_unstable_by_key(|range| range.start);
        if ordered.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return None;
        }
        let mut has_root = false;
        for interval in intervals {
            let claims = self.committed_claim_log.get(interval.clone())?;
            if !self.claims_valid(claims) {
                return None;
            }
            has_root |= claims.iter().flatten().any(|claim| claim.id == root);
        }
        if !has_root {
            return None;
        }
        let start = self.claimed_key_log.len();
        for interval in intervals {
            let claims = &self.committed_claim_log[interval.clone()];
            for claim in claims.iter().flatten() {
                let node = self.persistent_nodes.get_mut(&claim.key).expect("validated layout claim");
                if node.claimed_in_frame != self.request_frame {
                    node.claimed_in_frame = self.request_frame;
                    self.claimed_this_frame += 1;
                }
            }
            self.claimed_key_log.extend_from_slice(claims);
        }
        Some(start..self.claimed_key_log.len())
    }

    /// A gap must be a strict descendant of the anchor's native layout root.
    /// Lazy layout roots and roots shared with a view wrapper cannot be replaced
    /// without executing the ancestor's layout lifecycle.
    pub(crate) fn layout_reaches(&self, root: LayoutId, child: LayoutId) -> bool {
        let mut node = self.native_layout.parent(child.into());
        while let Some(parent) = node {
            if parent == root.into() {
                return true;
            }
            node = self.native_layout.parent(parent);
        }
        false
    }

    /// GPUI Fast retains the actual native layouts before rebuilding a gap
    /// and checks them after layout, instead of intercepting Taffy's writes.
    /// Source: longbridge/gpui-fast fast/layout.rs at
    /// 1100a214532bdeac0282acd1c5c6d2062d8ab1a7 (Apache-2.0).
    pub(crate) fn retained_layouts(&self, kept: &LayoutClaimBlocks) -> Option<Vec<HeldLayout>> {
        if !self.pending_replays.is_empty() {
            return None;
        }
        let mut held = Vec::with_capacity(kept.iter().map(Range::len).sum());
        for span in kept.iter() {
            for claim in self.claimed_key_log.get(span.clone())?.iter().flatten() {
                let id = claim.id;
                if self.native_layout.dirty(id.into()).ok()? || self.native_layout.has_stale_style(id.into()) {
                    return None;
                }
                held.push((*claim, *self.native_layout.layout(id.into()).ok()?, self.layout_parent(id)));
            }
        }
        Some(held)
    }

    /// A passive content edit keeps the committed claims and their offsets.
    /// A normal layout request records every changed native input in layout_changes.
    pub(crate) fn patch_revision(&self) -> Option<u64> {
        (self.detached_boundary.is_none() && self.claimed_key_log.is_empty()
            && self.anonymous_nodes.is_empty() && self.pending_replays.is_empty()
            && self.claimed_this_frame == 0).then_some(self.layout_changes)
    }

    pub(crate) fn same_patch_nodes(
        &self, previous: &PatchNodes, current: &LayoutClaimBlocks, root: LayoutId,
    ) -> bool {
        let Some(new) = current.single_request() else { return false; };
        let nodes = match previous {
            PatchNodes::Committed(span) => self.committed_claim_log.get(span.clone()),
            PatchNodes::Inserted(nodes) => Some(nodes.as_ref()),
        };
        nodes.is_some_and(|nodes| self.claimed_key_log.get(new) == Some(nodes)
            && nodes.iter().flatten().any(|node| node.id == root))
            && !self.native_layout.is_robbed(root.into())
    }

    pub(crate) fn persistent_count(&self) -> usize { self.persistent_nodes.len() }

    pub(crate) fn retained_layout_node_count(&self) -> usize {
        self.native_layout.total_node_count()
    }

    /// An entering row must have created all of its own native nodes.
    /// Never borrow a claim from an unrelated live or lingering tree.
    pub(crate) fn inserted_row(&self, before: usize, claims: &LayoutClaimBlocks, root: LayoutId)
        -> Option<PatchNodes>
    {
        let nodes = self.claimed_key_log.get(claims.single_request()?)?;
        if nodes.is_empty() || before + nodes.len() != self.persistent_nodes.len()
            || self.layout_parent(root).is_some()
            || !nodes.iter().all(|node| node.is_some_and(|n| n.id == root || self.layout_reaches(root, n.id)))
        { return None; }
        Some(PatchNodes::Inserted(nodes.into()))
    }

    pub(crate) fn retire_column_row(&mut self, root: LayoutId, claims: PatchNodes) {
        if let Some(parent) = self.layout_parent(root) {
            self.native_layout.detach_unordered(root.into(), parent.into());
        }
        let count = match &claims {
            PatchNodes::Committed(span) => span.len(),
            PatchNodes::Inserted(nodes) => nodes.len(),
        };
        for i in (0..count).rev() {
            let claim = match &claims {
                PatchNodes::Committed(span) => self.committed_claim_log[span.start + i].take(),
                PatchNodes::Inserted(nodes) => nodes[i],
            };
            if let Some(claim) = claim {
                let node = self.persistent_nodes.remove(&claim.key).expect("committed row claim");
                assert_eq!(claim.id, node.id);
                self.computed_layouts.remove(&claim.id);
                self.remove_native_node(claim.id);
            }
        }
    }

    pub(crate) fn clean_root(&self, root: LayoutId) -> bool {
        self.native_layout.dirty(root.into()).is_ok_and(|dirty| !dirty)
    }

    /// A flex-none, stretched border box is independent of its siblings'
    /// intrinsic sizes. Fractional offsets still need native rounding.
    pub(crate) fn column_height(&self, root: LayoutId) -> Option<Pixels> {
        let s = self.native_layout.style(root.into()).ok()?;
        let height = s.size.height.into_raw().value();
        let default: &taffy::Style = &taffy::Style::DEFAULT;
        (height > 0. && height.fract() == 0. && s.size.height == taffy::Dimension::length(height)
            && s.size.width.is_auto() && s.position == taffy::Position::Relative
            && s.inset == default.inset && s.margin == default.margin && s.align_self.is_none()
            && s.min_size == default.min_size && s.max_size == default.max_size
            && s.flex_basis.is_auto() && s.flex_grow == 0. && s.flex_shrink == 0.
            && s.aspect_ratio.is_none() && s.box_sizing == taffy::BoxSizing::BorderBox)
            .then_some(Pixels(height))
    }

    /// Width available to the sole in-flow child of a clipped block.
    /// Fractional origins require the ordinary absolute rounding chain.
    pub(crate) fn column_width(&mut self, root: LayoutId) -> Option<Pixels> {
        let parent = self.layout_parent(root)?;
        let (x, y) = self.unrounded_layout_origin(root);
        let layout = self.native_layout.layout(parent.into()).ok()?;
        let width = layout.size.width;
        (x.fract() == 0. && y.fract() == 0. && width.fract() == 0.
            && layout.padding.left + layout.padding.right + layout.border.left + layout.border.right == 0.)
            .then_some(Pixels(width))
    }

    /// A start-aligned, single-line flex row with no flexible children
    /// consumes extra space only at its trailing edge. Intrinsic children
    /// must be native measured leaves. Fixed cells retain their own widths.
    pub(crate) fn trailing_space_start(&self, root: LayoutId) -> Option<Pixels> {
        let s = self.native_layout.style(root.into()).ok()?;
        let default: &taffy::Style = &taffy::Style::DEFAULT;
        let absolute = |len: taffy::LengthPercentage| {
            let value = len.into_raw().value();
            (len == taffy::LengthPercentage::length(value)).then_some(value)
        };
        if s.display != taffy::Display::Flex || s.flex_direction != taffy::FlexDirection::Row
            || s.flex_wrap != taffy::FlexWrap::NoWrap || s.justify_content != default.justify_content
            || s.border != default.border || s.direction != default.direction
        { return None; }
        let mut end = absolute(s.padding.left)?;
        let gap = absolute(s.gap.width)?;
        absolute(s.padding.top)?;
        absolute(s.padding.bottom)?;
        for (i, child) in self.native_layout.child_ids(root.into()).enumerate() {
            let style = self.native_layout.style(child).ok()?;
            let layout = self.native_layout.layout(child).ok()?;
            if i != 0 { end += gap; }
            let measured = style.size.width.is_auto() && self.contexts.get(node_key(child)).is_some();
            if style.flex_grow != 0. || !style.flex_basis.is_auto() || style.position != taffy::Position::Relative
                || style.margin != default.margin || style.inset != default.inset
                || style.min_size != default.min_size || style.max_size != default.max_size
                || style.aspect_ratio.is_some() || layout.location.x != end
                || (!measured && style.size.width != taffy::Dimension::length(layout.size.width))
            { return None; }
            end += layout.size.width;
        }
        let used = end + absolute(s.padding.right)?;
        (used < self.native_layout.layout(root.into()).ok()?.size.width).then_some(Pixels(used))
    }

    pub(crate) fn layout_column_row(&mut self, id: LayoutId, width: Pixels, window: &mut Window, cx: &mut App)
        -> Option<Pixels>
    {
        let height = self.column_height(id)?;
        self.replay_pending_measures(window, cx);
        if !self.anonymous_nodes.is_empty() || self.native_layout.is_robbed(id.into()) { return None; }
        let bounds = taffy::Size { width: width.0, height: height.0 };
        if !self.clean_root(id) || self.native_layout.layout(id.into()).ok()?.size != bounds {
            self.layout_box(id, bounds,
                size(AvailableSpace::Definite(width), AvailableSpace::Definite(height)), window, cx);
        }
        (self.native_layout.layout(id.into()).ok()?.size == bounds).then_some(height)
    }

    /// Certify the cross-axis placement independently of the new width.
    /// Each centered child is either plain text or a single text block,
    /// with no independent vertical offsets, sizing or clipping.
    pub(crate) fn centered_text_row(&self, root: LayoutId) -> bool {
        let tree = &self.native_layout;
        let Ok(s) = tree.style(root.into()) else { return false; };
        let d: &taffy::Style = &taffy::Style::DEFAULT;
        if s.display != taffy::Display::Flex || s.flex_direction != taffy::FlexDirection::Row
            || s.flex_wrap != taffy::FlexWrap::NoWrap || s.align_items != taffy::AlignItems::CENTER
            || s.padding.top != d.padding.top || s.padding.bottom != d.padding.bottom || s.border != d.border
        { return false; }
        let measured = |id| self.contexts.get(node_key(id)).is_some();
        tree.child_ids(root.into()).all(|id| {
            let Ok(s) = tree.style(id) else { return false; };
            s.display == taffy::Display::Block && s.position == taffy::Position::Relative
                && s.inset == d.inset && s.size.height.is_auto() && s.min_size.height.is_auto()
                && s.max_size.height.is_auto() && s.aspect_ratio.is_none() && s.align_self.is_none()
                && s.margin == d.margin && s.padding == d.padding && s.border == d.border
                && (measured(id) || matches!(tree.children(id), Ok([text]) if measured(*text)))
        })
    }

    pub(crate) fn settle_patch(&mut self, revision: u64, window: &mut Window, cx: &mut App) -> bool {
        if self.layout_changes != revision || !self.anonymous_nodes.is_empty() { return false; }
        self.replay_pending_measures(window, cx);
        self.layout_changes == revision && self.pending_replays.is_empty()
    }

    /// Only the probed nodes advanced to the next request epoch. Retire those
    /// probes without rotating the committed log or sweeping unrelated nodes.
    pub(crate) fn finish_patch(&mut self) {
        for claim in self.claimed_key_log.drain(..).flatten() {
            let node = self.persistent_nodes.get_mut(&claim.key).expect("verified layout claim");
            debug_assert_eq!(node.id, claim.id);
            node.claimed_in_frame = self.request_frame.wrapping_sub(1);
        }
        self.claimed_this_frame = 0;
        self.persistent_layout_reuses = 0;
        self.reset_frame_metrics();
    }

    pub(crate) fn requested_size(&self, id: LayoutId) -> Option<taffy::Size<taffy::Dimension>> {
        self.native_layout.style(id.into()).ok().map(|style| style.size)
    }

    pub(crate) fn layout_child(&self, id: LayoutId, index: usize) -> Option<LayoutId> {
        self.native_layout.children(id.into()).ok()?.get(index).copied().map(LayoutId::from)
    }

    pub(crate) fn layout_parent(&self, id: LayoutId) -> Option<LayoutId> {
        self.native_layout.parent(id.into()).map(LayoutId::from)
    }

    pub(crate) fn transient_count(&self) -> usize {
        self.anonymous_nodes.len()
    }

    // Multi-slot claim validation is still required until all retained
    // records use Fast's native key lists. No global mutation journal.
    pub(crate) fn retained_topology_matches(&self, held: &[HeldLayout]) -> bool {
        held.iter().all(|(claim, _, parent)| {
            let id = claim.id;
            !self.native_layout.requires_request(id.into())
                && self.persistent_nodes.get(&claim.key).is_some_and(|node| {
                    node.id == id && node.claimed_in_frame == self.request_frame
                })
                && self.layout_parent(id) == *parent
        })
    }

    /// Same final native-layout comparison as Fast's layouts_unchanged.
    pub(crate) fn layouts_unchanged(&self, held: &[HeldLayout]) -> bool {
        self.pending_replays.is_empty()
            && self.retained_topology_matches(held)
            && held.iter().all(|(claim, layout, _)| {
                self.native_layout.dirty(claim.id.into()).is_ok_and(|dirty| !dirty)
                    && self.native_layout.layout(claim.id.into()).is_ok_and(|now| now == layout)
            })
    }

    #[cfg(test)]
    fn splice_layout_stamp(&self) -> (u64, u64, usize, usize) {
        (self.layout_changes, self.remeasures, self.anonymous_nodes.len(), self.pending_replays.len())
    }

    /// Claim the complement of disjoint dirty blocks and publish the exact
    /// source-to-candidate map for clean records and intermediate ancestors.
    pub(crate) fn try_keep_around_gaps(
        &mut self,
        anchor: &LayoutClaimBlocks,
        gaps: &[(LayoutClaimBlocks, LayoutId)],
        root: LayoutId,
    ) -> Option<(LayoutClaimBlocks, ClaimBlockMap)> {
        if gaps.is_empty() {
            return None;
        }
        let mut excluded_request = smallvec::SmallVec::<[Range<usize>; 4]>::new();
        let mut excluded_prepaint = smallvec::SmallVec::<[Range<usize>; 4]>::new();
        for (gap, gap_root) in gaps {
            // Only a root already allocated by the enclosing RequestLayout
            // can be rebuilt early. Its lazy prepaint descendants may be
            // reclaimed later in their original lifecycle.
            if gap.request_blocks().is_empty() || !anchor.covers(gap)
                || !self.layout_reaches(root, *gap_root)
            {
                return None;
            }
            let mut has_root = false;
            for span in gap.request_blocks() {
                let old_gap = self.committed_claim_log.get(span.clone())?;
                if !self.claims_valid(old_gap) { return None; }
                has_root |= old_gap.iter().flatten().any(|claim| claim.id == *gap_root);
                excluded_request.push(span.clone());
            }
            if !has_root { return None; }
            for span in gap.prepaint_blocks() {
                if !self.claims_valid(self.committed_claim_log.get(span.clone())?) {
                    return None;
                }
                excluded_prepaint.push(span.clone());
            }
        }
        // Each phase independently subtracts its dirty blocks. The source
        // ranges may be interleaved physically after previous splices.
        let mut kept = smallvec::SmallVec::<[Range<usize>; 5]>::new();
        excluded_request.sort_unstable_by_key(|range| range.start);
        Self::subtract_claim_blocks(anchor.request_blocks(), &excluded_request, &mut kept)?;
        let request_len: usize = kept.iter().map(Range::len).sum();
        excluded_prepaint.sort_unstable_by_key(|range| range.start);
        Self::subtract_claim_blocks(anchor.prepaint_blocks(), &excluded_prepaint, &mut kept)?;
        let start = self.claimed_key_log.len();
        let mut map = ClaimBlockMap::default();
        let mut target = start;
        for span in &kept {
            map.record(span.clone(), target);
            target += span.len();
        }
        map.sort_by_source();
        let kept = self.try_keep_intervals(&kept, root)?;
        let middle = start + request_len;
        let mut blocks = LayoutClaimBlocks::request(start..middle);
        blocks.push_prepaint(middle..kept.end);
        Some((blocks, map))
    }

    fn subtract_claim_blocks(
        anchors: &[Range<usize>], excluded: &[Range<usize>],
        kept: &mut smallvec::SmallVec<[Range<usize>; 5]>,
    ) -> Option<()> {
        if excluded.windows(2).any(|pair| pair[0].end > pair[1].start)
            || anchors.windows(2).any(|pair| pair[0].end > pair[1].start)
        {
            return None;
        }
        let mut gaps = excluded.iter().peekable();
        for block in anchors {
            let mut cursor = block.start;
            while let Some(gap) = gaps.peek() {
                if gap.start >= block.end { break; }
                if gap.start < cursor || gap.end > block.end { return None; }
                if cursor < gap.start { kept.push(cursor..gap.start); }
                cursor = gap.end;
                gaps.next();
            }
            if cursor < block.end { kept.push(cursor..block.end); }
        }
        gaps.next().is_none().then_some(())
    }

    /// Adopt every prebuilt request block atomically. Old slots become
    /// tombstones; nested lifecycle states resolve their original blocks.
    pub(crate) fn adopt_claim_blocks(
        &mut self, blocks: &LayoutClaimBlocks, root: LayoutId,
    ) -> Option<LayoutClaimBlocks> {
        if self.detached_boundary.is_some() || !blocks.prepaint_blocks().is_empty() { return None; }
        let blocks = self.resolve_claim_blocks(blocks);
        let mut ordered: smallvec::SmallVec<[&Range<usize>; 4]> = blocks.iter().collect();
        ordered.sort_unstable_by_key(|range| range.start);
        if ordered.windows(2).any(|pair| pair[0].end > pair[1].start) { return None; }
        let frame = self.request_frame;
        let mut has_root = false;
        for span in blocks.iter() {
            let source = self.claimed_key_log.get(span.clone())?;
            has_root |= source.iter().flatten().any(|claim| claim.id == root);
            if !source.iter().flatten().all(|claim| self.persistent_nodes.get(&claim.key).is_some_and(|node| {
                node.id == claim.id && node.claimed_in_frame == frame && !node.offscreen
            })) { return None; }
        }
        if !has_root { return None; }
        let start = self.claimed_key_log.len();
        self.claimed_key_log.reserve(blocks.iter().map(Range::len).sum());
        for span in blocks.iter() {
            let target = self.claimed_key_log.len();
            for index in span.clone() {
                let entry = self.claimed_key_log[index].take();
                self.claimed_key_log.push(entry);
            }
            self.claim_relocations.record(span.clone(), target);
        }
        Some(LayoutClaimBlocks::request(start..self.claimed_key_log.len()))
    }

    pub(crate) fn resolve_claim_blocks(&self, spans: &LayoutClaimBlocks) -> LayoutClaimBlocks {
        spans.resolve(&self.claim_relocations)
    }

    pub(crate) fn resolve_claim_blocks_in_place(&self, spans: &mut LayoutClaimBlocks) {
        spans.resolve_in_place(&self.claim_relocations);
    }

    /// Cancel exactly the speculative claims made by admission, without
    /// scanning unrelated nodes or allocating a temporary set.
    pub(crate) fn release_kept(&mut self, spans: &LayoutClaimBlocks) {
        let frame = self.request_frame;
        for span in self.resolve_claim_blocks(spans).iter().cloned() {
            for entry in &mut self.claimed_key_log[span] {
                let Some(claim) = entry.take() else { continue; };
                if let Some(node) = self.persistent_nodes.get_mut(&claim.key)
                    && node.id == claim.id && node.claimed_in_frame == frame
                {
                    node.claimed_in_frame = frame.wrapping_sub(1);
                    self.claimed_this_frame -= 1;
                }
            }
        }
    }

    /// Reconcile the retained Element's native layout nodes. Only genuinely
    /// changed styles/child edges/measure inputs dirty Taffy's cached layouts.
    fn request_persistent_node(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        children: &[LayoutId],
        measure: Option<MeasureRequest<impl FnOnce() -> Option<NodeMeasureFn>>>,
        style_fingerprint: Option<u64>,
        build_style: impl FnOnce() -> taffy::Style,
    ) -> LayoutId {
        let _work = crate::window::element_work::begin_named(
            "layout_node_reconcile",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        // Keep the lazy conversion monomorphized. Boxing this closure allocated
        // for every request, including the fingerprint-hit path that never calls it.
        // Ordinary full frames can leave a previously visible row's key
        // in the offscreen cache. That cache is not committed ownership:
        // begin_detached_boundary certifies that every committed claim is
        // active. Evict only an isolated, older, unclaimed cached leaf
        // before creating its new native claim. No surviving parent or
        // child may be modified, and the old ID is never reused in place.
        // On cancellation only this optional cache entry stays evicted;
        // all committed claims and native nodes remain intact.
        let owner = if self.detached_boundary.is_some()
            && let Some(key) = owner
            && let Some(node) = self.persistent_nodes.get(&key)
        {
            let id = node.id;
            if lingers && node.lingers && node.offscreen
                && node.claimed_in_frame != self.request_frame
                && node.claimed_in_frame != self.request_frame.wrapping_sub(1)
                && self.native_layout.parent(id.into()).is_none()
                && self.native_layout.child_count(id.into()) == 0
            {
                self.persistent_nodes.remove(&key);
                self.computed_layouts.remove(&id);
                self.remove_native_node(id);
                owner
            } else {
                // Active ownership and connected cached subtrees still
                // require a different transaction proof.
                self.detached_boundary.as_mut().expect("active detached boundary").rejected = true;
                None
            }
        } else { owner };
        let Some(key) = owner else {
            let style = build_style();
            let id = self.create_native_layout_node(style, children, measure.map(MeasureRequest::into_context));
            self.anonymous_nodes.push(id);
            return id;
        };
        // Fast's integer-key claim: duplicate keys in the same frame use a
        // transient node rather than sharing mutable native layout state.
        if let Some(node) = self.persistent_nodes.get_mut(&key) {
            if node.claimed_in_frame == self.request_frame {
                let id = self.create_native_layout_node(build_style(), children, measure.map(MeasureRequest::into_context));
                self.anonymous_nodes.push(id);
                return id;
            }
            // A claimed row is active and no longer eligible for idle trim.
            node.offscreen = false;
            node.lingers |= lingers;
            node.claimed_in_frame = self.request_frame;
            self.claimed_this_frame += 1;
            let id = node.id;
            self.claimed_key_log.push(Some(LayoutClaim { key, id }));
            let (style_is_stale, child_order_unchanged) = self.native_layout
                .begin_request(id.into(), LayoutId::to_taffy_slice(children))
                .expect(EXPECT_MESSAGE);
            // Compare the actual native inputs. GPUI interaction/scroll flags
            // can change without changing Taffy's layout style; they must not
            // clear native measurement caches. This also detects a child style
            // rewritten by its previous percentage-passthrough parent.
            //
            // A matching fingerprint means the requested layout style is identical to the
            // one the node already holds, so the style is never converted to Taffy's
            // representation and the full-struct compare is skipped.
            let changed_style = if !style_is_stale
                && style_fingerprint.is_some()
                && node.style_fingerprint == style_fingerprint
            {
                // Same invariant as GPUI Fast: a fingerprint hit must mean
                // exactly the native style Taffy holds. Debug builds catch
                // missing fields in the hash without slowing release builds.
                #[cfg(debug_assertions)]
                debug_assert_eq!(
                    self.native_layout.style(id.into()).expect(EXPECT_MESSAGE),
                    &build_style(),
                    "layout fingerprint omitted a native style input",
                );
                None
            } else {
                let style = build_style();
                (self.native_layout.style(id.into()).expect(EXPECT_MESSAGE) != &style)
                    .then_some(style)
            };
            let requires_style = changed_style.is_some();
            let same_style = !style_is_stale && node.style_fingerprint == style_fingerprint;
            node.style_fingerprint = style_fingerprint;
            let is_measured = measure.is_some();
            if node.measured && !is_measured {
                self.contexts.remove(node_key(id.into()));
                self.native_layout.mark_dirty(id.into()).expect(EXPECT_MESSAGE);
                self.layout_changes = self.layout_changes.wrapping_add(1);
            }
            if !child_order_unchanged {
                Self::invalidate_changed_child_origins(
                    &self.native_layout, &mut self.unrounded_layout_origins,
                    &mut self.absolute_layout_bounds, &mut self.layout_bounds_scratch_space,
                    Some(id), children,
                );
                Self::detach_reparented_children(&mut self.native_layout, Some(id), children);
                self.layout_changes = self.layout_changes.wrapping_add(1);
                self.native_layout
                    .set_children(id.into(), LayoutId::to_taffy_slice(children))
                    .expect(EXPECT_MESSAGE);
            }
            if let Some(style) = changed_style {
                self.native_layout.set_style(id.into(), style).expect(EXPECT_MESSAGE);
                self.layout_changes = self.layout_changes.wrapping_add(1);
            }
            if let Some(request) = measure {
                if let Some(old_context) = self.contexts.get_mut(node_key(id.into())) {
                    let same_inputs = same_style && !requires_style && child_order_unchanged
                        && !old_context.replay_pending;
                    let keys = request.key.zip(old_context.key);
                    let reusable = same_inputs && request.state_ready
                        && keys.is_some_and(|(new, old)| new.compatible(old));
                    if reusable && keys.is_some_and(|(new, old)| new.adopts(old)) {
                        // Same live text state and unchanged non-truncated inputs: the
                        // existing closure and native cache can both be adopted.
                        self.persistent_layout_reuses += 1;
                        return id;
                    }
                    let replay = !reusable && same_inputs
                        && request.replayable && old_context.replayable
                        && !old_context.measure_log.entries().is_empty();
                    let mut context = request.into_context();
                    if reusable || replay {
                        context.measure_log = std::mem::take(&mut old_context.measure_log);
                    }
                    if replay {
                        context.replay_pending = true;
                        self.pending_replays.push(id);
                    }
                    *old_context = context;
                    if !reusable && !replay {
                        self.native_layout.mark_dirty(id.into()).expect(EXPECT_MESSAGE);
                        self.layout_changes = self.layout_changes.wrapping_add(1);
                        self.remeasures = self.remeasures.wrapping_add(1);
                    }
                } else {
                    self.contexts.insert(node_key(id.into()), request.into_context());
                    self.native_layout.mark_dirty(id.into()).expect(EXPECT_MESSAGE);
                    self.layout_changes = self.layout_changes.wrapping_add(1);
                    self.remeasures = self.remeasures.wrapping_add(1);
                }
            }
            node.measured = is_measured;
            self.persistent_layout_reuses += 1;
            id
        } else {
            let is_measured = measure.is_some();
            let id = self.create_native_layout_node(build_style(), children, measure.map(MeasureRequest::into_context));
            self.claimed_this_frame += 1;
            self.claimed_key_log.push(Some(LayoutClaim { key, id }));
            if let Some(boundary) = self.detached_boundary.as_mut() {
                boundary.created_keys.push(key);
            }
            self.persistent_nodes.insert(
                key,
                PersistentLayoutNode {
                    id,
                    lingers,
                    measured: is_measured,
                    claimed_in_frame: self.request_frame,
                    offscreen: false,
                    style_fingerprint,
                },
            );
            id
        }
    }

    // Based on Fast's set_children / robbed_parents mechanism
    // (longbridge/gpui-fast 1100a214532bdeac0282acd1c5c6d2062d8ab1a7, Apache-2.0).
    // Copyright 2022 - 2025 Zed Industries, Inc. Copyright 2026 Longbridge.
    fn detach_reparented_children(
        native_layout: &mut NativeLayoutTree,
        new_parent: Option<LayoutId>,
        children: &[LayoutId],
    ) {
        for child in children {
            let child = (*child).into();
            if let Some(parent) = native_layout.parent(child)
                && Some(LayoutId::from(parent)) != new_parent
            {
                // Fast uses set_children for adoption because new_with_children
                // leaves the previous parent's child entry intact.
                native_layout.remove_child(parent, child).expect(EXPECT_MESSAGE);
            }
        }
    }

    fn create_native_layout_node(
        &mut self,
        style: taffy::Style,
        children: &[LayoutId],
        measure: Option<NodeContext>,
    ) -> LayoutId {
        if self.detached_boundary.is_some() {
            for &child in children {
                self.observe_boundary_write(child);
            }
        }
        self.layout_changes = self.layout_changes.wrapping_add(1);
        if measure.is_some() {
            self.remeasures = self.remeasures.wrapping_add(1);
        }
        Self::invalidate_changed_child_origins(
            &self.native_layout, &mut self.unrounded_layout_origins,
            &mut self.absolute_layout_bounds, &mut self.layout_bounds_scratch_space,
            None, children,
        );
        Self::detach_reparented_children(&mut self.native_layout, None, children);
        let id: LayoutId = match measure {
            Some(context) => {
                let id = self.native_layout.new_leaf(style).expect(EXPECT_MESSAGE);
                self.contexts.insert(node_key(id), context);
                id.into()
            }
            None if children.is_empty() => self.native_layout.new_leaf(style).expect(EXPECT_MESSAGE).into(),
            None => self
                .native_layout
                .new_with_children(style, LayoutId::to_taffy_slice(children))
                .expect(EXPECT_MESSAGE)
                .into(),
        };
        if let Some(boundary) = self.detached_boundary.as_mut() {
            boundary.created.insert(id);
        }
        id
    }

    pub fn request_layout(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        style: impl std::borrow::Borrow<Style>,
        rem_size: Pixels,
        scale_factor: f32,
        children: &[LayoutId],
    ) -> LayoutId {
        let _work = crate::window::element_work::begin_named(
            "layout_style_and_fingerprint",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.nodes_requested = self.nodes_requested.saturating_add(1);
        let mut style = std::borrow::Cow::Borrowed(style.borrow());
        if style.percentage_passthrough && children.len() == 1 {
            self.normalize_percentage_passthrough(style.to_mut(), children);
        }
        let mut style_hasher = FxHasher::default();
        self.hash_layout_style(&style, rem_size, scale_factor, &mut style_hasher);
        let style_fingerprint = style_hasher.finish();
        let layout_id = self.request_persistent_node(
            owner,
            lingers,
            children,
            None::<MeasureRequest<fn() -> Option<NodeMeasureFn>>>,
            Some(style_fingerprint),
            || style.to_taffy(rem_size, scale_factor),
        );
        layout_id
    }

    pub fn request_measured_layout(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        style: Style,
        rem_size: Pixels,
        scale_factor: f32,
        measure: impl FnMut(
            Size<Option<Pixels>>,
            Size<AvailableSpace>,
            &mut Window,
            &mut App,
        ) -> Size<Pixels>
        + 'static,
    ) -> LayoutId {
        self.request_measured_node(owner, lingers, style, rem_size, scale_factor, MeasureRequest {
            key: None, replayable: false, state_ready: true,
            build: move || Some(boxed_measure(measure)),
        })
    }

    /// Obtain the previous plain text state only for an unclaimed matching slot.
    /// A slot already claimed in this frame cannot lend its mutable text.
    pub(crate) fn previous_plain_text(&mut self, owner: &u64) -> Option<crate::TextLayout> {
        if self.detached_boundary.is_some() { return None; }
        let node = self.persistent_nodes.get(owner)?;
        if node.claimed_in_frame == self.request_frame {
            return None;
        }
        self.contexts.get_mut(node_key(node.id.into()))?.plain_text.clone()
    }

    /// Attach state to the actual node returned by the request (including
    /// transient collision nodes). Replayed views retain their native claims.
    pub(crate) fn set_plain_text(&mut self, id: LayoutId, state: crate::TextLayout) {
        self.observe_boundary_write(id);
        self.contexts.get_mut(node_key(id.into()))
            .expect("plain text has a native measurement context")
            .plain_text = Some(state);
    }

    pub(crate) fn request_size_layout(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        style: Style,
        rem_size: Pixels,
        scale_factor: f32,
        input: SizeMeasurement,
    ) -> LayoutId {
        self.request_measured_node(owner, lingers, style, rem_size, scale_factor, MeasureRequest {
            key: Some(MeasurementKey::Size(input)), replayable: false, state_ready: true,
            build: || None,
        })
    }

    fn request_measured_node(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        style: Style,
        rem_size: Pixels,
        scale_factor: f32,
        request: MeasureRequest<impl FnOnce() -> Option<NodeMeasureFn>>,
    ) -> LayoutId {
        let _work = crate::window::element_work::begin_named(
            "layout_measured_node_request",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.nodes_requested = self.nodes_requested.saturating_add(1);
        self.measured_nodes_requested = self.measured_nodes_requested.saturating_add(1);
        let mut style_hasher = FxHasher::default();
        self.hash_layout_style(&style, rem_size, scale_factor, &mut style_hasher);
        let style_fingerprint = style_hasher.finish();
        let layout_id = self.request_persistent_node(
            owner,
            lingers,
            &[],
            Some(request),
            Some(style_fingerprint),
            || style.to_taffy(rem_size, scale_factor),
        );
        layout_id
    }

    pub(crate) fn request_default_measured_layout(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        rem_size: Pixels,
        scale_factor: f32,
        key: Option<MeasurementKey>,
        replayable: bool,
        state_ready: bool,
        measure: impl FnMut(
            Size<Option<Pixels>>,
            Size<AvailableSpace>,
            &mut Window,
            &mut App,
        ) -> Size<Pixels> + 'static,
    ) -> LayoutId {
        let (native, fingerprint) = {
            let cached = self.default_measured_style(rem_size, scale_factor);
            (cached.native.clone(), cached.fingerprint)
        };
        self.request_native_measured_node(
            owner, lingers, native, fingerprint,
            key, replayable, state_ready, measure,
        )
    }

    fn default_measured_style(&mut self, rem_size: Pixels, scale_factor: f32) -> &DefaultMeasuredStyle {
        if self.default_measured_style.as_ref().is_none_or(|cached| {
            cached.rem_size.0.to_bits() != rem_size.0.to_bits()
                || cached.scale_bits != scale_factor.to_bits()
        }) {
            let layout = Style::default();
            let mut hasher = FxHasher::default();
            self.hash_layout_style(&layout, rem_size, scale_factor, &mut hasher);
            self.default_measured_style = Some(DefaultMeasuredStyle {
                rem_size,
                scale_bits: scale_factor.to_bits(),
                native: layout.to_taffy(rem_size, scale_factor),
                fingerprint: hasher.finish(),
            });
        }
        self.default_measured_style.as_ref().expect("default measured style")
    }

    /// Text with intrinsic size always uses the default native style. This
    /// shares the same exact rem/DPI fingerprint as ordinary measured text,
    /// without building or hashing a Style for each unchanged label.
    pub(crate) fn request_intrinsic_text_size(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        rem_size: Pixels,
        scale_factor: f32,
        measured: Size<Pixels>,
    ) -> LayoutId {
        let _work = crate::window::element_work::begin_named(
            "layout_intrinsic_text_request",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.nodes_requested = self.nodes_requested.saturating_add(1);
        self.measured_nodes_requested = self.measured_nodes_requested.saturating_add(1);
        let fingerprint = self.default_measured_style(rem_size, scale_factor).fingerprint;
        self.request_persistent_node(
            owner,
            lingers,
            &[],
            Some(MeasureRequest {
                key: Some(MeasurementKey::Size(SizeMeasurement::Intrinsic(measured))),
                replayable: false,
                state_ready: true,
                build: || None,
            }),
            Some(fingerprint),
            || Style::default().to_taffy(rem_size, scale_factor),
        )
    }

    fn request_native_measured_node(
        &mut self,
        owner: Option<u64>,
        lingers: bool,
        taffy_style: taffy::Style,
        style_fingerprint: u64,
        key: Option<MeasurementKey>,
        replayable: bool,
        state_ready: bool,
        measure: impl FnMut(
            Size<Option<Pixels>>,
            Size<AvailableSpace>,
            &mut Window,
            &mut App,
        ) -> Size<Pixels> + 'static,
    ) -> LayoutId {
        let _work = crate::window::element_work::begin_named(
            "layout_impure_node_request",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.nodes_requested = self.nodes_requested.saturating_add(1);
        self.measured_nodes_requested = self.measured_nodes_requested.saturating_add(1);
        let layout_id = self.request_persistent_node(
            owner,
            lingers,
            &[],
            Some(MeasureRequest {
                key,
                replayable,
                state_ready,
                build: move || Some(boxed_measure(measure)),
            }),
            Some(style_fingerprint),
            move || taffy_style,
        );
        layout_id
    }

    fn replay_pending_measures(&mut self, window: &mut Window, cx: &mut App) {
        let mut pending = std::mem::take(&mut self.pending_replays);
        for id in pending.drain(..) {
            let Some(context) = self.contexts.get_mut(node_key(id.into())) else { continue; };
            if !std::mem::take(&mut context.replay_pending) {
                continue;
            }
            let log = std::mem::take(&mut context.measure_log);
            let scale = window.scale_factor();
            let stands = !log.entries().is_empty() && log.entries().iter().all(|&(known, available, previous)| {
                context.measure(known, available, scale, window, cx) == previous
            });
            if stands {
                context.measure_log = log;
            } else {
                self.native_layout.mark_dirty(id.into()).expect(EXPECT_MESSAGE);
                self.layout_changes = self.layout_changes.wrapping_add(1);
                self.remeasures = self.remeasures.wrapping_add(1);
            }
        }
        self.pending_replays = pending;
    }

    /// Settle text at its final native content width, not a cached sizing probe.
    /// This prepares paint state only; it must not record a new Taffy measurement.
    pub(crate) fn settle_text_measure(&mut self, id: LayoutId, window: &mut Window, cx: &mut App) {
        self.observe_boundary_write(id);
        let scale = window.scale_factor();
        let Ok(layout) = self.native_layout.layout(id.into()) else { return; };
        let content = size(
            Pixels((layout.size.width - layout.padding.left - layout.padding.right
                - layout.border.left - layout.border.right).max(0.) / scale),
            Pixels((layout.size.height - layout.padding.top - layout.padding.bottom
                - layout.border.top - layout.border.bottom).max(0.) / scale),
        );
        let Some(context) = self.contexts.get_mut(node_key(id.into())) else { return; };
        if context.replayable {
            context.measure(content.map(Some), content.map(AvailableSpace::Definite), scale, window, cx);
        }
    }

    /// Rebuild a retained subtree in its already allocated parent slot.
    /// Adapted from GPUI Fast's relayout_in_place (fd15f82), Apache-2.0.
    /// A paint-only rebuild need not invoke Taffy at all.
    pub(crate) fn relayout_retained_root(
        &mut self,
        id: LayoutId,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.observe_boundary_write(id);
        self.replay_pending_measures(window, cx);
        if !self.native_layout.dirty(id.into()).expect(EXPECT_MESSAGE)
            && !self.native_layout.is_robbed(id.into())
        {
            return false;
        }

        let placement = *self.native_layout.layout(id.into()).expect(EXPECT_MESSAGE);
        self.layout_box(id, placement.size, available_space, window, cx);
        true
    }

    fn layout_box(&mut self, id: LayoutId, bounds: taffy::Size<f32>,
        available_space: Size<AvailableSpace>, window: &mut Window, cx: &mut App,
    ) {
        let placement = *self.native_layout.layout(id.into()).expect(EXPECT_MESSAGE);
        let original = self.native_layout.style(id.into()).expect(EXPECT_MESSAGE).clone();
        let mut held = original.clone();
        // Retain the actual device-pixel border box, including a size assigned
        // by flex/grid stretch rather than the subtree's intrinsic size.
        held.size = taffy::geometry::Size {
            width: taffy::style::Dimension::length(bounds.width),
            height: taffy::style::Dimension::length(bounds.height),
        };
        held.min_size = taffy::geometry::Size {
            width: taffy::style::LengthPercentageAuto::length(bounds.width),
            height: taffy::style::LengthPercentageAuto::length(bounds.height),
        };
        held.max_size = held.min_size;
        held.box_sizing = taffy::style::BoxSizing::BorderBox;
        self.native_layout.set_style(id.into(), held).expect(EXPECT_MESSAGE);
        self.compute_layout(id, available_space, window, cx);
        self.native_layout.set_style(id.into(), original).expect(EXPECT_MESSAGE);
        self.native_layout.restore_placement(id.into(), &placement);
        self.bounds_mutations.push(BoundsMutation { id, moved: true });
        self.invalidate_changed_bounds();
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    pub fn compute_layout(
        &mut self,
        id: LayoutId,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _work = crate::window::element_work::begin_named(
            "layout_compute_setup_and_finish",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        let started_at = Instant::now();
        self.observe_boundary_write(id);
        self.roots_computed = self.roots_computed.saturating_add(1);
        self.replay_pending_measures(window, cx);
        let scale_factor = window.scale_factor();
        let constraints = (
            size(
                AvailableSpaceKey::from(available_space.width),
                AvailableSpaceKey::from(available_space.height),
            ),
            scale_factor.to_bits(),
        );
        let parent = self.native_layout.parent(id.into());
        let reusable = parent.is_none()
            && !self.native_layout.is_robbed(id.into())
            && self.root_constraints.get(&id) == Some(&constraints)
            && !self.native_layout.dirty(id.into()).expect(EXPECT_MESSAGE);
        if reusable {
            self.computed_layouts.insert(id);
            self.layout_cache_hits = self.layout_cache_hits.saturating_add(1);
            self.layout_cache_reused_roots = self.layout_cache_reused_roots.saturating_add(1);
            self.layout_time = self.layout_time.saturating_add(started_at.elapsed());
            return;
        }
        self.layout_cache_misses = self.layout_cache_misses.saturating_add(1);
        self.root_constraints.insert(id, constraints);

        // Leaving this here until we have a better instrumentation approach.
        // println!("Laying out {} children", self.count_all_children(id)?);
        // println!("Max layout depth: {}", self.max_depth(0, id)?);

        // Output the edges (branches) of the tree in Mermaid format for visualization.
        // println!("Edges:");
        // for (a, b) in self.edges(id)? {
        //     println!("N{} --> N{}", u64::from(a), u64::from(b));
        // }
        //

        self.computed_layouts.insert(id);
        // A standalone root may already have cached bounds. Observe actual
        // native writes below instead of invalidating every descendant here.

        let transform = |v: AvailableSpace| match v {
            AvailableSpace::Definite(pixels) => {
                AvailableSpace::Definite(Pixels(pixels.0 * scale_factor))
            }
            AvailableSpace::MinContent => AvailableSpace::MinContent,
            AvailableSpace::MaxContent => AvailableSpace::MaxContent,
        };
        let available_space = size(
            transform(available_space.width),
            transform(available_space.height),
        );

        let taffy_work = crate::window::element_work::begin_named(
            "taffy_compute",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.bounds_mutations.clear();
        let writes = if self.unrounded_layout_origins.is_empty() && self.absolute_layout_bounds.is_empty() {
            None
        } else {
            Some(BoundsWrites {
                origins: &self.unrounded_layout_origins,
                bounds: &self.absolute_layout_bounds,
                mutations: &mut self.bounds_mutations,
            })
        };
        let contexts = &mut self.contexts;
        self.native_layout
            .compute(
                id.into(),
                available_space.into(),
                |inputs, node_id, style| {
                    let node_context = contexts.get_mut(node_key(node_id));
                    taffy::compute_leaf_layout(
                        inputs,
                        style,
                        |_, _| 0.0,
                        |known_dimensions, available_space| {
                            let Some(node_context) = node_context else {
                                return taffy::geometry::Size::ZERO;
                            };
                            let _work = crate::window::element_work::begin_named(
                                "layout_measure_callback",
                                crate::window::element_work::ElementWorkPhase::Layout,
                            );

                            let known_dimensions = Size {
                                width: known_dimensions.width.map(|e| Pixels(e / scale_factor)),
                                height: known_dimensions.height.map(|e| Pixels(e / scale_factor)),
                            };

                            let available_space: Size<AvailableSpace> = available_space.into();
                            let untransform = |ev: AvailableSpace| match ev {
                                AvailableSpace::Definite(pixels) => {
                                    AvailableSpace::Definite(Pixels(pixels.0 / scale_factor))
                                }
                                AvailableSpace::MinContent => AvailableSpace::MinContent,
                                AvailableSpace::MaxContent => AvailableSpace::MaxContent,
                            };
                            let available_space = size(
                                untransform(available_space.width),
                                untransform(available_space.height),
                            );

                            let measured = node_context.measure(
                                known_dimensions,
                                available_space,
                                scale_factor,
                                window,
                                cx,
                            );
                            if node_context.replayable {
                                node_context.measure_log.record(known_dimensions, available_space, measured);
                            }
                            size(
                                measured.width.0 * scale_factor,
                                measured.height.0 * scale_factor,
                            )
                            .into()
                        },
                    )
                },
                writes,
            )
            .expect(EXPECT_MESSAGE);
        drop(taffy_work);
        self.invalidate_changed_bounds();
        if let Some(parent) = parent {
            // A standalone computation overwrites this child's parent-relative
            // placement. Invalidate only ancestor layout caches so the next
            // enclosing computation restores placement from cached measures.
            self.native_layout.mark_dirty(parent).expect(EXPECT_MESSAGE);
        }
        self.layout_time = self.layout_time.saturating_add(started_at.elapsed());
    }

    /// A cached descendant implies a cached origin for every ancestor.
    /// Removing the first cached origin also deduplicates overlapping roots.
    /// Call before structural edits, while the old descendant links exist.
    fn invalidate_origin_subtree(
        native_layout: &NativeLayoutTree,
        origins: &mut LayoutIdMap<(f32, f32)>,
        bounds: &mut LayoutIdMap<Bounds<Pixels>>,
        stack: &mut Vec<LayoutId>,
        root: LayoutId,
    ) {
        bounds.remove(&root);
        if origins.remove(&root).is_none() {
            return;
        }
        stack.clear();
        stack.extend(native_layout.child_ids(root.into()).map(LayoutId::from));
        while let Some(id) = stack.pop() {
            if origins.remove(&id).is_none() {
                continue;
            }
            bounds.remove(&id);
            stack.extend(native_layout.child_ids(id.into()).map(LayoutId::from));
        }
    }

    /// Child order alone does not change an already computed absolute
    /// origin. Only changed parent links revoke it immediately; subsequent
    /// native layout writes invalidate any actual position/size changes.
    fn invalidate_changed_child_origins(
        native_layout: &NativeLayoutTree,
        origins: &mut LayoutIdMap<(f32, f32)>,
        bounds: &mut LayoutIdMap<Bounds<Pixels>>,
        stack: &mut Vec<LayoutId>,
        parent: Option<LayoutId>,
        children: &[LayoutId],
    ) {
        if origins.is_empty() && bounds.is_empty() {
            return;
        }

        if let Some(parent) = parent {
            let old = native_layout.children(parent.into()).expect(EXPECT_MESSAGE);
            for_each_removed_child(old, LayoutId::to_taffy_slice(children), |child| {
                Self::invalidate_origin_subtree(native_layout, origins, bounds, stack, child.into());
            });
        }

        for &child in children {
            // A new parent does not have an ID yet, including when the
            // child was previously a standalone root.
            if parent.is_none() || native_layout.parent(child.into()).map(LayoutId::from) != parent {
                Self::invalidate_origin_subtree(native_layout, origins, bounds, stack, child);
            }
        }
    }

    fn invalidate_changed_bounds(&mut self) {
        if self.bounds_mutations.is_empty() { return; }
        let _work = crate::window::element_work::begin_named(
            "layout_bounds_invalidation",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        // Native writes can repeat during measurement/placement. Removing
        // origins as we visit them also deduplicates overlapping dirty roots.
        for mutation in self.bounds_mutations.drain(..) {
            if mutation.moved {
                Self::invalidate_origin_subtree(
                    &self.native_layout, &mut self.unrounded_layout_origins,
                    &mut self.absolute_layout_bounds, &mut self.layout_bounds_scratch_space,
                    mutation.id,
                );
            } else {
                self.absolute_layout_bounds.remove(&mutation.id);
            }
        }
    }

    pub(crate) fn frame_layout_time(&self) -> Duration {
        self.layout_time
    }

    /// Native geometry before device-pixel rounding. Two roots with identical
    /// rounded bounds can still round their descendants differently as a
    /// fractional origin/extent crosses a child's device-pixel boundary.
    pub(crate) fn unrounded_geometry(&mut self, id: LayoutId) -> Option<[f32; 4]> {
        let layout = *self.native_layout.layout(id.into()).ok()?;
        let (x, y) = self.unrounded_layout_origin(id);
        Some([x, y, layout.size.width, layout.size.height])
    }

    pub fn layout_bounds(&mut self, id: LayoutId, scale_factor: f32) -> Bounds<Pixels> {
        let scale_bits = scale_factor.to_bits();
        if self.bounds_scale_bits != Some(scale_bits) {
            // Native origins are device-space values. Their validity is
            // independent of the logical conversion; native geometry
            // changes at the new DPI still flow through the observer.
            self.absolute_layout_bounds.clear();
            self.bounds_scale_bits = Some(scale_bits);
        }
        if let Some(layout) = self.absolute_layout_bounds.get(&id).cloned() {
            self.bounds_cache_hits = self.bounds_cache_hits.saturating_add(1);
            return layout;
        }
        self.bounds_cache_misses = self.bounds_cache_misses.saturating_add(1);

        let layout = *self.native_layout.layout(id.into()).expect(EXPECT_MESSAGE);
        let (origin_x, origin_y) = self.unrounded_layout_origin(id);
        let right = origin_x + layout.size.width;
        let bottom = origin_y + layout.size.height;
        let rounded_origin_x = origin_x.round();
        let rounded_origin_y = origin_y.round();
        let bounds = Bounds {
            origin: point(
                Pixels(rounded_origin_x / scale_factor),
                Pixels(rounded_origin_y / scale_factor),
            ),
            size: size(
                Pixels((right.round() - rounded_origin_x) / scale_factor),
                Pixels((bottom.round() - rounded_origin_y) / scale_factor),
            ),
        };
        self.absolute_layout_bounds.insert(id, bounds);

        bounds
    }

    fn unrounded_layout_origin(&mut self, id: LayoutId) -> (f32, f32) {
        if let Some(origin) = self.unrounded_layout_origins.get(&id).copied() {
            return origin;
        }

        let layout = self.native_layout.layout(id.into()).expect(EXPECT_MESSAGE);
        let mut origin = (layout.location.x, layout.location.y);
        if let Some(parent_id) = self.native_layout.parent(id.0) {
            let parent_origin = self.unrounded_layout_origin(parent_id.into());
            origin.0 += parent_origin.0;
            origin.1 += parent_origin.1;
        }
        self.unrounded_layout_origins.insert(id, origin);
        origin
    }

    /// Forward percentage sizing through an explicitly marked auto-sized
    /// wrapper. The child style is already owned by Taffy: inspect its native
    /// dimensions directly instead of recording a second logical style per node.
    fn normalize_percentage_passthrough(
        &mut self,
        wrapper: &mut Style,
        children: &[LayoutId],
    ) {
        let child_id = children[0];
        let child = self.native_layout.style(child_id.into()).expect(EXPECT_MESSAGE);
        let width = promote_percentage_axis(&mut wrapper.size.width, child.size.width);
        let height = promote_percentage_axis(&mut wrapper.size.height, child.size.height);
        if !width && !height {
            return;
        }

        let mut native = child.clone();
        if width {
            native.size.width = taffy::style::Dimension::percent(1.0);
        }
        if height {
            native.size.height = taffy::style::Dimension::percent(1.0);
        }
        if child != &native {
            self.observe_boundary_write(child_id);
            self.native_layout.set_style_from_parent(child_id.into(), native).expect(EXPECT_MESSAGE);
            self.layout_changes = self.layout_changes.wrapping_add(1);
        }
    }

    fn hash_layout_style(
        &self,
        style: &Style,
        rem_size: Pixels,
        scale_factor: f32,
        hasher: &mut FxHasher,
    ) {
        hash_display(style.display, hasher);
        hash_overflow_point(&style.overflow, hasher);
        hash_absolute_length(style.scrollbar_width, hasher);
        hash_position(style.position, hasher);
        hash_edges_length(&style.inset, hasher);
        hash_size_length(&style.size, hasher);
        hash_size_length(&style.min_size, hasher);
        hash_size_length(&style.max_size, hasher);
        style.aspect_ratio.map(f32::to_bits).hash(hasher);
        hash_edges_length(&style.margin, hasher);
        hash_edges_definite_length(&style.padding, hasher);
        hash_edges_absolute_length(&style.border_widths, hasher);
        hash_optional_align_items(style.align_items, hasher);
        hash_optional_align_items(style.align_self, hasher);
        hash_optional_align_content(style.align_content, hasher);
        hash_optional_align_content(style.justify_content, hasher);
        hash_size_definite_length(&style.gap, hasher);
        hash_flex_direction(style.flex_direction, hasher);
        hash_flex_wrap(style.flex_wrap, hasher);
        hash_length(style.flex_basis, hasher);
        style.flex_grow.to_bits().hash(hasher);
        style.flex_shrink.to_bits().hash(hasher);
        style.grid_cols.hash(hasher);
        style.grid_rows.hash(hasher);
        style
            .grid_location
            .as_ref()
            .map(hash_grid_location)
            .hash(hasher);
        rem_size.hash(hasher);
        scale_factor.to_bits().hash(hasher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ElementId, GlobalElementId};

    fn row_id(index: usize) -> GlobalElementId {
        GlobalElementId::from_path(&[
            ElementId::from("list"),
            ElementId::named_usize("gpui::list_item", index),
            ElementId::from("leaf"),
        ])
    }

    #[test]
    fn short_sibling_request_admission_rolls_back_exact_stamps_and_keeps_tombstones() {
        let mut engine = TaffyLayoutEngine::new();
        let left_key = owner(&row_id(444));
        let right_key = owner(&row_id(445));
        let left = engine.request_layout(Some(left_key), true, Style::default(), crate::px(16.), 1., &[]);
        let right = engine.request_layout(Some(right_key), true, Style::default(), crate::px(16.), 1., &[]);
        let left_claim = LayoutClaim { key: left_key, id: left };
        let right_claim = LayoutClaim { key: right_key, id: right };
        engine.committed_claim_log = vec![Some(left_claim), None, Some(right_claim)];
        engine.claimed_key_log.clear();
        engine.claimed_this_frame = 0;
        engine.request_frame = 99;
        engine.persistent_nodes.get_mut(&left_key).unwrap().claimed_in_frame = 17;
        engine.persistent_nodes.get_mut(&right_key).unwrap().claimed_in_frame = 99;
        assert!(engine.try_keep_short_request(0..3, left).is_none()); // conflict at final claim
        assert_eq!(engine.persistent_nodes[&left_key].claimed_in_frame, 17);
        assert_eq!(engine.persistent_nodes[&right_key].claimed_in_frame, 99);
        assert!(engine.claimed_key_log.is_empty());
        assert_eq!(engine.claimed_this_frame, 0);
        engine.persistent_nodes.get_mut(&right_key).unwrap().claimed_in_frame = 31;
        let unknown = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let start = engine.claimed_key_log.len();
        assert!(engine.try_keep_short_request(0..3, unknown).is_none()); // fully seen, no root
        assert_eq!(engine.persistent_nodes[&left_key].claimed_in_frame, 17);
        assert_eq!(engine.persistent_nodes[&right_key].claimed_in_frame, 31);
        assert_eq!(engine.try_keep_short_request(0..3, right), Some(start..start+3));
        assert!(engine.claimed_key_log[start+1].is_none());
        assert_eq!(engine.claimed_this_frame, 2);
    }

    fn list_id() -> GlobalElementId {
        GlobalElementId::from_path(&[ElementId::from("list")])
    }

    fn owner(id: &GlobalElementId) -> u64 {
        crate::fast::layout_key::key_for_path(id.0.as_ref())
    }

    #[test]
    fn measure_log_keeps_distinct_constraints_and_rejects_conflicts() {
        let mut log = MeasureLog::default();
        let known = Size::default();
        let available = crate::size(AvailableSpace::MinContent, AvailableSpace::MinContent);
        let measured = crate::size(crate::px(20.), crate::px(10.));
        log.record(known, available, measured);
        log.record(known, available, measured);
        assert_eq!(log.entries().len(), 1);
        let second = crate::size(AvailableSpace::Definite(crate::px(30.)), AvailableSpace::MinContent);
        log.record(known, second, measured);
        assert_eq!(log.entries().len(), 2);
        log.record(known, available, measured);
        assert_eq!(log.entries()[1].1, available);
        log.record(known, available, crate::size(crate::px(20.), crate::px(12.)));
        assert!(matches!(log, MeasureLog::Invalid));
    }

    #[test]
    fn detached_boundary_commit_preserves_old_claim_coordinates_and_native_ids() {
        let mut engine = TaffyLayoutEngine::new();
        let list = list_id();
        let exit = row_id(1);
        let keep = row_id(2);
        let enter = row_id(3);
        let root = engine.request_layout(Some(owner(&list)), false, Style::default(), crate::px(16.), 1., &[]);
        let leaving = engine.request_layout(Some(owner(&exit)), true, Style::default(), crate::px(16.), 1., &[]);
        let kept = engine.request_layout(Some(owner(&keep)), true, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        let before = engine.committed_claim_log.clone();
        let retired = LayoutClaimBlocks::prepaint(1..2);
        assert!(engine.begin_detached_boundary(&[(leaving, retired.clone()), (leaving, retired.clone())]).is_none());
        assert_eq!(engine.begin_detached_boundary(&[(leaving, retired)]), Some(3));
        let entering = engine.request_layout(Some(owner(&enter)), true, Style::default(), crate::px(16.), 1., &[]);
        assert_eq!(engine.committed_claim_log, before);
        let (captured_root, local) = engine.capture_detached_row_range(0..1).unwrap();
        assert_eq!(captured_root, entering);
        let entering_claims = engine.detached_boundary_row_claims(entering, &local).unwrap();
        assert_eq!(entering_claims.prepaint_blocks(), &[3..4]);
        let mut enclosing = LayoutClaimBlocks::request(0..1);
        enclosing.push_prepaint(1..3);
        let (retired, entered) = engine.detached_boundary_claim_domain().unwrap();
        let projected = engine.detached_boundary_ancestor_claims(&enclosing, retired, &[entered.clone()]).unwrap();
        assert_eq!(projected.request_blocks(), &[0..1]);
        assert_eq!(projected.prepaint_blocks(), &[2..4]);
        assert!(projected.covers(&entering_claims));
        assert!(engine.detached_boundary_ancestor_claims(
            &LayoutClaimBlocks::prepaint(2..3), retired, &[entered],
        ).is_none());
        engine.commit_detached_boundary().unwrap();
        assert_eq!(engine.committed_claim_log.len(), 4);
        assert_eq!(engine.committed_claim_log[0], before[0]);
        assert!(engine.committed_claim_log[1].is_none());
        assert_eq!(engine.committed_claim_log[2], before[2]);
        assert_eq!(engine.committed_claim_log[3].unwrap().id, entering);
        assert_eq!(engine.persistent_nodes[&owner(&list)].id, root);
        assert_eq!(engine.persistent_nodes[&owner(&keep)].id, kept);
        assert!(!engine.persistent_nodes.contains_key(&owner(&exit)));
        assert_eq!(engine.claimed_this_frame, 0);
        let epoch = engine.request_frame;
        let kept_stamp = engine.persistent_nodes[&owner(&keep)].claimed_in_frame;
        // Reverse scroll must be able to recreate the retired key while
        // retaining both the enclosing layout and the other row.
        assert_eq!(engine.begin_detached_boundary(&[(entering, entering_claims)]), Some(4));
        let returning = engine.request_layout(Some(owner(&exit)), true, Style::default(), crate::px(16.), 1., &[]);
        assert_ne!(returning, leaving);
        engine.commit_detached_boundary().unwrap();
        assert_eq!(engine.request_frame, epoch);
        assert_eq!(engine.persistent_nodes[&owner(&keep)].claimed_in_frame, kept_stamp);
        assert!(!engine.persistent_nodes.contains_key(&owner(&enter)));
        assert_eq!(engine.detached_claim_proof, Some((epoch, engine.layout_changes)));
        assert!(engine.committed_claim_log[3].is_none());
        assert_eq!(engine.committed_claim_log[4].unwrap().id, returning);
        assert!(engine.try_keep_retained(&LayoutClaimBlocks::request(0..1), root).is_some());
        assert!(engine.try_keep_detached_row_claims(&LayoutClaimBlocks::prepaint(2..3), kept).is_some());
        assert!(engine.try_keep_detached_row_claims(&LayoutClaimBlocks::prepaint(4..5), returning).is_some());
    }

    #[test]
    fn detached_boundary_ancestors_claim_only_their_independent_domains() {
        let mut engine = TaffyLayoutEngine::new();
        let left = engine.request_layout(Some(owner(&row_id(1))), true, Style::default(), crate::px(16.), 1., &[]);
        let right = engine.request_layout(Some(owner(&row_id(2))), true, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        assert_eq!(engine.begin_detached_boundary(&[
            (left, LayoutClaimBlocks::prepaint(0..1)),
            (right, LayoutClaimBlocks::prepaint(1..2)),
        ]), Some(2));
        let new_left = engine.request_layout(Some(owner(&row_id(3))), true, Style::default(), crate::px(16.), 1., &[]);
        let new_right = engine.request_layout(Some(owner(&row_id(4))), true, Style::default(), crate::px(16.), 1., &[]);
        let left_claims = LayoutClaimBlocks::prepaint(0..1);
        let right_claims = LayoutClaimBlocks::prepaint(1..2);
        let a = engine.detached_boundary_ancestor_claims(&left_claims, &[0..1], &[0..1]).unwrap();
        let b = engine.detached_boundary_ancestor_claims(&right_claims, &[1..2], &[1..2]).unwrap();
        assert_eq!(a.prepaint_blocks(), &[2..3]);
        assert_eq!(b.prepaint_blocks(), &[3..4]);
        let (all, entered) = engine.detached_boundary_claim_domain().unwrap();
        let common = LayoutClaimBlocks::prepaint(0..2);
        let both = engine.detached_boundary_ancestor_claims(&common, all, &[entered]).unwrap();
        assert_eq!(both.prepaint_blocks(), &[2..4]);
        assert!(engine.detached_boundary_ancestor_claims(&common, &[0..1], &[0..1]).is_none());
        assert!(engine.detached_boundary_ancestor_claims(&left_claims, &[1..2], &[0..1]).is_none());
        assert!(engine.detached_boundary_ancestor_claims(&left_claims, &[0..2], &[0..1]).is_none());
        assert!(engine.detached_boundary_ancestor_claims(&left_claims, &[0..1], &[0..2, 1..2]).is_none());
        assert!(engine.detached_boundary_ancestor_claims(&left_claims, &[0..1], &[2..3]).is_none());
        engine.commit_detached_boundary().unwrap();
        assert_eq!(engine.committed_claim_log[2].unwrap().id, new_left);
        assert_eq!(engine.committed_claim_log[3].unwrap().id, new_right);
    }

    #[test]
    fn detached_boundary_cancel_removes_only_new_nodes_and_rejects_colliding_keys() {
        let mut engine = TaffyLayoutEngine::new();
        let key = row_id(1);
        let root = engine.request_layout(Some(owner(&key)), true, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        let before = engine.committed_claim_log.clone();
        let epoch = engine.request_frame;
        assert_eq!(engine.begin_detached_boundary(&[]), Some(1));
        let child = engine.request_layout(Some(owner(&row_id(2))), true, Style::default(), crate::px(16.), 1., &[]);
        let parent = engine.request_layout(Some(owner(&row_id(3))), true, Style::default(), crate::px(16.), 1., &[child]);
        let duplicate = engine.request_layout(Some(owner(&key)), true, Style::default(), crate::px(16.), 1., &[]);
        assert_ne!(duplicate, root);
        assert_ne!(parent, root);
        assert!(engine.commit_detached_boundary().is_none());
        assert!(engine.cancel_detached_boundary());
        assert_eq!(engine.request_frame, epoch);
        assert_eq!(engine.committed_claim_log, before);
        assert_eq!(engine.native_layout.total_node_count(), 1);
        assert_eq!(engine.persistent_nodes[&owner(&key)].id, root);
        assert!(engine.try_keep_detached_row_claims(&LayoutClaimBlocks::prepaint(0..1), root).is_some());
    }

    #[test]
    fn detached_boundary_reclaims_only_isolated_offscreen_leaf_keys() {
        let mut engine = TaffyLayoutEngine::new();
        let stable_key = owner(&list_id());
        let returning_key = owner(&row_id(1));
        let cancelled_key = owner(&row_id(2));
        let old = engine.request_layout(Some(returning_key), true, Style::default(), crate::px(16.), 1., &[]);
        let cancelled = engine.request_layout(Some(cancelled_key), true, Style::default(), crate::px(16.), 1., &[]);
        let stable = engine.request_layout(Some(stable_key), false, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        assert_eq!(engine.request_layout(Some(stable_key), false, Style::default(), crate::px(16.), 1., &[]), stable);
        engine.clear();
        assert!(engine.persistent_nodes[&returning_key].offscreen);
        assert!(engine.persistent_nodes[&cancelled_key].offscreen);
        let committed = engine.committed_claim_log.clone();
        let epoch = engine.request_frame;
        assert_eq!(engine.begin_detached_boundary(&[]), Some(1));
        let candidate = engine.request_layout(Some(cancelled_key), true, Style::default(), crate::px(16.), 1., &[]);
        assert_ne!(candidate, cancelled);
        assert_eq!(engine.claim_log_len(), 1);
        assert!(engine.capture_detached_row_range(0..1).is_some());
        assert!(engine.cancel_detached_boundary());
        assert!(!engine.persistent_nodes.contains_key(&cancelled_key));
        assert_eq!(engine.committed_claim_log, committed);
        assert_eq!(engine.request_frame, epoch);
        assert_eq!(engine.persistent_nodes[&stable_key].id, stable);
        assert_eq!(engine.begin_detached_boundary(&[]), Some(1));
        let entering = engine.request_layout(Some(returning_key), true, Style::default(), crate::px(16.), 1., &[]);
        assert_ne!(entering, old);
        let (root, local) = engine.capture_detached_row_range(0..1).unwrap();
        assert_eq!(root, entering);
        let claims = engine.detached_boundary_row_claims(root, &local).unwrap();
        assert_eq!(claims.prepaint_blocks(), &[1..2]);
        engine.commit_detached_boundary().unwrap();
        assert_eq!(engine.request_frame, epoch);
        assert_eq!(engine.committed_claim_log[0], committed[0]);
        assert_eq!(engine.committed_claim_log[1].unwrap().id, entering);
        assert_eq!(engine.persistent_nodes[&stable_key].id, stable);
        assert_eq!(engine.native_layout.total_node_count(), 2);
        assert!(engine.try_keep_retained(&LayoutClaimBlocks::request(0..1), stable).is_some());
        assert!(engine.try_keep_detached_row_claims(&claims, entering).is_some());
    }

    #[test]
    fn detached_boundary_rejects_connected_offscreen_keys_without_mutation() {
        let mut engine = TaffyLayoutEngine::new();
        let child_key = owner(&row_id(1));
        let parent_key = owner(&row_id(2));
        let stable_key = owner(&list_id());
        let child = engine.request_layout(Some(child_key), true, Style::default(), crate::px(16.), 1., &[]);
        let parent = engine.request_layout(Some(parent_key), true, Style::default(), crate::px(16.), 1., &[child]);
        let stable = engine.request_layout(Some(stable_key), false, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        assert_eq!(engine.request_layout(Some(stable_key), false, Style::default(), crate::px(16.), 1., &[]), stable);
        engine.clear();
        assert!(engine.persistent_nodes[&child_key].offscreen);
        assert!(engine.persistent_nodes[&parent_key].offscreen);
        assert_eq!(engine.layout_parent(child), Some(parent));
        let committed = engine.committed_claim_log.clone();
        engine.begin_detached_boundary(&[]).unwrap();
        engine.request_layout(Some(child_key), true, Style::default(), crate::px(16.), 1., &[]);
        engine.request_layout(Some(parent_key), true, Style::default(), crate::px(16.), 1., &[]);
        assert_eq!(engine.claim_log_len(), 0);
        assert!(engine.commit_detached_boundary().is_none());
        assert!(engine.cancel_detached_boundary());
        assert_eq!(engine.committed_claim_log, committed);
        assert_eq!(engine.persistent_nodes[&child_key].id, child);
        assert_eq!(engine.persistent_nodes[&parent_key].id, parent);
        assert_eq!(engine.layout_parent(child), Some(parent));
        assert_eq!(engine.native_layout.total_node_count(), 3);
    }

    #[test]
    fn detached_boundary_external_edge_forces_native_recovery() {
        let mut engine = TaffyLayoutEngine::new();
        let child = engine.request_layout(Some(owner(&row_id(1))), true, Style::default(), crate::px(16.), 1., &[]);
        let root = engine.request_layout(Some(owner(&row_id(2))), true, Style::default(), crate::px(16.), 1., &[child]);
        engine.clear();
        assert_eq!(engine.begin_detached_boundary(&[]), Some(2));
        engine.request_layout(Some(owner(&row_id(3))), true, Style::default(), crate::px(16.), 1., &[child]);
        assert!(engine.commit_detached_boundary().is_none());
        assert!(!engine.cancel_detached_boundary());
        assert_eq!(engine.native_layout.total_node_count(), 0);
        assert!(engine.try_keep_detached_row_claims(&LayoutClaimBlocks::prepaint(0..2), root).is_none());
    }

    #[test]
    fn detached_row_claims_keep_native_subtree_without_claiming_unrelated_nodes() {
        let mut engine = TaffyLayoutEngine::new();
        let child_key = row_id(1);
        let root_key = row_id(2);
        let unrelated_key = list_id();
        let child = engine.request_layout(Some(owner(&child_key)), true, Style::default(), crate::px(16.), 1., &[]);
        let root = engine.request_layout(Some(owner(&root_key)), true, Style::default(), crate::px(16.), 1., &[child]);
        let unrelated = engine.request_layout(Some(owner(&unrelated_key)), false, Style::default(), crate::px(16.), 1., &[]);
        let claims = engine.capture_detached_row_claims(0..2, root).unwrap();
        assert!(engine.capture_detached_row_claims(1..2, root).is_none());
        assert!(engine.capture_detached_row_claims(0..3, root).is_none());
        assert!(engine.capture_detached_row_claims(0..1, child).is_none());
        assert!(engine.capture_detached_row_claims(2..3, unrelated).is_none());
        engine.clear();
        let kept = engine.try_keep_detached_row_claims(&claims, root).unwrap();
        assert_eq!(engine.claimed_this_frame, 2);
        assert_eq!(kept.prepaint_blocks(), &[0..2]);
        assert!(engine.try_keep_detached_row_claims(&claims, root).is_none());
        engine.release_kept(&kept);
        assert_eq!(engine.claimed_this_frame, 0);
        engine.abort_frame();
        assert!(engine.try_keep_detached_row_claims(&claims, root).is_none());
    }

    #[test]
    fn subtree_claims_nest_and_rollback_atomically() {
        let mut engine = TaffyLayoutEngine::new();
        let root = list_id();
        let row = row_id(2);
        let first = engine.request_layout(Some(owner(&root)), false, Style::default(), crate::px(16.), 1., &[]);
        let start = engine.claim_log_len();
        engine.request_layout(Some(owner(&row)), false, Style::default(), crate::px(16.), 1., &[]);
        let end = engine.claim_log_len();
        let mut claims = LayoutClaimBlocks::request(0..start);
        claims.push_prepaint(start..end);
        assert_eq!(end, 2);
        engine.clear();

        assert!(engine.try_keep_retained(&LayoutClaimBlocks::request(0..end+1), first).is_none());
        assert_eq!(engine.claimed_this_frame, 0);
        let kept = engine.try_keep_retained(&claims, first).unwrap();
        assert!(engine.try_keep_retained(&claims, first).is_none());
        assert_eq!(engine.claimed_this_frame, 2);
        engine.release_kept(&kept);
        assert_eq!(engine.claimed_this_frame, 0);
        assert!(engine.claimed_key_log.iter().all(Option::is_none));
        assert_eq!(engine.request_layout(Some(owner(&root)), false, Style::default(), crate::px(16.), 1., &[]), first);
        assert!(engine.try_keep_retained(&claims, first).is_none());
        assert_eq!(engine.claimed_this_frame, 1);
    }

    #[test]
    fn gap_claim_keeps_only_native_prefix_and_suffix() {
        let mut engine = TaffyLayoutEngine::new();
        let gap_owner = row_id(2);
        let root_owner = list_id();
        let gap = engine.request_layout(Some(owner(&gap_owner)), false, Style::default(), crate::px(16.), 1., &[]);
        let root = engine.request_layout(Some(owner(&root_owner)), false, Style::default(), crate::px(16.), 1., &[gap]);
        engine.clear();
        let anchor = LayoutClaimBlocks::request(0..2);
        let gap_span = LayoutClaimBlocks::request(0..1);
        let stamp = engine.splice_layout_stamp();
        let (kept, _) = engine.try_keep_around_gaps(&anchor, &[(gap_span, gap)], root).unwrap();
        assert_eq!(engine.claimed_this_frame, 1);
        assert_eq!(engine.request_layout(Some(owner(&gap_owner)), false, Style::default(), crate::px(16.), 1., &[]), gap);
        assert_eq!(engine.splice_layout_stamp(), stamp);
        engine.release_kept(&kept);
        assert_eq!(engine.claimed_this_frame, 1);
        assert_eq!(engine.request_layout(Some(owner(&root_owner)), false, Style::default(), crate::px(16.), 1., &[gap]), root);
    }

    #[test]
    fn subtree_claim_refuses_robbed_layout_nodes() {
        let mut engine = TaffyLayoutEngine::new();
        let root = list_id();
        let start = engine.claim_log_len();
        let rem = crate::px(16.);
        let child = engine.request_layout(Some(57), false, Style::default(), rem, 1., &[]);
        let id = engine.request_layout(Some(owner(&root)), false, Style::default(), rem, 1., &[child]);
        let claims = LayoutClaimBlocks::request(start..engine.claim_log_len());
        engine.clear();
        let new_parent = engine.request_layout(Some(58), false, Style::default(), rem, 1., &[child]);
        assert_ne!(new_parent, id);
        assert!(engine.native_layout.is_robbed(id.into()));
        assert!(engine.try_keep_retained(&claims, id).is_none());
        assert_eq!(engine.claimed_this_frame, 1);
        assert_eq!(engine.request_layout(Some(owner(&root)), false, Style::default(), rem, 1., &[]), id);
        assert!(!engine.native_layout.is_robbed(id.into()));
    }

    #[test]
    fn interaction_flags_do_not_change_native_style_fingerprint() {
        let engine = TaffyLayoutEngine::new();
        let original = Style::default();
        let mut changed = original.clone();
        changed.allow_concurrent_scroll = !original.allow_concurrent_scroll;
        changed.restrict_scroll_to_axis = !original.restrict_scroll_to_axis;
        changed.percentage_passthrough = !original.percentage_passthrough;
        let fingerprint = |style: &Style| {
            let mut hasher = FxHasher::default();
            engine.hash_layout_style(style, crate::px(16.), 1., &mut hasher);
            hasher.finish()
        };
        assert_eq!(fingerprint(&original), fingerprint(&changed));
        assert_eq!(original.to_taffy(crate::px(16.), 1.), changed.to_taffy(crate::px(16.), 1.));
    }

    #[test]
    fn default_intrinsic_text_style_matches_general_layout_across_rem_and_dpi() {
        let mut engine = TaffyLayoutEngine::new();
        let fast_key = owner(&row_id(0));
        let reference_key = owner(&row_id(1));
        let mut ids = None;
        for (rem_size, scale_factor, width) in [(16., 1., 20.), (16., 1., 23.), (19., 1.25, 19.), (12., 2., 30.), (16., 1., 20.)] {
            let measured = crate::size(crate::px(width), crate::px(13.));
            let rem_size = crate::px(rem_size);
            let fast = engine.request_intrinsic_text_size(Some(fast_key), false, rem_size, scale_factor, measured);
            let reference = engine.request_size_layout(
                Some(reference_key), false, Style::default(), rem_size, scale_factor,
                SizeMeasurement::Intrinsic(measured),
            );
            assert_eq!(engine.native_layout.style(fast.into()), engine.native_layout.style(reference.into()));
            assert_eq!(engine.persistent_nodes[&fast_key].style_fingerprint,
                engine.persistent_nodes[&reference_key].style_fingerprint);
            assert!(engine.has_measure_context(fast));
            assert!(engine.has_measure_context(reference));
            if let Some(prior) = ids { assert_eq!((fast, reference), prior); }
            ids = Some((fast, reference));
            engine.clear();
        }
    }

    #[test]
    fn measurement_context_follows_native_node_lifetime() {
        let mut engine = TaffyLayoutEngine::new();
        let key = owner(&list_id());
        let measured = engine.request_size_layout(
            Some(key), false, Style::default(), crate::px(16.), 1.,
            SizeMeasurement::Intrinsic(crate::size(crate::px(20.), crate::px(10.))),
        );
        assert!(engine.contexts.get(node_key(measured.into())).is_some());
        engine.clear();

        let plain = engine.request_layout(
            Some(key), false, Style::default(), crate::px(16.), 1., &[],
        );
        assert_eq!(plain, measured);
        assert!(engine.contexts.get(node_key(plain.into())).is_none());
        engine.clear();

        let measured = engine.request_size_layout(
            Some(key), false, Style::default(), crate::px(16.), 1.,
            SizeMeasurement::Intrinsic(crate::size(crate::px(30.), crate::px(10.))),
        );
        assert_eq!(plain, measured);
        assert!(engine.contexts.get(node_key(measured.into())).is_some());
        engine.clear();
        engine.clear();
        assert!(engine.contexts.get(node_key(measured.into())).is_none());
        assert!(engine.contexts.is_empty());
    }

    #[test]
    fn duplicate_fast_layout_keys_use_a_transient_node() {
        let mut engine = TaffyLayoutEngine::new();
        let key = owner(&list_id());
        let first = engine.request_layout(
            Some(key), false, Style::default(), crate::px(16.), 1., &[],
        );
        let duplicate = engine.request_layout(
            Some(key), false, Style::default(), crate::px(16.), 1., &[],
        );
        assert_ne!(first, duplicate);
        assert_eq!(engine.persistent_nodes.len(), 1);
        assert_eq!(engine.transient_count(), 1);
        engine.clear();
        assert_eq!(engine.native_layout.total_node_count(), 1);
    }

    #[test]
    fn reparenting_marks_previous_parent_robbed() {
        let mut engine = TaffyLayoutEngine::new();
        let child = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let old = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[child]);
        let ancestor = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[old]);
        let next = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[child]);
        assert_eq!(engine.native_layout.parent(child.into()), Some(next.into()));
        assert_eq!(engine.native_layout.child_count(old.into()), 0);
        assert!(engine.native_layout.is_robbed(old.into()));
        assert!(engine.native_layout.dirty(old.into()).unwrap());
        assert!(engine.native_layout.dirty(ancestor.into()).unwrap());
        engine.clear();
        assert!(!engine.native_layout.is_robbed(old.into()));
    }

    #[test]
    fn reparenting_and_removal_preserve_unrelated_absolute_bounds() {
        let mut engine = TaffyLayoutEngine::new();
        let leaf = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let branch = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[leaf]);
        let sibling = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let old_parent = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[branch, sibling]);

        // Seed real cache entries through the normal lookup (the native
        // uncomputed layouts have their initial geometry).
        engine.layout_bounds(leaf, 1.);
        let sibling_bounds = engine.layout_bounds(sibling, 1.);
        assert!(engine.unrounded_layout_origins.get(&old_parent).is_some());
        let new_parent = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[branch]);
        assert!(engine.unrounded_layout_origins.get(&branch).is_none());
        assert!(engine.absolute_layout_bounds.get(&leaf).is_none());
        assert_eq!(engine.absolute_layout_bounds.get(&sibling), Some(&sibling_bounds));

        engine.layout_bounds(leaf, 1.);
        engine.remove_native_node(new_parent);
        assert!(engine.unrounded_layout_origins.get(&branch).is_none());
        assert!(engine.absolute_layout_bounds.get(&leaf).is_none());
        assert_eq!(engine.absolute_layout_bounds.get(&sibling), Some(&sibling_bounds));
    }

    #[test]
    fn child_order_change_keeps_origins_until_native_layout_changes() {
        let mut engine = TaffyLayoutEngine::new();
        let first = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let second = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        let parent = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[first, second]);
        engine.layout_bounds(first, 1.);
        engine.layout_bounds(second, 1.);
        TaffyLayoutEngine::invalidate_changed_child_origins(
            &engine.native_layout, &mut engine.unrounded_layout_origins,
            &mut engine.absolute_layout_bounds, &mut engine.layout_bounds_scratch_space,
            Some(parent), &[second, first],
        );
        assert!(engine.absolute_layout_bounds.get(&first).is_some());
        assert!(engine.absolute_layout_bounds.get(&second).is_some());
        TaffyLayoutEngine::invalidate_changed_child_origins(
            &engine.native_layout, &mut engine.unrounded_layout_origins,
            &mut engine.absolute_layout_bounds, &mut engine.layout_bounds_scratch_space,
            Some(parent), &[second],
        );
        assert!(engine.absolute_layout_bounds.get(&first).is_none());
        assert!(engine.absolute_layout_bounds.get(&second).is_some());
    }


    #[test]
    fn large_sibling_edits_invalidate_only_detached_child_origins() {
        let mut engine = TaffyLayoutEngine::new();
        let children = (0..128)
            .map(|_| engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]))
            .collect::<Vec<_>>();
        let parent = engine.request_layout(
            None, false, Style::default(), crate::px(16.), 1., &children,
        );
        for &child in &children {
            engine.layout_bounds(child, 1.);
        }

        let mut reordered = children.clone();
        reordered.swap(63, 64);
        TaffyLayoutEngine::invalidate_changed_child_origins(
            &engine.native_layout, &mut engine.unrounded_layout_origins,
            &mut engine.absolute_layout_bounds, &mut engine.layout_bounds_scratch_space,
            Some(parent), &reordered,
        );
        assert!(children.iter().all(|child| engine.absolute_layout_bounds.get(child).is_some()));

        let removed = reordered.remove(63);
        TaffyLayoutEngine::invalidate_changed_child_origins(
            &engine.native_layout, &mut engine.unrounded_layout_origins,
            &mut engine.absolute_layout_bounds, &mut engine.layout_bounds_scratch_space,
            Some(parent), &reordered,
        );
        assert!(engine.absolute_layout_bounds.get(&removed).is_none());
        assert!(reordered.iter().all(|child| engine.absolute_layout_bounds.get(child).is_some()));

        let new_child = engine.request_layout(None, false, Style::default(), crate::px(16.), 1., &[]);
        engine.layout_bounds(new_child, 1.);
        reordered.push(new_child);
        TaffyLayoutEngine::invalidate_changed_child_origins(
            &engine.native_layout, &mut engine.unrounded_layout_origins,
            &mut engine.absolute_layout_bounds, &mut engine.layout_bounds_scratch_space,
            Some(parent), &reordered,
        );
        assert!(engine.absolute_layout_bounds.get(&new_child).is_none());
        assert!(reordered[..reordered.len() - 1].iter()
            .all(|child| engine.absolute_layout_bounds.get(child).is_some()));
    }

    #[test]
    fn pressure_retirement_invalidates_detached_child_not_clean_sibling() {
        let mut engine = TaffyLayoutEngine::new();
        let leaf_key = owner(&row_id(1));
        let branch_key = owner(&row_id(2));
        let sibling_key = owner(&row_id(3));
        let root_key = owner(&list_id());
        let leaf = engine.request_layout(Some(leaf_key), true, Style::default(), crate::px(16.), 1., &[]);
        let branch = engine.request_layout(Some(branch_key), true, Style::default(), crate::px(16.), 1., &[leaf]);
        let sibling = engine.request_layout(Some(sibling_key), true, Style::default(), crate::px(16.), 1., &[]);
        let root = engine.request_layout(Some(root_key), false, Style::default(), crate::px(16.), 1., &[branch, sibling]);
        engine.layout_bounds(leaf, 1.);
        let sibling_bounds = engine.layout_bounds(sibling, 1.);
        engine.persistent_nodes.get_mut(&branch_key).unwrap().offscreen = true;

        engine.trim_retained_capacity(GpuiMemoryTrimLevel::Aggressive);

        assert!(!engine.persistent_nodes.contains_key(&branch_key));
        assert!(engine.persistent_nodes.contains_key(&leaf_key));
        assert!(engine.unrounded_layout_origins.get(&leaf).is_none());
        assert!(engine.absolute_layout_bounds.get(&leaf).is_none());
        assert_eq!(engine.absolute_layout_bounds.get(&sibling), Some(&sibling_bounds));
        assert!(engine.native_layout.is_robbed(root.into()));
    }

    #[test]
    fn offscreen_rows_reuse_layout_and_expire_on_trim() {
        let mut engine = TaffyLayoutEngine::new();
        let row = row_id(7);
        let first = engine.request_layout(Some(owner(&row)), true, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        engine.clear();
        assert_eq!(engine.native_layout.total_node_count(), 1);
        let again = engine.request_layout(Some(owner(&row)), true, Style::default(), crate::px(16.), 1., &[]);
        assert_eq!(again, first);
        engine.clear();
        engine.clear();
        engine.trim_retained_capacity(GpuiMemoryTrimLevel::Aggressive);
        assert_eq!(engine.native_layout.total_node_count(), 0);
    }

    #[test]
    fn offscreen_rows_expire_and_abort_discards_speculative_nodes() {
        let mut engine = TaffyLayoutEngine::new();
        let row = row_id(1);
        engine.request_layout(Some(owner(&row)), true, Style::default(), crate::px(16.), 1., &[]);
        engine.clear();
        for _ in 0..ROW_NODE_LINGER_FRAMES {
            engine.clear();
        }
        assert_eq!(engine.native_layout.total_node_count(), 0);
        let start = engine.claim_log_len();
        let id = engine.request_layout(Some(owner(&row)), true, Style::default(), crate::px(16.), 1., &[]);
        let claims = LayoutClaimBlocks::request(start..engine.claim_log_len());
        engine.abort_frame();
        assert_eq!(engine.native_layout.total_node_count(), 0);
        assert!(engine.try_keep_retained(&claims, id).is_none());
        let new = engine.request_layout(Some(owner(&row)), true, Style::default(), crate::px(16.), 1., &[]);
        assert_ne!(id, new);
    }

    #[test]
    fn offscreen_budget_keeps_youngest_age_buckets() {
        let mut by_age = [0; ROW_NODE_LINGER_FRAMES];
        by_age[1] = 4000;
        by_age[2] = 4000;
        assert_eq!(row_linger_limit(&by_age, ROW_NODE_LINGER_MAX), ROW_NODE_LINGER_FRAMES);
        by_age[3] = 500;
        assert_eq!(row_linger_limit(&by_age, ROW_NODE_LINGER_MAX), 3);
        by_age[1] = ROW_NODE_LINGER_MAX + 1;
        assert_eq!(row_linger_limit(&by_age, ROW_NODE_LINGER_MAX), 1);
    }

    #[test]
    fn row_linger_budget_scales_with_mounted_working_set() {
        assert_eq!(row_linger_budget(0), ROW_NODE_LINGER_MIN);
        assert_eq!(row_linger_budget(64), ROW_NODE_LINGER_MIN);
        assert_eq!(row_linger_budget(1024), 1024);
        assert_eq!(row_linger_budget(100_000), ROW_NODE_LINGER_MAX);
        let mut by_age = [0usize; ROW_NODE_LINGER_FRAMES];
        by_age[1] = 128;
        by_age[2] = 128;
        by_age[3] = 1;
        assert_eq!(row_linger_limit(&by_age, row_linger_budget(32)), 3);
    }

    #[test]
    fn frame_clear_releases_excess_layout_working_set_capacity() {
        let mut engine = TaffyLayoutEngine::new();
        engine.absolute_layout_bounds.reserve(4096);
        engine.root_constraints.reserve(4096);
        let bounds_capacity = engine.absolute_layout_bounds.capacity();
        let roots_capacity = engine.root_constraints.capacity();

        engine.clear();

        assert!(engine.absolute_layout_bounds.capacity() < bounds_capacity);
        assert!(engine.root_constraints.capacity() < roots_capacity);
    }

    #[test]
    fn aggressive_trim_releases_layout_high_watermark_capacity() {
        let mut engine = TaffyLayoutEngine::new();
        engine.root_constraints.reserve(4096);
        engine.absolute_layout_bounds.reserve(4096);
        let roots_capacity = engine.root_constraints.capacity();
        let bounds_capacity = engine.absolute_layout_bounds.capacity();

        engine.trim_retained_capacity(GpuiMemoryTrimLevel::Aggressive);

        assert!(engine.root_constraints.capacity() < roots_capacity);
        assert!(engine.absolute_layout_bounds.capacity() < bounds_capacity);
    }

    // Compare the retained GPUI adapter with an independently constructed
    // layout for each effective model, not merely a forced draw with the same
    // underlying native cache. Both dimensions and actual sibling origins matter.
    #[gpui::test]
    fn child_parent_cache_retained_gpui_matches_fresh_flex_and_grid(cx: &mut crate::TestAppContext) {
        #[derive(Clone, Copy)]
        struct Model {
            intrinsic: Option<(u64, f32, f32)>,
            fixed: (f32, f32),
            reversed: bool,
        }
        type Geometry = [Option<Bounds<Pixels>>; 5];
        fn sample(
            engine: &mut TaffyLayoutEngine,
            arrangement: crate::Display,
            model: Model,
            window: &mut Window,
            cx: &mut App,
        ) -> (Geometry, [Option<LayoutId>; 5]) {
            let rem = crate::px(16.);
            let scale = window.scale_factor();
            let fixed_style = |w: f32, h: f32| Style {
                size: size(crate::px(w).into(), crate::px(h).into()),
                flex_shrink: 0.,
                ..Style::default()
            };
            let container = |display| Style {
                display,
                flex_direction: crate::FlexDirection::Column,
                align_items: Some(crate::AlignItems::FlexStart),
                flex_shrink: 0.,
                ..Style::default()
            };
            let child = model.intrinsic.map(|(key, w, h)| {
                engine.request_intrinsic_text_size(
                    Some(key), true, rem, scale, size(crate::px(w), crate::px(h)),
                )
            });
            let fixed = engine.request_layout(Some(3), true, fixed_style(model.fixed.0, model.fixed.1), rem, scale, &[]);
            let footer = engine.request_layout(Some(4), true, fixed_style(11., 7.), rem, scale, &[]);
            let mut children: Vec<_> = child.into_iter().chain([fixed]).collect();
            if model.reversed { children.reverse(); }
            let branch = engine.request_layout(Some(5), true, container(arrangement), rem, scale, &children);
            let root = engine.request_layout(Some(6), false, container(crate::Display::Flex), rem, scale, &[branch, footer]);
            engine.compute_layout(root, size(AvailableSpace::MaxContent, AvailableSpace::MaxContent), window, cx);
            let ids = [Some(root), Some(branch), child, Some(fixed), Some(footer)];
            (ids.map(|id| id.map(|id| engine.layout_bounds(id, scale))), ids)
        }
        let initial = Model { intrinsic: Some((1, 20., 15.)), fixed: (13., 10.), reversed: false };
        let text_edit = Model { intrinsic: Some((1, 48., 27.)), ..initial };
        let style_edit = Model { fixed: (59., 14.), ..text_edit };
        let identity_replaced = Model { intrinsic: Some((2, 34., 12.)), ..style_edit };
        let removed = Model { intrinsic: None, ..identity_replaced };
        let reinserted = Model { intrinsic: Some((1, 44., 29.)), ..removed };
        let reordered = Model { reversed: true, ..reinserted };
        let visual = cx.add_empty_window();
        visual.update(|window, cx| {
            for arrangement in [crate::Display::Flex, crate::Display::Grid] {
                let mut persistent = TaffyLayoutEngine::new();
                let mut seen = Vec::new();
                for (step, model) in [
                    initial, text_edit, style_edit, identity_replaced, removed, reinserted, reordered, reordered,
                ].into_iter().enumerate() {
                    let (retained, ids) = sample(&mut persistent, arrangement, model, window, cx);
                    let (fresh, _) = sample(&mut TaffyLayoutEngine::new(), arrangement, model, window, cx);
                    assert_eq!(retained, fresh, "{arrangement:?} geometry stale at step {step}");
                    if let Some((baseline, previous)) = seen.last() {
                        let baseline: &Geometry = baseline;
                        let previous: &[Option<LayoutId>; 5] = previous;
                        assert_eq!(ids[0], previous[0], "root must remain persistent");
                        assert_eq!(ids[1], previous[1], "parent must remain persistent");
                        assert_eq!(ids[3], previous[3], "unchanged fixed node identity");
                        match step {
                            1 => {
                                assert_eq!(ids[2], previous[2]);
                                assert!(retained[0].unwrap().size.width > baseline[0].unwrap().size.width);
                                assert!(retained[4].unwrap().origin.y > baseline[4].unwrap().origin.y);
                            },
                            2 => {
                                assert!(retained[0].unwrap().size.width > baseline[0].unwrap().size.width);
                                assert!(retained[4].unwrap().origin.y > baseline[4].unwrap().origin.y);
                            },
                            3 => assert_ne!(ids[2], previous[2], "replacement must have a different native identity"),
                            4 => assert!(retained[4].unwrap().origin.y < baseline[4].unwrap().origin.y),
                            5 => assert!(retained[4].unwrap().origin.y > baseline[4].unwrap().origin.y),
                            6 => assert_ne!(retained[3].unwrap().origin, baseline[3].unwrap().origin),
                            7 => assert!(persistent.layout_cache_reused_roots > 0, "must actually reuse the cached root"),
                            _ => unreachable!(),
                        }
                    }
                    seen.push((retained, ids));
                    persistent.clear();
                }
            }
        });
    }

    #[test]
    fn child_parent_cache_upstream_context_topology_invalidates_auto_parent() {
        use taffy::{
            AlignItems, FlexDirection, LayoutOutput, Style as TaffyStyle, TaffyTree,
            geometry::Size as NativeSize,
        };
        let inner = TaffyStyle {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FLEX_START,
            ..TaffyStyle::default()
        };
        let mut native = TaffyTree::<NativeSize<f32>>::new();
        let leaf_style = TaffyStyle::default();
        let measured = native.new_leaf_with_context(leaf_style.clone(), NativeSize { width: 19., height: 12. }).unwrap();
        let next = native.new_leaf_with_context(leaf_style.clone(), NativeSize { width: 7., height: 8. }).unwrap();
        let branch = native.new_with_children(inner.clone(), &[measured, next]).unwrap();
        let root = native.new_with_children(inner, &[branch]).unwrap();
        let settle = |native: &mut TaffyTree<NativeSize<f32>>| {
            native.compute_layout_with_measure(root, NativeSize { width: taffy::AvailableSpace::MaxContent, height: taffy::AvailableSpace::MaxContent }, |inputs, _, context, _| {
                let size = context.unwrap();
                LayoutOutput::from_outer_size(NativeSize {
                    width: inputs.known_dimensions.width.unwrap_or(size.width),
                    height: inputs.known_dimensions.height.unwrap_or(size.height),
                })
            }).unwrap();
            let actual = native.layout(root).unwrap().size;
            let sibling_y = native.layout(next).unwrap().location.y;
            (actual.width, actual.height, sibling_y)
        };
        assert_eq!(settle(&mut native), (19., 20., 12.));
        native.set_node_context(measured, Some(NativeSize { width: 41., height: 29. })).unwrap();
        assert!(native.dirty(root).unwrap(), "upstream context-change propagation");
        assert_eq!(settle(&mut native), (41., 37., 29.));
        native.set_children(branch, &[next]).unwrap();
        assert_eq!(settle(&mut native), (7., 8., 0.));
        let substitute = native.new_leaf_with_context(leaf_style, NativeSize { width: 24., height: 13. }).unwrap();
        native.set_children(branch, &[next, substitute]).unwrap();
        assert_eq!(settle(&mut native), (24., 21., 0.));
        native.set_children(branch, &[substitute, next]).unwrap();
        assert_eq!(settle(&mut native), (24., 21., 13.));
        native.set_children(branch, &[measured, next]).unwrap();
        assert_eq!(settle(&mut native), (41., 37., 29.));
    }
}
