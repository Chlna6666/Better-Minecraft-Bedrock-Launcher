use super::state::ElementVisualTransform;
use super::*;

mod paint;
mod hitboxes;
mod input_handlers;
pub(super) use input_handlers::InputHandlerStore;
pub(super) use hitboxes::HitboxStore;
mod state_access;
pub(super) use state_access::{AccessSpan, StateAccessLog, StateBoundarySpan};
pub(super) mod native_directory;
mod mouse_listeners;
pub(crate) use mouse_listeners::MouseListenerStore;
pub(super) use mouse_listeners::{MouseIdentity, MouseSpan, ReplayMouseIdentity};
mod record_pages;
pub(crate) use record_pages::{RecordId, RecordPages, RecordSpan};
pub(super) use record_pages::RecordOwnerSplice;
mod retained_scene_index;
pub(super) use retained_scene_index::{SegmentSplice, project_retained_segment};
mod layers;
pub(crate) use layers::{LayerFrame, SceneLayers};
pub(super) use layers::{StaticPaintOrder, next_layer_id, static_scroll_raster_operation};
pub(crate) use paint::{Paint, PaintGeometry};
use retained_scene_index::Entry;

pub(crate) struct DeferredDraw {
    pub(super) current_view: EntityId,
    pub(super) priority: usize,
    pub(super) parent_node: DispatchNodeId,
    pub(super) element_prefix: Option<GlobalElementId>,
    pub(super) text_style_stack: crate::fast::text_style::TextStyleStack,
    pub(super) element_visual_transform: ElementVisualTransform,
    pub(super) content_mask_stack: Vec<ContentMask<Pixels>>,
    pub(super) visual_content_mask_stack: Vec<ContentMask<Pixels>>,
    pub(super) element: Option<AnyElement>,
    pub(super) absolute_offset: Point<Pixels>,
    pub(super) prepaint_range: Range<PrepaintStateIndex>,
    pub(super) paint_range: Range<PaintIndex>,
}

/// Production fragments own a single relative span. Synthetic unit
/// fixtures without a Scene can still exercise the ownership transaction.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum FragmentSceneSpan {
    Relative(crate::scene::RelativeSceneSpan),
    #[cfg(test)]
    Fixture(Range<usize>),
}

impl FragmentSceneSpan {
    pub(super) fn resolve(&self, scene: &Scene) -> Option<Range<usize>> {
        match self {
            Self::Relative(span) => scene.paint_operations.resolve_span(*span),
            #[cfg(test)]
            Self::Fixture(range) => Some(range.clone()),
        }
    }

    pub(super) fn capture(scene: &Scene, range: Range<usize>) -> Option<Self> {
        // A real damage fragment is nonempty. For an empty synthetic
        // checkpoint choose the preceding occurrence, not the moving end.
        scene.paint_operations.relative_span(range, crate::scene::SceneBoundaryAffinity::After)
            .map(Self::Relative)
    }
}

#[derive(Clone)]
pub(crate) struct RetainedSceneSegment {
    pub(crate) bounds: Bounds<ScaledPixels>,
    pub(super) scene_span: FragmentSceneSpan,
    pub(crate) entity_id: EntityId,
    next_for_entity: Option<RecordId>,
}

impl RetainedSceneSegment {
    pub(crate) fn from_scene(entity_id: EntityId, bounds: Bounds<ScaledPixels>, scene: &Scene, range: Range<usize>) -> Option<Self> {
        Some(Self { entity_id, bounds, scene_span: FragmentSceneSpan::capture(scene, range)?, next_for_entity: None })
    }

    pub(crate) fn scene_range(&self, scene: &Scene) -> Option<Range<usize>> {
        self.scene_span.resolve(scene)
    }

    pub(super) fn projected_span(&self, scene: &Scene, range: Range<usize>, retained: bool) -> Option<FragmentSceneSpan> {
        #[cfg(test)]
        if matches!(&self.scene_span, FragmentSceneSpan::Fixture(_)) {
            return Some(FragmentSceneSpan::Fixture(range));
        }
        if retained && self.scene_range(scene).as_ref() == Some(&range) {
            return Some(self.scene_span.clone());
        }
        FragmentSceneSpan::capture(scene, range)
    }

    #[cfg(test)]
    pub(crate) fn new(entity_id: EntityId, bounds: Bounds<ScaledPixels>, range: Range<usize>) -> Self {
        Self { entity_id, bounds, scene_span: FragmentSceneSpan::Fixture(range), next_for_entity: None }
    }
}

/// Inherited state that changes either lifecycle side effects or the pixels produced by an
/// otherwise identical retained element. Targeted reconciliation tracks the changed element path;
/// this key lets unaffected descendants/siblings prove that their logical clip, visual clip, text
/// inheritance and transforms are still identical before replaying old prepaint/paint ranges.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RetainedPaintContext {
    /// Scene primitives are already in device pixels; a DPI transition cannot replay them.
    pub(crate) device_scale_factor: f32,
    pub(crate) opacity: f32,
    pub(crate) scale: f32,
    pub(crate) translation: Point<Pixels>,
    pub(crate) element_offset: Point<Pixels>,
    pub(crate) text_raster_scale: f32,
    pub(crate) content_mask: ContentMask<Pixels>,
    pub(crate) visual_content_mask: ContentMask<Pixels>,
    pub(crate) text_style: TextStyle,
    pub(crate) rem_size: Pixels,
}

/// A scroll container's contiguous input records in the committed frame.
/// Ranges close inside-out and are ordered by end, like scene captures.
pub(super) struct LayerInput {
    pub(super) hitboxes: Range<usize>,
    viewport: Bounds<Pixels>,
    layout_owner: Option<u64>,
    /// The original scroll placement is retained only if no descendant
    /// introduced a moving clip or replayed input of unknown provenance.
    geometry: Option<ScrollInputGeometry>,
}

/// The layout owner certifies the exact hitbox span and edit interval of
/// one list. Adjacent empty ranges must not claim each other's insertions.
pub(super) struct RowInputDomain {
    pub(super) owner: u64,
    pub(super) hitboxes: Range<usize>,
    pub(super) edits: Range<usize>,
}

#[derive(Clone, Copy)]
struct ScrollInputGeometry {
    offset: Point<Pixels>,
    visual_scale: f32,
}

pub(crate) struct Frame {
    pub(crate) focus: Option<FocusId>,
    pub(crate) window_active: bool,
    // Tombstones cancel speculative layout-state replay without shifting frame ranges.
    pub(super) accessed_element_states: state_access::StateAccessLog,
    pub(crate) mouse_listeners: MouseListenerStore,
    pub(super) mounted_scroll_sources: super::scroll_dependencies::MountedSourceStorage,
    pub(super) mounted_scroll_registration: super::scroll_dependencies::MountedScrollRegistration,
    /// Whether the completed frame contains an application listener that needs every MouseMove
    /// sample, even when the hit-test result did not change. Computed once when the frame finishes
    /// so high-report-rate mice do not scan the full listener array for every hardware event.
    pub(crate) has_continuous_mouse_move_listener: bool,
    pub(crate) dispatch_tree: DispatchTree,
    pub(crate) painter: crate::scene::Painter,
    pub(super) spare_primitives: crate::scene::SparePrimitives,
    paint: Option<Arc<Paint>>,
    pub(crate) hitboxes: HitboxStore,
    pub(super) layer_inputs: Vec<LayerInput>,
    pub(super) scroll_rows: super::scroll_rows::ScrollRows,
    pub(super) scroll_views: super::scroll_views::ScrollViews,
    pub(crate) input_clip_epoch: u64,
    pub(crate) window_control_hitboxes: Vec<(WindowControlArea, Hitbox)>,
    pub(crate) deferred_draws: Vec<DeferredDraw>,
    pub(super) input_handlers: InputHandlerStore<PlatformInputHandler>,
    /// Non-cloneable IME owners moved during speculative Paint replay.
    /// Records exist only for non-empty source slots.
    pub(crate) replayed_input_handlers: Vec<(usize, usize)>,
    pub(crate) tooltip_requests: Vec<Option<TooltipRequest>>,
    pub(super) painted_tooltip: Option<(EntityId, Bounds<ScaledPixels>)>,
    pub(crate) cursor_styles: Vec<CursorStyleRequest>,
    pub(crate) retained_scene_segments: RecordPages<RetainedSceneSegment>,
    pub(super) retained_scene_index: FxHashMap<EntityId, Entry>,
    /// Sole children of plain, fixed, two-axis clips requested in this frame.
    pub(crate) isolated_columns: SmallVec<[LayoutId; 2]>,
    /// Native key lookup; ambiguous keys cannot be admitted.
    /// The actual records remain in prepaint order, with page-local identities.
    pub(super) view_positions: std::cell::OnceCell<FxHashMap<EntityId, usize>>,
    pub(crate) view_retentions: FxHashMap<u64, RecordId>,
    pub(crate) view_retention_records: RecordPages<super::view_retention::ViewRecordSlot>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) debug_bounds: FxHashMap<String, Bounds<Pixels>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) debug_bounds_records: Vec<(String, Bounds<Pixels>)>,
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) next_inspector_instance_ids: FxHashMap<Rc<crate::InspectorElementPath>, usize>,
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) inspector_hitboxes: FxHashMap<HitboxId, crate::InspectorElementId>,
    pub(crate) tab_stops: TabStopMap,
    idle_clear_frames: u16,
}

const FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER: usize = 4;
const FRAME_MIN_RETAINED_CAPACITY: usize = 32;
pub(super) const WINDOW_LIGHT_TRIM_IDLE_FRAMES: u16 = 300;
pub(super) const WINDOW_STRONG_TRIM_IDLE_FRAMES: u16 = 900;
pub(super) const DIRTY_REGION_FULL_REDRAW_RATIO: f32 = 0.6;

#[derive(Clone, Default, PartialEq)]
pub(crate) struct PrepaintStateIndex<A = usize, T = LineLayoutIndex, H = usize, D = usize> {
    pub(super) hitboxes_index: H,
    pub(super) tooltips_index: usize,
    pub(super) deferred_draws_index: usize,
    pub(super) dispatch_tree_index: D,
    pub(super) accessed_element_states_index: A,
    pub(super) line_layout_index: T,
}

impl<A, T, H, D> PrepaintStateIndex<A, T, H, D> {
    pub(super) fn with_states<B>(self, accessed_element_states_index: B) -> PrepaintStateIndex<B, T, H, D> {
        PrepaintStateIndex {
            hitboxes_index: self.hitboxes_index,
            tooltips_index: self.tooltips_index,
            deferred_draws_index: self.deferred_draws_index,
            dispatch_tree_index: self.dispatch_tree_index,
            accessed_element_states_index,
            line_layout_index: self.line_layout_index,
        }
    }
}

impl<A, T, H, D> PrepaintStateIndex<A, T, H, D> {
    pub(super) fn with_text<U>(self, line_layout_index: U) -> PrepaintStateIndex<A, U, H, D> {
        PrepaintStateIndex {
            hitboxes_index: self.hitboxes_index, tooltips_index: self.tooltips_index,
            deferred_draws_index: self.deferred_draws_index, dispatch_tree_index: self.dispatch_tree_index,
            accessed_element_states_index: self.accessed_element_states_index, line_layout_index,
        }
    }
}

impl<A, T, H, D> PrepaintStateIndex<A, T, H, D> {
    pub(super) fn with_input<I, N>(self, hitboxes_index: I, dispatch_tree_index: N) -> PrepaintStateIndex<A, T, I, N> {
        PrepaintStateIndex {
            hitboxes_index, dispatch_tree_index,
            tooltips_index: self.tooltips_index, deferred_draws_index: self.deferred_draws_index,
            accessed_element_states_index: self.accessed_element_states_index,
            line_layout_index: self.line_layout_index,
        }
    }
}

impl PrepaintStateIndex {
    pub(crate) fn rebased_from(&self, source: &Self, target: &Self) -> Option<Self> {
        Some(Self {
            hitboxes_index: rebase_index(
                self.hitboxes_index,
                source.hitboxes_index,
                target.hitboxes_index,
            )?,
            tooltips_index: rebase_index(
                self.tooltips_index,
                source.tooltips_index,
                target.tooltips_index,
            )?,
            deferred_draws_index: rebase_index(
                self.deferred_draws_index,
                source.deferred_draws_index,
                target.deferred_draws_index,
            )?,
            dispatch_tree_index: rebase_index(
                self.dispatch_tree_index,
                source.dispatch_tree_index,
                target.dispatch_tree_index,
            )?,
            accessed_element_states_index: rebase_index(
                self.accessed_element_states_index,
                source.accessed_element_states_index,
                target.accessed_element_states_index,
            )?,
            line_layout_index: self
                .line_layout_index
                .rebased_from(&source.line_layout_index, &target.line_layout_index)?,
        })
    }
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct PaintIndex<S = usize, A = usize, M = usize, L = LineLayoutIndex, I = usize> {
    pub(super) scene_index: S,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) debug_bounds_index: usize,
    pub(super) mouse_listeners_index: M,
    pub(super) input_handlers_index: I,
    pub(super) cursor_styles_index: usize,
    pub(super) window_control_hitboxes_index: usize,
    pub(super) accessed_element_states_index: A,
    pub(super) tab_handle_index: usize,
    pub(super) line_layout_index: L,
}

impl<S, A, M, L, I> PaintIndex<S, A, M, L, I> {
    /// Convert the independently owned scene and state coordinates.
    pub(super) fn with_coordinates<T, B, N>(self, scene_index: T, accessed_element_states_index: B, mouse_listeners_index: N) -> PaintIndex<T, B, N, L, I> {
        PaintIndex {
            scene_index,
            #[cfg(any(test, feature = "test-support"))]
            debug_bounds_index: self.debug_bounds_index,
            mouse_listeners_index,
            input_handlers_index: self.input_handlers_index,
            cursor_styles_index: self.cursor_styles_index,
            window_control_hitboxes_index: self.window_control_hitboxes_index,
            accessed_element_states_index,
            tab_handle_index: self.tab_handle_index,
            line_layout_index: self.line_layout_index,
        }
    }
}

impl<S, A, M, L, I> PaintIndex<S, A, M, L, I> {
    pub(super) fn with_text<U>(self, line_layout_index: U) -> PaintIndex<S, A, M, U, I> {
        PaintIndex {
            scene_index: self.scene_index,
            #[cfg(any(test, feature = "test-support"))]
            debug_bounds_index: self.debug_bounds_index,
            mouse_listeners_index: self.mouse_listeners_index, input_handlers_index: self.input_handlers_index,
            cursor_styles_index: self.cursor_styles_index, window_control_hitboxes_index: self.window_control_hitboxes_index,
            accessed_element_states_index: self.accessed_element_states_index, tab_handle_index: self.tab_handle_index,
            line_layout_index,
        }
    }
}

impl<S, A, M, L, I> PaintIndex<S, A, M, L, I> {
    pub(super) fn with_ime<U>(self, input_handlers_index: U) -> PaintIndex<S, A, M, L, U> {
        PaintIndex {
            scene_index: self.scene_index,
            #[cfg(any(test, feature = "test-support"))]
            debug_bounds_index: self.debug_bounds_index,
            mouse_listeners_index: self.mouse_listeners_index, input_handlers_index,
            cursor_styles_index: self.cursor_styles_index,
            window_control_hitboxes_index: self.window_control_hitboxes_index,
            accessed_element_states_index: self.accessed_element_states_index,
            tab_handle_index: self.tab_handle_index, line_layout_index: self.line_layout_index,
        }
    }
}

impl PaintIndex {
    #[cfg(test)]
    pub(crate) fn scene_index(&self) -> usize {
        self.scene_index
    }

    pub(crate) fn rebased_from(&self, source: &Self, target: &Self) -> Option<Self> {
        Some(Self {
            scene_index: rebase_index(self.scene_index, source.scene_index, target.scene_index)?,
            #[cfg(any(test, feature = "test-support"))]
            debug_bounds_index: rebase_index(
                self.debug_bounds_index,
                source.debug_bounds_index,
                target.debug_bounds_index,
            )?,
            mouse_listeners_index: rebase_index(
                self.mouse_listeners_index,
                source.mouse_listeners_index,
                target.mouse_listeners_index,
            )?,
            input_handlers_index: rebase_index(
                self.input_handlers_index,
                source.input_handlers_index,
                target.input_handlers_index,
            )?,
            cursor_styles_index: rebase_index(
                self.cursor_styles_index,
                source.cursor_styles_index,
                target.cursor_styles_index,
            )?,
            window_control_hitboxes_index: rebase_index(
                self.window_control_hitboxes_index,
                source.window_control_hitboxes_index,
                target.window_control_hitboxes_index,
            )?,
            accessed_element_states_index: rebase_index(
                self.accessed_element_states_index,
                source.accessed_element_states_index,
                target.accessed_element_states_index,
            )?,
            tab_handle_index: rebase_index(
                self.tab_handle_index,
                source.tab_handle_index,
                target.tab_handle_index,
            )?,
            line_layout_index: self
                .line_layout_index
                .rebased_from(&source.line_layout_index, &target.line_layout_index)?,
        })
    }
}

/// Transient old-coordinate edit plan for one physical Frame record stream.
/// All destinations are calculated before any record ownership is changed.
/// Not stored in Frame: consumers adopt the resulting pages and indices.
pub(crate) struct RecordSplicePlan {
    old_len: usize,
    replacement_len: usize,
    new_len: usize,
    edits: Vec<RecordSpliceEdit>,
}

struct RecordSpliceEdit {
    old: Range<usize>,
    replacement: Range<usize>,
    target: Range<usize>,
}

pub(crate) enum SpliceSource {
    Retained,
    Replacement,
}

#[allow(dead_code)] // Frame publication will consume the retained index mapping.
impl RecordSplicePlan {
    pub(crate) fn new(
        old_len: usize,
        replacement_len: usize,
        edits: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
        let mut cursor = 0;
        let mut target_end = 0usize;
        let mut validated = Vec::with_capacity(edits.len());
        for (old, replacement) in edits {
            if old.start < cursor || old.start > old.end || old.end > old_len
                || replacement.start > replacement.end || replacement.end > replacement_len
            {
                return None;
            }
            if old.is_empty() && replacement.is_empty() { continue; }
            let target_start = target_end.checked_add(old.start - cursor)?;
            target_end = target_start.checked_add(replacement.len())?;
            validated.push(RecordSpliceEdit {
                old: old.clone(),
                replacement: replacement.clone(),
                target: target_start..target_end,
            });
            cursor = old.end;
        }
        let new_len = target_end.checked_add(old_len - cursor)?;
        Some(Self { old_len, replacement_len, new_len, edits: validated })
    }

    pub(crate) fn matches_sources(&self, old_len: usize, replacement_len: usize) -> bool {
        self.old_len == old_len && self.replacement_len == replacement_len
    }

    pub(crate) fn len(&self) -> usize { self.new_len }

    /// Certify a closed coverage envelope, including the preceding
    /// occurrence used by empty relative checkpoints. Edits that merely
    /// touch either edge are intentionally rejected for sparse adoption.
    pub(super) fn preserves_closed_coverage(&self, range: Range<usize>, fixed_rank: bool) -> bool {
        if range.start > range.end || range.end > self.old_len { return false; }
        let guard_start = range.start.saturating_sub(1);
        let next = self.edits.partition_point(|edit| edit.old.end < guard_start);
        if self.edits.get(next).is_some_and(|edit| edit.old.start <= range.end) { return false; }
        self.retained_span(range.clone()).is_some_and(|mapped| !fixed_rank || mapped == range)
    }

    /// A nonempty retained interval may touch an edit boundary but must
    /// not cross an insertion or own any retired records. The start is
    /// right-affine and the end left-affine. Empty checkpoints require
    /// explicit ownership and are deliberately not inferred here.
    pub(crate) fn retained_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.start >= range.end || range.end > self.old_len { return None; }
        let next = self.edits.partition_point(|edit| edit.old.end <= range.start);
        if self.edits.get(next).is_some_and(|edit| edit.old.start < range.end) {
            return None;
        }
        let (old_base, target_base) = next.checked_sub(1).map_or((0, 0), |index| {
            let previous = &self.edits[index];
            (previous.old.end, previous.target.end)
        });
        let start = target_base.checked_add(range.start.checked_sub(old_base)?)?;
        Some(start..start.checked_add(range.len())?)
    }

    /// Empty spans can be relocated only at unambiguous boundaries.
    /// A nonempty insertion at this checkpoint needs explicit before/after
    /// ownership, and a checkpoint inside retired records is invalid.
    pub(crate) fn retained_span(&self, range: Range<usize>) -> Option<Range<usize>> {
        if !range.is_empty() || range.start > range.end {
            return self.retained_range(range);
        }
        let index = range.start;
        if index > self.old_len { return None; }
        let first = self.edits.partition_point(|edit| edit.old.end < index);
        let mut mapped = None;
        for edit in self.edits[first..].iter().take_while(|edit| edit.old.start <= index) {
            if edit.old.is_empty() { return None; }
            let target = if index == edit.old.start {
                edit.target.start
            } else if index == edit.old.end {
                edit.target.end
            } else {
                return None;
            };
            if mapped.is_some_and(|previous| previous != target) { return None; }
            mapped = Some(target);
        }
        let index = match mapped {
            Some(target) => target,
            None => {
                let (old_base, target_base) = first.checked_sub(1).map_or((0, 0), |i| {
                    let edit = &self.edits[i];
                    (edit.old.end, edit.target.end)
                });
                target_base.checked_add(index.checked_sub(old_base)?)?
            }
        };
        Some(index..index)
    }

    /// Map the explicitly certified ancestor of a single edited domain.
    /// All edits must be completely contained; insertion at either edge
    /// belongs to this owner, unlike a retained sibling's checkpoint.
    pub(crate) fn enclosing_span(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.start > range.end || range.end > self.old_len { return None; }
        if self.edits.is_empty() { return Some(range); }
        let first = self.edits.first()?;
        let last = self.edits.last()?;
        if range.start > first.old.start || range.end < last.old.end { return None; }
        let start = first.target.start.checked_sub(first.old.start - range.start)?;
        let end = last.target.end.checked_add(range.end - last.old.end)?;
        Some(start..end)
    }

    /// Project an explicitly owned contiguous edit interval. Other domains
    /// may shift the coordinates but cannot own records inside this span.
    /// The interval also resolves affinity at shared empty checkpoints.
    pub(crate) fn enclosing_edit_span(
        &self,
        range: Range<usize>,
        owned_edits: Range<usize>,
    ) -> Option<Range<usize>> {
        if range.start > range.end || range.end > self.old_len
            || owned_edits.start > owned_edits.end || owned_edits.end > self.edits.len()
        { return None; }
        let selected = &self.edits[owned_edits.clone()];
        if selected.is_empty() {
            // Explicit domain ordering resolves a zero-length checkpoint
            // between an insertion owned by the previous domain and one
            // owned by the next domain. No edit may cross this domain.
            let previous = self.edits[..owned_edits.start].last();
            let following = self.edits[owned_edits.end..].first();
            if previous.is_some_and(|edit| edit.old.end > range.start)
                || following.is_some_and(|edit| edit.old.start < range.end)
            { return None; }
            let (old_base, target_base) = previous.map_or((0, 0), |edit| (edit.old.end, edit.target.end));
            let start = target_base.checked_add(range.start.checked_sub(old_base)?)?;
            return Some(start..start.checked_add(range.len())?);
        }
        let first = selected.first()?;
        let last = selected.last()?;
        if range.start > first.old.start || range.end < last.old.end { return None; }
        // Earlier/later domains may touch the boundary, not cross it.
        if self.edits[..owned_edits.start].last().is_some_and(|edit| edit.old.end > range.start)
            || self.edits[owned_edits.end..].first().is_some_and(|edit| edit.old.start < range.end)
        { return None; }
        Some(first.target.start.checked_sub(first.old.start - range.start)?
            ..last.target.end.checked_add(range.end - last.old.end)?)
    }

    fn project_layer(
        &self,
        layer: &LayerInput,
        domains: &[RowInputDomain],
    ) -> Option<Range<usize>> {
        let range = &layer.hitboxes;
        let mut owners = domains.iter().filter(|domain| {
            layer.layout_owner == Some(domain.owner) && range == &domain.hitboxes
        });
        if let Some(domain) = owners.next() {
            if owners.next().is_some() {
                return None;
            }
            return self.enclosing_edit_span(range.clone(), domain.edits.clone());
        }
        if self.edits.iter().any(|edit| {
            edit.old.is_empty() && (edit.old.start == range.start || edit.old.start == range.end)
        }) {
            // A layer without an explicit owner cannot decide endpoint
            // insertion affinity. Keep the conservative fallback.
            return None;
        }
        self.retained_span(range.clone())
            .or_else(|| self.enclosing_span(range.clone()))
    }

    pub(crate) fn edit_count(&self) -> usize { self.edits.len() }

    pub(crate) fn edited_ranges(&self, replacement: bool) -> impl Iterator<Item = Range<usize>> + '_ {
        self.edits.iter().map(move |edit| {
            if replacement { edit.replacement.clone() } else { edit.old.clone() }
        })
    }

    /// A replacement subrange must have exactly one destination.
    pub(crate) fn replacement_span(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.start > range.end || range.end > self.replacement_len { return None; }
        let mut mapped = None;
        for edit in &self.edits {
            if range.start < edit.replacement.start || range.end > edit.replacement.end { continue; }
            let start = edit.target.start.checked_add(range.start - edit.replacement.start)?;
            let target = start..start.checked_add(range.len())?;
            if mapped.as_ref().is_some_and(|old| old != &target) { return None; }
            mapped = Some(target);
        }
        mapped
    }

    /// A unique owner cannot be replayed twice or moved backwards through
    /// an already consumed replacement stream. Unlike shared page edits,
    /// these edits must also have disjoint, monotonic replacement ranges.
    fn can_move_owners(&self, old_len: usize, replacement_len: usize) -> bool {
        if !self.matches_sources(old_len, replacement_len) { return false; }
        let mut end = 0;
        for edit in &self.edits {
            if edit.replacement.is_empty() { continue; }
            if edit.replacement.start < end { return false; }
            end = edit.replacement.end;
        }
        true
    }

    pub(crate) fn visit_ranges(&self, mut visit: impl FnMut(SpliceSource, Range<usize>)) {
        let mut cursor = 0;
        for edit in &self.edits {
            if cursor < edit.old.start {
                visit(SpliceSource::Retained, cursor..edit.old.start);
            }
            if !edit.replacement.is_empty() {
                visit(SpliceSource::Replacement, edit.replacement.clone());
            }
            cursor = edit.old.end;
        }
        if cursor < self.old_len {
            visit(SpliceSource::Retained, cursor..self.old_len);
        }
    }
}

fn rebase_index(value: usize, source: usize, target: usize) -> Option<usize> {
    target.checked_add(value.checked_sub(source)?)
}

impl Window {
    /// Resident node count in this window's native layout tree. This is not
    /// the per-frame layout request count or a count of visible primitives.
    #[doc(hidden)]
    pub fn retained_layout_node_count(&self) -> Option<usize> {
        self.layout_engine.as_ref().map(|engine| engine.retained_layout_node_count())
    }

    /// Samples known root Scene and Hitbox backing allocations in the committed
    /// and build frames, deduplicating physical storage across both.
    /// Intended for diagnostics, not the per-frame hot path.
    pub fn frame_storage_snapshot(&self) -> crate::diagnostics::frame_storage::FrameStorageSnapshot {
        let mut accounting = crate::diagnostics::frame_storage::Accounting::default();
        for frame in [&self.rendered_frame, &self.next_frame] {
            if let Some(paint) = frame.published_paint_ref() {
                paint.scene.account_storage(&mut accounting);
            }
            frame.painter.scene.account_storage(&mut accounting);
            frame.spare_primitives.account_storage(&mut accounting);
            frame.hitboxes.account_storage(&mut accounting);
        }
        let mut snapshot = accounting.finish();
        snapshot.element_arena_bytes = super::focus::ELEMENT_ARENA.with_borrow(|arena| arena.capacity());
        snapshot
    }
}

/// Exact edit ownership for a contiguous run of structural row domains.
#[derive(Clone, Default)]
pub(super) struct RowDomainEdits {
    pub(super) scene: Range<usize>,
    pub(super) dispatch: Range<usize>,
    pub(super) hitboxes: Range<usize>,
    pub(super) mouse: Range<usize>,
    pub(super) states: [Range<usize>; 2],
    pub(super) text: [[Range<usize>; 2]; 2],
}

impl RowDomainEdits {
    pub(super) fn append(&mut self, next: &Self) -> Option<()> {
        fn join(a: &mut Range<usize>, b: &Range<usize>) -> Option<()> {
            if a.end != b.start { return None; }
            a.end = b.end;
            Some(())
        }
        join(&mut self.scene, &next.scene)?;
        join(&mut self.dispatch, &next.dispatch)?;
        join(&mut self.hitboxes, &next.hitboxes)?;
        join(&mut self.mouse, &next.mouse)?;
        for phase in 0..2 {
            join(&mut self.states[phase], &next.states[phase])?;
            for stream in 0..2 {
                join(&mut self.text[phase][stream], &next.text[phase][stream])?;
            }
        }
        Some(())
    }

    pub(super) fn shift_paint(&mut self, state_split: usize, text_splits: [usize; 2]) -> Option<()> {
        let shift = |range: &mut Range<usize>, offset: usize| -> Option<()> {
            *range = range.start.checked_add(offset)?..range.end.checked_add(offset)?;
            Some(())
        };
        shift(&mut self.states[1], state_split)?;
        for (range, offset) in self.text[1].iter_mut().zip(text_splits) {
            shift(range, offset)?;
        }
        Some(())
    }
}

/// Index projection for the native boundary streams. Other streams must
/// separately be certified unchanged before adopting these mapped ranges.
#[allow(dead_code)]
pub(super) struct BoundaryIndexSplices<'a> {
    pub(super) scene: &'a RecordSplicePlan,
    pub(super) hitboxes: &'a RecordSplicePlan,
    pub(super) states: &'a RecordSplicePlan,
    pub(super) state_prepaint_edits: Option<usize>,
    pub(super) dispatch: &'a RecordSplicePlan,
    pub(super) mouse: &'a RecordSplicePlan,
    pub(super) ime: &'a RecordSplicePlan,
    pub(super) text: Option<(u64, &'a RecordSplicePlan, &'a RecordSplicePlan)>,
    pub(super) text_prepaint_edits: Option<(usize, usize)>,
}

#[allow(dead_code)]
impl BoundaryIndexSplices<'_> {
    /// A stable aggregate covers all of its constituent phase records.
    /// Only absolute IME ranks must remain identical; relative
    /// streams may move as a unit, but no edit may touch their envelope.
    pub(super) fn preserves_phase_coverage(&self, pre: &Range<PrepaintStateIndex>, paint: &Range<PaintIndex>) -> bool {
        if !self.hitboxes.preserves_closed_coverage(pre.start.hitboxes_index..pre.end.hitboxes_index, false)
            || !self.dispatch.preserves_closed_coverage(pre.start.dispatch_tree_index..pre.end.dispatch_tree_index, false)
            || !self.ime.preserves_closed_coverage(paint.start.input_handlers_index..paint.end.input_handlers_index, false)
            || !self.scene.preserves_closed_coverage(paint.start.scene_index..paint.end.scene_index, false)
            || !self.mouse.preserves_closed_coverage(paint.start.mouse_listeners_index..paint.end.mouse_listeners_index, false)
            || !self.states.preserves_closed_coverage(pre.start.accessed_element_states_index..pre.end.accessed_element_states_index, false)
            || !self.states.preserves_closed_coverage(paint.start.accessed_element_states_index..paint.end.accessed_element_states_index, false)
        { return false; }
        if let Some((generation, lines, wrapped)) = self.text {
            for (start, end) in [(&pre.start.line_layout_index, &pre.end.line_layout_index),
                (&paint.start.line_layout_index, &paint.end.line_layout_index)] {
                let (a, l, w) = start.components();
                let (b, le, we) = end.components();
                if a != generation || b != generation
                    || !lines.preserves_closed_coverage(l..le, false)
                    || !wrapped.preserves_closed_coverage(w..we, false)
                { return false; }
            }
        }
        true
    }

    fn scoped_text(
        &self, range: Range<LineLayoutIndex>, edits: &[Range<usize>; 2],
    ) -> Option<Range<LineLayoutIndex>> {
        let Some((generation, lines, wrapped)) = self.text else { return Some(range); };
        let (a, sl, sw) = range.start.components();
        let (b, el, ew) = range.end.components();
        if a != generation || b != generation { return None; }
        let l = lines.enclosing_edit_span(sl..el, edits[0].clone())?;
        let w = wrapped.enclosing_edit_span(sw..ew, edits[1].clone())?;
        Some(LineLayoutIndex::from_components(generation, l.start, w.start)
            ..LineLayoutIndex::from_components(generation, l.end, w.end))
    }

    pub(super) fn scoped_prepaint(
        &self, source: &Range<PrepaintStateIndex>, edits: &RowDomainEdits,
    ) -> Option<Range<PrepaintStateIndex>> {
        let mut result = source.clone();
        let h = self.hitboxes.enclosing_edit_span(source.start.hitboxes_index..source.end.hitboxes_index, edits.hitboxes.clone())?;
        let d = self.dispatch.enclosing_edit_span(source.start.dispatch_tree_index..source.end.dispatch_tree_index, edits.dispatch.clone())?;
        let s = self.states.enclosing_edit_span(source.start.accessed_element_states_index..source.end.accessed_element_states_index, edits.states[0].clone())?;
        let t = self.scoped_text(source.start.line_layout_index.clone()..source.end.line_layout_index.clone(), &edits.text[0])?;
        result.start.hitboxes_index = h.start;
        result.end.hitboxes_index = h.end;
        result.start.dispatch_tree_index = d.start;
        result.end.dispatch_tree_index = d.end;
        result.start.accessed_element_states_index = s.start;
        result.end.accessed_element_states_index = s.end;
        result.start.line_layout_index = t.start;
        result.end.line_layout_index = t.end;
        Some(result)
    }

    pub(super) fn scoped_paint(
        &self, source: &Range<PaintIndex>, edits: &RowDomainEdits,
    ) -> Option<Range<PaintIndex>> {
        let mut result = source.clone();
        let p = self.scene.enclosing_edit_span(source.start.scene_index..source.end.scene_index, edits.scene.clone())?;
        let m = self.mouse.enclosing_edit_span(source.start.mouse_listeners_index..source.end.mouse_listeners_index, edits.mouse.clone())?;
        let s = self.states.enclosing_edit_span(source.start.accessed_element_states_index..source.end.accessed_element_states_index, edits.states[1].clone())?;
        let i = self.ime.retained_span(source.start.input_handlers_index..source.end.input_handlers_index)?;
        let t = self.scoped_text(source.start.line_layout_index.clone()..source.end.line_layout_index.clone(), &edits.text[1])?;
        result.start.scene_index = p.start;
        result.end.scene_index = p.end;
        result.start.mouse_listeners_index = m.start;
        result.end.mouse_listeners_index = m.end;
        result.start.accessed_element_states_index = s.start;
        result.end.accessed_element_states_index = s.end;
        result.start.input_handlers_index = i.start;
        result.end.input_handlers_index = i.end;
        result.start.line_layout_index = t.start;
        result.end.line_layout_index = t.end;
        Some(result)
    }

    fn project_text(
        &self, range: Range<LineLayoutIndex>, enclosing: bool, paint: bool,
    ) -> Option<Range<LineLayoutIndex>> {
        let Some((generation, lines, wrapped)) = self.text else { return Some(range); };
        if let (true, Some((line_split, wrapped_split))) = (enclosing, self.text_prepaint_edits) {
            let (start_gen, start_line, start_wrapped) = range.start.components();
            let (end_gen, end_line, end_wrapped) = range.end.components();
            if start_gen != generation || end_gen != generation { return None; }
            let l = lines.enclosing_edit_span(start_line..end_line,
                if paint { line_split..lines.edit_count() } else { 0..line_split })?;
            let w = wrapped.enclosing_edit_span(start_wrapped..end_wrapped,
                if paint { wrapped_split..wrapped.edit_count() } else { 0..wrapped_split })?;
            return Some(LineLayoutIndex::from_components(generation, l.start, w.start)
                ..LineLayoutIndex::from_components(generation, l.end, w.end));
        }
        LineLayoutIndex::project_splice(&range, generation, lines, wrapped, enclosing)
    }

    pub(super) fn retained_prepaint(
        &self, source: &Range<PrepaintStateIndex>,
    ) -> Option<Range<PrepaintStateIndex>> {
        self.project_prepaint(source, false)
    }

    pub(super) fn enclosing_prepaint(&self, source: &Range<PrepaintStateIndex>) -> Option<Range<PrepaintStateIndex>> {
        self.project_prepaint(source, true)
    }

    fn project_prepaint(&self, source: &Range<PrepaintStateIndex>, enclosing: bool) -> Option<Range<PrepaintStateIndex>> {
        let map = |plan: &RecordSplicePlan, range| if enclosing { plan.enclosing_span(range) } else { plan.retained_span(range) };
        let mut result = source.clone();
        let hitboxes = map(self.hitboxes, source.start.hitboxes_index..source.end.hitboxes_index)?;
        let dispatch = map(self.dispatch, source.start.dispatch_tree_index..source.end.dispatch_tree_index)?;
        let state_range = source.start.accessed_element_states_index..source.end.accessed_element_states_index;
        let states = match (enclosing, self.state_prepaint_edits) {
            (true, Some(split)) => self.states.enclosing_edit_span(state_range, 0..split)?,
            _ => map(self.states, state_range)?,
        };
        result.start.hitboxes_index = hitboxes.start;
        result.end.hitboxes_index = hitboxes.end;
        result.start.dispatch_tree_index = dispatch.start;
        result.end.dispatch_tree_index = dispatch.end;
        result.start.accessed_element_states_index = states.start;
        result.end.accessed_element_states_index = states.end;
        let mapped = self.project_text(source.start.line_layout_index.clone()..source.end.line_layout_index.clone(), enclosing, false)?;
        result.start.line_layout_index = mapped.start;
        result.end.line_layout_index = mapped.end;
        Some(result)
    }

    pub(super) fn retained_paint(&self, source: &Range<PaintIndex>) -> Option<Range<PaintIndex>> {
        self.project_paint(source, false)
    }

    pub(super) fn enclosing_paint(&self, source: &Range<PaintIndex>) -> Option<Range<PaintIndex>> {
        self.project_paint(source, true)
    }

    fn project_paint(&self, source: &Range<PaintIndex>, enclosing: bool) -> Option<Range<PaintIndex>> {
        let map = |plan: &RecordSplicePlan, range| if enclosing { plan.enclosing_span(range) } else { plan.retained_span(range) };
        let mut result = source.clone();
        let scene = map(self.scene, source.start.scene_index..source.end.scene_index)?;
        let state_range = source.start.accessed_element_states_index..source.end.accessed_element_states_index;
        let states = match (enclosing, self.state_prepaint_edits) {
            (true, Some(split)) => self.states.enclosing_edit_span(state_range, split..self.states.edit_count())?,
            _ => map(self.states, state_range)?,
        };
        result.start.scene_index = scene.start;
        result.end.scene_index = scene.end;
        let mouse = map(self.mouse, source.start.mouse_listeners_index..source.end.mouse_listeners_index)?;
        let ime = map(self.ime, source.start.input_handlers_index..source.end.input_handlers_index)?;
        result.start.mouse_listeners_index = mouse.start;
        result.end.mouse_listeners_index = mouse.end;
        result.start.input_handlers_index = ime.start;
        result.end.input_handlers_index = ime.end;
        result.start.accessed_element_states_index = states.start;
        result.end.accessed_element_states_index = states.end;
        let mapped = self.project_text(source.start.line_layout_index.clone()..source.end.line_layout_index.clone(), enclosing, true)?;
        result.start.line_layout_index = mapped.start;
        result.end.line_layout_index = mapped.end;
        Some(result)
    }
}

/// One unpublished boundary candidate. All four native stores must agree
/// before any ownership can move out of the committed Frame. Other CPU
/// records (including noncloneable callbacks) still need admission and
/// relocation before this can become a published Paint.
#[allow(dead_code)]
pub(super) struct BoundaryRecordCandidate<'a> {
    source_revision: u64,
    views: Option<super::view_retention::BoundaryViewRecords>,
    pub(super) callbacks: BoundaryCallbackCandidate<'a>,
    pub(super) paint: Arc<Paint>,
    pub(super) hitboxes: HitboxStore,
    layer_inputs: Vec<LayerInput>,
    // None means the authoritative stream is unchanged, not empty.
    state_access: Option<state_access::StateAccessLog>,
    pub(super) dispatch: crate::PreparedDispatch,
}

/// Old storage remains alive until the caller has published all associated
/// row/view/layout records and notified the presentation owner. In
/// particular dropping a callback can execute an application destructor.
#[allow(dead_code)]
pub(super) struct RetiredBoundaryRecords {
    pub(super) structure: Option<(RecordPages<super::view_retention::ViewRecordSlot>, RecordPages<RetainedSceneSegment>)>,
    views: Option<super::view_retention::BoundaryViewRecords>,
    paint: Option<Arc<Paint>>,
    hitboxes: HitboxStore,
    layer_inputs: Vec<LayerInput>,
    state_access: state_access::StateAccessLog,
    dispatch: DispatchTree,
    mouse: MouseListenerStore,
    ime: InputHandlerStore<PlatformInputHandler>,
}

impl BoundaryRecordCandidate<'_> {
    pub(super) fn state_access<'b>(&'b self, old: &'b Frame) -> &'b StateAccessLog {
        self.state_access.as_ref().unwrap_or(&old.accessed_element_states)
    }

    pub(super) fn mouse_listeners<'b>(&'b self, old: &'b Frame) -> &'b MouseListenerStore {
        self.callbacks.mouse.as_ref().unwrap_or(&old.mouse_listeners)
    }

    pub(super) fn input_handlers<'b>(&'b self, old: &'b Frame) -> &'b InputHandlerStore<PlatformInputHandler> {
        self.callbacks.ime.as_ref().unwrap_or(&old.input_handlers)
    }

    /// Add actual retained view and scene segment ownership before final
    /// adoption. This is performed while the native layout transaction
    /// remains open and all source coordinates are still committed.
    #[allow(dead_code)]
    pub(super) fn prepare_view_records(
        &mut self, old: &Frame, replacement: &Frame, maps: &BoundaryIndexSplices<'_>,
        engine: &crate::layout::TaffyLayoutEngine, domains: &[super::view_retention::BoundaryViewDomain],
        structural_leaf: bool,
        text: crate::TextAccessContext<'_>,
    ) -> Option<()> {
        if old.scene().revision != self.source_revision { return None; }
        self.views = Some(super::view_retention::BoundaryViewRecords::prepare(
            old, replacement, &self.paint.scene,
            self.state_access(old), self.mouse_listeners(old), self.input_handlers(old), &self.hitboxes, self.dispatch.tree(),
            maps, engine, domains, structural_leaf, text,
        )?);
        Some(())
    }

    /// Final physical adoption. The caller must have validated every
    /// remaining Frame range and external owner, and must not run callbacks
    /// between here and publication. The old Paint revision is a lease.
    #[allow(dead_code)]
    pub(super) fn adopt(
        mut self, old: &mut Frame, replacement: &mut Frame,
    ) -> Option<RetiredBoundaryRecords> {
        if old.published_paint_ref()?.scene.revision != self.source_revision
            || (self.views.is_none() && (!old.view_retention_records.is_empty()
                || !old.retained_scene_segments.is_empty()
                || !replacement.view_retention_records.is_empty()
                || !replacement.retained_scene_segments.is_empty()))
        {
            return None;
        }
        // Unique owner admission occurs before changing any of the shared
        // stores. Candidate IME directories have not taken any handler.
        let (ime, mouse, mounted_reads) = self.callbacks.take_input_handlers(old, replacement)?;
        let continuous = mouse.as_ref().map_or(old.has_continuous_mouse_move_listener,
            MouseListenerStore::has_continuous_move);
        if let Some(views) = self.views.as_mut() { views.adopt(old); }
        let retired = RetiredBoundaryRecords {
            structure: None,
            views: self.views,
            paint: old.paint.replace(self.paint),
            hitboxes: std::mem::replace(&mut old.hitboxes, self.hitboxes),
            layer_inputs: std::mem::replace(&mut old.layer_inputs, self.layer_inputs),
            state_access: self.state_access.map_or_else(Default::default, |states|
                std::mem::replace(&mut old.accessed_element_states, states)),
            dispatch: self.dispatch.adopt(&mut old.dispatch_tree),
            mouse: mouse.map_or_else(Default::default, |mouse|
                std::mem::replace(&mut old.mouse_listeners, mouse)),
            ime: ime.map_or_else(Default::default, |ime|
                std::mem::replace(&mut old.input_handlers, ime)),
        };
        // The native source vector and route directory are unchanged.
        // Publish only the reads staged by this placement transaction.
        for (ordinal, read) in mounted_reads {
            old.mounted_scroll_sources[ordinal].publish_read(read);
        }
        old.has_continuous_mouse_move_listener = continuous;
        old.input_clip_epoch = old.input_clip_epoch.wrapping_add(1);
        Some(retired)
    }
}

/// Prepared callback ownership. Mouse listeners already support shared
/// callback ownership; IME slots are unique and must not be taken until
/// all remaining Frame admission and epoch checks have succeeded.
#[allow(dead_code)]
pub(super) struct BoundaryCallbackCandidate<'a> {
    mouse: Option<MouseListenerStore>,
    mounted_reads: smallvec::SmallVec<[(usize, crate::StateRead); 4]>,
    ime_plan: &'a RecordSplicePlan,
    ime: Option<InputHandlerStore<PlatformInputHandler>>,
}

#[allow(dead_code)]
impl BoundaryCallbackCandidate<'_> {
    fn prepare<'a>(
        old: &Frame, replacement: &Frame,
        mouse_plan: &RecordSplicePlan, ime_plan: &'a RecordSplicePlan,
    ) -> Option<BoundaryCallbackCandidate<'a>> {
        if !mouse_plan.can_move_owners(old.mouse_listeners.len(), replacement.mouse_listeners.len())
            || !ime_plan.can_move_owners(old.input_handlers.len(), replacement.input_handlers.len())
            || !old.replayed_input_handlers.is_empty()
            || !replacement.replayed_input_handlers.is_empty()
        {
            return None;
        }
        // Independent boundary publication cannot change mounted
        // membership. Certify only retired callback intervals. Retained
        // callbacks keep their native identities even when ranks shift.
        if !replacement.mounted_scroll_sources.is_empty()
            || replacement.mounted_scroll_registration.has_deferred_sources() { return None; }
        if !old.mounted_scroll_sources.is_empty() {
            for edit in &mouse_plan.edits {
                if !edit.old.is_empty() && !super::scroll_dependencies::mounted_source_range(
                    old.mounted_scroll_sources.view(), &old.mouse_listeners, edit.old.clone(),
                )?.is_empty() { return None; }
            }
        }
        let mut mouse = (mouse_plan.edit_count() != 0).then(MouseListenerStore::default);
        if let Some(mouse) = &mut mouse {
            mouse_plan.visit_ranges(|source, range| {
                match source {
                    SpliceSource::Retained => mouse.share_boundary(&old.mouse_listeners, range),
                    SpliceSource::Replacement => mouse.share_boundary_replacement(&replacement.mouse_listeners, range),
                }
            });
        }
        if let Some(mouse) = &mut mouse {
            mouse.freeze();
            if mouse.len() != mouse_plan.len() { return None; }
        }
        let ime = if ime_plan.edit_count() == 0 {
            None
        } else {
            Some(old.input_handlers.with_spliced_records(&replacement.input_handlers, ime_plan)?)
        };
        Some(BoundaryCallbackCandidate { mouse, mounted_reads: Default::default(), ime_plan, ime })
    }

    /// Stage only sampled sources. Do not copy or acknowledge the live
    /// source vector before the placement lease has been consumed.
    pub(super) fn acknowledge_mounted_source(
        &mut self, old: &Frame, ordinal: usize, owner: EntityId, version: &crate::StateVersion,
    ) -> Option<()> {
        let source = old.mounted_scroll_sources.get(ordinal)?;
        if !source.changed_for(owner, version)
            || self.mounted_reads.iter().any(|(index, _)| *index == ordinal)
        { return None; }
        self.mounted_reads.push((ordinal, crate::StateRead::new(version)));
        Some(())
    }

    /// Adopt already-prepared native callback directories only after
    /// all Frame, layout and platform IME checks succeed. The old and
    /// scratch stores retain their retired slots until post-publication cleanup.
    pub(super) fn take_input_handlers(
        self, old: &mut Frame, replacement: &mut Frame,
    ) -> Option<(Option<InputHandlerStore<PlatformInputHandler>>, Option<MouseListenerStore>,
        smallvec::SmallVec<[(usize, crate::StateRead); 4]>)> {
        if !self.ime_plan.can_move_owners(old.input_handlers.len(), replacement.input_handlers.len())
            || !old.replayed_input_handlers.is_empty()
            || !replacement.replayed_input_handlers.is_empty()
        {
            return None;
        }
        // The prepared directory shares stable slot owners. No handler
        // value is taken here: retirement happens after publication.
        Some((self.ime, self.mouse, self.mounted_reads))
    }
}

impl Frame {
    #[allow(dead_code)]
    pub(super) fn prepare_boundary_records<'a>(
        &self,
        replacement: &Self,
        scene_edits: &[(Range<usize>, Range<usize>)],
        hitboxes: &RecordSplicePlan,
        states: &RecordSplicePlan,
        dispatch: &RecordSplicePlan,
        replacement_parent: DispatchNodeId,
        mouse: &RecordSplicePlan,
        ime: &'a RecordSplicePlan,
        window_opaque: bool,
    ) -> Option<BoundaryRecordCandidate<'a>> {
        self.prepare_boundary_records_under(replacement, scene_edits, hitboxes, states, dispatch,
            &[(None, replacement_parent)], mouse, ime, window_opaque, &[])
    }

    pub(super) fn prepare_boundary_records_under<'a>(
        &self, replacement: &Self,
        scene_edits: &[(Range<usize>, Range<usize>)],
        hitboxes: &RecordSplicePlan, states: &RecordSplicePlan,
        dispatch: &RecordSplicePlan,
        attachments: &[(Option<DispatchNodeId>, DispatchNodeId)],
        mouse: &RecordSplicePlan,
        ime: &'a RecordSplicePlan, window_opaque: bool,
        row_input_domains: &[RowInputDomain],
    ) -> Option<BoundaryRecordCandidate<'a>> {
        let callbacks = BoundaryCallbackCandidate::prepare(self, replacement, mouse, ime)?;
        // Validate the structural and route constraints first. The three
        // other candidates own only new descriptors and shared payloads.
        let dispatch = self.dispatch_tree.prepare_spliced_forests(
            &replacement.dispatch_tree, dispatch, attachments,
        )?;
        // Replacement rows with their own moving clips are not admitted.
        // Existing layer ranges may survive outside the edit, or
        // enclose the complete edited domain. Boundary-touching insertions
        // need an explicit owner proof and therefore reject here.
        if !replacement.layer_inputs.is_empty() { return None; }
        let mut layer_inputs = Vec::with_capacity(self.layer_inputs.len());
        for layer in &self.layer_inputs {
            let relocated = hitboxes.project_layer(layer, row_input_domains)?;
            layer_inputs.push(LayerInput {
                hitboxes: relocated, viewport: layer.viewport, layout_owner: layer.layout_owner,
                // A retained row can also translate without editing its
                // records. Never inherit a stale aggregate offset proof.
                geometry: None,
            });
        }
        let hitboxes = self.hitboxes.with_spliced_records(&replacement.hitboxes, hitboxes)?;
        let state_access = if states.edit_count() == 0 {
            if !states.matches_sources(self.accessed_element_states.len(),
                replacement.accessed_element_states.len()) { return None; }
            None
        } else {
            Some(self.accessed_element_states.with_spliced_records(
                &replacement.accessed_element_states, states,
            )?)
        };
        let paint = self.published_paint_ref()?.with_spliced_row_markers(
            replacement.scene(), scene_edits, window_opaque,
        )?;
        Some(BoundaryRecordCandidate {
            source_revision: self.scene().revision,
            views: None,
            paint, hitboxes, layer_inputs, state_access, dispatch, callbacks,
        })
    }

    /// Borrows the sole Paint payload for this frame's current lifecycle phase.
    pub(crate) fn scene(&self) -> &Scene {
        self.paint
            .as_ref()
            .map_or(&self.painter.scene, |paint| &paint.scene)
    }

    /// Borrow the committed Scene and the disjoint view owner store.
    /// Placement invalidation needs neither a Scene clone nor a mutable
    /// borrow of the paint publication.
    pub(super) fn scene_and_view_records_mut(&mut self) -> (&Scene, &mut RecordPages<super::view_retention::ViewRecordSlot>) {
        let scene = self.paint.as_ref().map_or(&self.painter.scene, |paint| &paint.scene);
        (scene, &mut self.view_retention_records)
    }

    /// Borrow a completed publication without allocating or cloning its Arc.
    pub(super) fn published_paint_ref(&self) -> Option<&Paint> {
        self.paint.as_deref()
    }

    /// Shares only a completed payload; mutable construction state never crosses this boundary.
    pub(crate) fn published_paint(&self) -> Arc<Paint> {
        match &self.paint {
            Some(paint) => Arc::clone(paint),
            None => {
                assert!(
                    self.painter.len() == 0,
                    "cannot publish an unfinished drawing"
                );
                Arc::new(Paint::new(Scene::default(), PaintGeometry::default()))
            }
        }
    }

    /// Commit the already validated placement without swapping the Frame.
    /// All non-Paint CPU owners stay resident, including noncloneable
    /// listener/state records and the existing layout ordering tree.
    pub(super) fn commit_scroll_placements(
        &mut self, paint: Arc<Paint>,
        placements: &[(Range<usize>, Point<Pixels>)],
    ) {
        // Admission already normalized nonempty, disjoint input spans.
        // Invalidate each enclosing proof once, even when it covers many
        // rows or a batch of independently scrolling views.
        debug_assert!(placements.iter().all(|(range, _)| !range.is_empty()));
        debug_assert!(placements.windows(2).all(|pair| pair[0].0.end <= pair[1].0.start));
        for (hitboxes, delta) in placements {
            self.hitboxes.translate_committed(hitboxes.clone(), *delta);
        }
        if let Some((first_move, _)) = placements.first() {
            // LayerInput publication is ordered by hitbox end (the same
            // invariant used by rollback and hit testing). A prefix ending
            // before the first move cannot contain a changed input record.
            debug_assert!(self.layer_inputs.windows(2).all(|pair|
                pair[0].hitboxes.end <= pair[1].hitboxes.end));
            let first_layer = self.layer_inputs.partition_point(|layer|
                layer.hitboxes.end <= first_move.start);
            let single = placements.len() == 1;
            for layer in &mut self.layer_inputs[first_layer..] {
                if layer.geometry.is_none() { continue; }
                let intersects = if single {
                    first_move.end > layer.hitboxes.start
                } else {
                    let first = placements.partition_point(|(range, _)| range.end <= layer.hitboxes.start);
                    placements.get(first).is_some_and(|(range, _)| range.start < layer.hitboxes.end)
                };
                if intersects {
                    // The fixed clip remains valid, but the enclosing
                    // offset proof no longer describes every child.
                    layer.geometry = None;
                }
            }
            self.input_clip_epoch = self.input_clip_epoch.wrapping_add(1);
        }
        self.paint = Some(paint);
    }

    /// Move finalized drawing storage into its sole publication, then share that publication.
    pub(crate) fn publish(
        &mut self, geometry: PaintGeometry, previous: Option<&Self>, window_opaque: bool,
    ) -> Arc<Paint> {
        assert!(self.paint.is_none(), "Paint may only be published once");
        let mut paint = Paint::new(self.painter.take_scene(), geometry);
        paint.layers = SceneLayers::capture_against(
            &paint.scene,
            previous.and_then(|frame| frame.paint.as_ref()).map(|paint| (&paint.scene, &paint.layers)),
            window_opaque,
        );
        let paint = Arc::new(paint);
        self.paint = Some(Arc::clone(&paint));
        paint
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn record_debug_bounds(&mut self, selector: String, bounds: Bounds<Pixels>) {
        self.debug_bounds.insert(selector.clone(), bounds);
        self.debug_bounds_records.push((selector, bounds));
    }

    pub(crate) fn new(dispatch_tree: DispatchTree) -> Self {
        Frame {
            focus: None,
            window_active: false,
            accessed_element_states: state_access::StateAccessLog::default(),
            mouse_listeners: MouseListenerStore::default(),
            mounted_scroll_sources: Default::default(),
            mounted_scroll_registration: Default::default(),
            has_continuous_mouse_move_listener: false,
            dispatch_tree,
            painter: crate::scene::Painter::for_frame(),
            spare_primitives: Default::default(),
            paint: None,
            hitboxes: HitboxStore::default(),
            layer_inputs: Vec::new(),
            scroll_rows: super::scroll_rows::ScrollRows::default(),
            scroll_views: super::scroll_views::ScrollViews::default(),
            input_clip_epoch: 0,
            window_control_hitboxes: Vec::new(),
            deferred_draws: Vec::new(),
            input_handlers: InputHandlerStore::default(),
            replayed_input_handlers: Vec::new(),
            tooltip_requests: Vec::new(),
            painted_tooltip: None,
            cursor_styles: Vec::new(),
            retained_scene_segments: RecordPages::default(),
            retained_scene_index: FxHashMap::default(),
            isolated_columns: SmallVec::new(),
            view_positions: Default::default(),
            view_retentions: FxHashMap::default(),
            view_retention_records: RecordPages::default(),

            #[cfg(any(test, feature = "test-support"))]
            debug_bounds: FxHashMap::default(),
            #[cfg(any(test, feature = "test-support"))]
            debug_bounds_records: Vec::new(),

            #[cfg(any(feature = "inspector", debug_assertions))]
            next_inspector_instance_ids: FxHashMap::default(),

            #[cfg(any(feature = "inspector", debug_assertions))]
            inspector_hitboxes: FxHashMap::default(),
            tab_stops: TabStopMap::default(),
            idle_clear_frames: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        let had_hot_path_content = !self.mouse_listeners.is_empty()
            || !self.hitboxes.is_empty()
            || !self.window_control_hitboxes.is_empty()
            || !self.deferred_draws.is_empty()
            || !self.cursor_styles.is_empty();

        self.accessed_element_states.clear();
        self.mouse_listeners.clear();
        self.mounted_scroll_sources.clear();
        self.mounted_scroll_registration = Default::default();
        self.has_continuous_mouse_move_listener = false;
        self.dispatch_tree.clear();
        if let Some(paint) = self.paint.take() {
            self.painter.scene = Arc::try_unwrap(paint)
                .ok().map(|paint| paint.scene).unwrap_or_default();
        }
        self.spare_primitives = Default::default();
        self.painter.clear();
        self.input_handlers.clear();
        self.replayed_input_handlers.clear();
        self.tooltip_requests.clear();
        self.painted_tooltip = None;
        self.cursor_styles.clear();
        self.retained_scene_segments.clear();
        self.retained_scene_index.clear();
        self.isolated_columns.clear();
        self.view_positions.take();
        self.view_retentions.clear();
        self.view_retention_records.clear();
        self.hitboxes.clear();
        self.layer_inputs.clear();
        self.scroll_rows.clear();
        self.scroll_views.clear();
        self.input_clip_epoch = 0;
        self.window_control_hitboxes.clear();
        self.deferred_draws.clear();
        self.tab_stops.clear();
        self.focus = None;

        #[cfg(any(test, feature = "test-support"))]
        {
            self.debug_bounds.clear();
            self.debug_bounds_records.clear();
        }

        #[cfg(any(feature = "inspector", debug_assertions))]
        {
            self.next_inspector_instance_ids.clear();
            self.inspector_hitboxes.clear();
        }

        if had_hot_path_content {
            self.idle_clear_frames = 0;
        } else {
            self.idle_clear_frames = self.idle_clear_frames.saturating_add(1);
            if self.idle_clear_frames >= WINDOW_LIGHT_TRIM_IDLE_FRAMES {
                self.trim_retained_capacity();
                if self.idle_clear_frames >= WINDOW_STRONG_TRIM_IDLE_FRAMES {
                    self.idle_clear_frames = 0;
                }
            }
        }
    }

    pub(crate) fn cursor_style(&self, window: &Window) -> Option<CursorStyle> {
        self.cursor_styles
            .iter()
            .rev()
            .fold_while(None, |style, request| match request.hitbox_id {
                None => Done(Some(request.style)),
                Some(hitbox_id) => Continue(style.or_else(|| {
                    hitbox_id
                        .is_hovered_ignoring_last_input(window)
                        .then_some(request.style)
                })),
            })
            .into_inner()
    }

    /// Admit only a range whose actual input masks prove containment.
    /// Custom prepaint code and partially replayed ranges must not cause
    /// false-negative hit tests. Small ranges do not justify an index entry.
    pub(crate) fn record_layer_input(&mut self, start: usize, viewport: Bounds<Pixels>) {
        let end = self.hitboxes.len();
        if end.saturating_sub(start) < 8 {
            return;
        }
        let bottom_right = viewport.bottom_right();
        if self.hitboxes.slices(start..end).all(|(slice, _)| slice.iter().all(|hitbox| {
            let clip = hitbox.content_mask.bounds;
            let end = clip.bottom_right();
            clip.origin.x >= viewport.origin.x
                && clip.origin.y >= viewport.origin.y
                && end.x <= bottom_right.x
                && end.y <= bottom_right.y
        })) {
            self.layer_inputs.push(LayerInput {
                hitboxes: start..end,
                viewport,
                layout_owner: None,
                geometry: None,
            });
        }
    }

    /// Bind the just-recorded group to the real Drawable prepaint owner.
    /// This is not inferred later from matching ranges or pixel bounds.
    pub(crate) fn layer_input_count(&self) -> usize { self.layer_inputs.len() }

    pub(crate) fn bind_layer_input_owner(&mut self, previous_len: usize, owner: Option<u64>) {
        if self.layer_inputs.len() == previous_len + 1 {
            self.layer_inputs.last_mut().expect("recorded input").layout_owner = owner;
        }
    }

    /// Record a fixed-viewport scroll input span. The epoch deliberately
    /// rejects nested clip scopes, even if their current intersection equals
    /// the viewport: that equality may stop holding when content moves.
    pub(crate) fn record_scroll_layer_input(
        &mut self,
        start: usize,
        viewport: ContentMask<Pixels>,
        offset: Point<Pixels>,
        visual_scale: f32,
        clip_epoch: u64,
    ) {
        let before = self.layer_inputs.len();
        self.record_layer_input(start, viewport.bounds);
        if self.layer_inputs.len() != before
            && self.input_clip_epoch == clip_epoch
            && visual_scale.is_finite()
            && visual_scale > 0.0
            && self.hitboxes.slices(start..self.hitboxes.len()).all(|(slice, _)|
                slice.iter().all(|hitbox| hitbox.content_mask == viewport))
        {
            self.layer_inputs.last_mut().expect("recorded input").geometry =
                Some(ScrollInputGeometry { offset, visual_scale });
        }
    }

    /// Carry only complete input groups. A partial splice may still replay
    /// individual hitboxes, but cannot claim the enclosing viewport.
    pub(super) fn carry_layer_inputs(&mut self, previous: &Self, source: Range<usize>) {
        let target = self.hitboxes.len();
        let first = previous.layer_inputs.partition_point(|layer| layer.hitboxes.end <= source.start);
        self.layer_inputs.extend(previous.layer_inputs[first..].iter()
            .take_while(|layer| layer.hitboxes.end <= source.end)
            .filter(|layer| layer.hitboxes.start >= source.start)
            .map(|layer| LayerInput {
                hitboxes: target + (layer.hitboxes.start - source.start)
                    ..target + (layer.hitboxes.end - source.start),
                viewport: layer.viewport,
                layout_owner: layer.layout_owner,
                geometry: layer.geometry,
            }));
    }

    /// Copy committed input without mutating its source. Nonzero placement
    /// is admitted only for one complete fixed-clip group. The caller must
    /// also prove scene coverage and refresh coordinate-capturing listeners
    /// before dispatching non-wheel input; this routine only moves geometry.
    pub(super) fn carry_input_span(
        &mut self,
        previous: &Self,
        source: Range<usize>,
        scroll_offset: Option<Point<Pixels>>,
    ) -> bool {
        if !previous.hitboxes.contains(&source) { return false; }
        if let Some(offset) = scroll_offset {
            let first = previous.layer_inputs.partition_point(|layer| layer.hitboxes.end < source.end);
            let mut matching = previous.layer_inputs[first..].iter()
                .take_while(|layer| layer.hitboxes.end == source.end)
                .filter(|layer| layer.hitboxes == source);
            let Some(layer) = matching.next() else { return false; };
            if matching.next().is_some() {
                return false;
            }
            let Some(geometry) = layer.geometry else { return false; };
            let delta = (offset - geometry.offset) * geometry.visual_scale;
            if !delta.x.0.is_finite() || !delta.y.0.is_finite() {
                return false;
            }
            if delta != Point::default() {
                let start = self.hitboxes.len();
                self.hitboxes.share(&previous.hitboxes, source.clone(), delta);
                self.layer_inputs.push(LayerInput {
                    hitboxes: start..self.hitboxes.len(),
                    viewport: layer.viewport,
                    layout_owner: layer.layout_owner,
                    geometry: Some(ScrollInputGeometry { offset, ..geometry }),
                });
                self.input_clip_epoch = self.input_clip_epoch.wrapping_add(1);
                return true;
            }
        }
        // Normal retained prepaint uses the exact existing coordinates.
        // Its parent cannot infer raw mask provenance from a replayed span.
        if !source.is_empty() {
            self.input_clip_epoch = self.input_clip_epoch.wrapping_add(1);
        }
        self.carry_layer_inputs(previous, source.clone());
        self.hitboxes.share(&previous.hitboxes, source, Point::default());
        true
    }

    pub(crate) fn hit_test(&self, position: Point<Pixels>) -> HitTest {
        let mut set_hover_hitbox_count = false;
        let mut hit_test = HitTest::default();
        let mut cursor = self.hitboxes.len();
        let mut layers = self.layer_inputs.iter().rev().peekable();
        'hitboxes: while cursor > 0 {
            // Traverse ordinary spans in one pass, and skip a whole clipped
            // scroll range when the pointer cannot reach any of its children.
            let mut start = 0;
            while let Some(layer) = layers.peek() {
                if layer.hitboxes.end > cursor {
                    layers.next();
                } else if layer.hitboxes.end == cursor {
                    let layer = layers.next().expect("peeked layer");
                    if !layer.viewport.contains(&position) {
                        cursor = layer.hitboxes.start;
                        continue 'hitboxes;
                    }
                } else {
                    start = layer.hitboxes.end;
                    break;
                }
            }
            for (slice, translation) in self.hitboxes
                .candidate_slices(start..cursor, position, Point::default()).rev()
            {
                for hitbox in slice.iter().rev() {
                let bounds = translation.bounds(hitbox.bounds).intersect(&hitbox.content_mask.bounds);
                if bounds.contains(&position) {
                    hit_test.ids.push(hitbox.id);
                    if !set_hover_hitbox_count
                        && hitbox.behavior == HitboxBehavior::BlockMouseExceptScroll
                    {
                        hit_test.hover_hitbox_count = hit_test.ids.len();
                        set_hover_hitbox_count = true;
                    }
                    if hitbox.behavior == HitboxBehavior::BlockMouse {
                        break 'hitboxes;
                    }
                }
                }
            }
            cursor = start;
        }
        if !set_hover_hitbox_count {
            hit_test.hover_hitbox_count = hit_test.ids.len();
        }
        hit_test
    }

    pub(crate) fn focus_path(&self) -> SmallVec<[FocusId; 8]> {
        self.focus
            .map(|focus_id| self.dispatch_tree.focus_path(focus_id))
            .unwrap_or_default()
    }

    /// Validates retained Fragment structure against this frame's immutable Paint generation.
    /// Structure is recorded with the authoritative operation stream.
    pub(crate) fn range_is_replayable(&self, range: Range<usize>) -> bool {
        crate::paint::retention::range_is_replayable(self.scene(), range)
    }

    pub(crate) fn finish(&mut self, prev_frame: &mut Self) {
        debug_assert!(
            self.retained_scene_index
                .values()
                .map(Entry::len)
                .sum::<usize>()
                == self.retained_scene_segments.len()
        );
        self.accessed_element_states.freeze();
        self.dispatch_tree.freeze();
        self.hitboxes.freeze();
        // A complete Frame is committed atomically, so speculative IME
        // transfers no longer need an abort journal after publication.
        self.replayed_input_handlers.clear();
        self.mouse_listeners.freeze();
        self.has_continuous_mouse_move_listener = self.mouse_listeners.has_continuous_move();
        // Finish the authoritative native operation stream.
        self.painter.finish_against_with_storage(prev_frame.scene());
    }

    /// Restore IME handlers transferred from the still-committed frame.
    pub(crate) fn rollback_replayed_input_handlers(&mut self, candidate: &mut Self) -> usize {
        self.input_handlers.rollback_replay(
            &candidate.input_handlers, &mut candidate.replayed_input_handlers,
        )
    }

    pub(super) fn retained_capacity(&self) -> usize {
        self.painter.construction_capacity()
            + self.accessed_element_states.capacity()
            + self.dispatch_tree.retained_capacity()
            + self.mouse_listeners.capacity()
            + self.mounted_scroll_sources.capacity()
            + self.hitboxes.capacity()
            + self.layer_inputs.capacity()
            + self.window_control_hitboxes.capacity()
            + self.deferred_draws.capacity()
            + self.input_handlers.capacity()
            + self.tooltip_requests.capacity()
            + self.cursor_styles.capacity()
            + self.retained_scene_segments.capacity()
            + self.retained_scene_index.capacity()
            + self.view_positions.get().map_or(0, FxHashMap::capacity)
            + self.view_retentions.capacity()
            + self.view_retention_records.capacity()
            + self.tab_stops.retained_capacity()
            + self.debug_container_capacity()
    }

    fn trim_retained_capacity(&mut self) {
        self.accessed_element_states.trim(false);
        self.dispatch_tree.trim_retained_capacity(false);
        if self.mouse_listeners.capacity() > FRAME_MIN_RETAINED_CAPACITY
            .max(self.mouse_listeners.len()).saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
        {
            self.mouse_listeners.shrink_to(FRAME_MIN_RETAINED_CAPACITY);
        }
        if self.mounted_scroll_sources.capacity() > FRAME_MIN_RETAINED_CAPACITY
            .max(self.mounted_scroll_sources.len()).saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
        {
            self.mounted_scroll_sources.shrink_to(FRAME_MIN_RETAINED_CAPACITY);
        }
        trim_frame_vec_capacity(
            &mut self.layer_inputs,
            FRAME_MIN_RETAINED_CAPACITY,
            FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER,
        );
        self.hitboxes.trim(false, FRAME_MIN_RETAINED_CAPACITY);
        trim_frame_vec_capacity(
            &mut self.window_control_hitboxes,
            FRAME_MIN_RETAINED_CAPACITY,
            FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER,
        );
        trim_frame_vec_capacity(
            &mut self.deferred_draws,
            FRAME_MIN_RETAINED_CAPACITY,
            FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER,
        );
        let input_handler_target = FRAME_MIN_RETAINED_CAPACITY.max(self.input_handlers.len());
        if self.input_handlers.capacity() > input_handler_target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER) {
            self.input_handlers.shrink_to(input_handler_target);
        }
        let tooltip_request_target = FRAME_MIN_RETAINED_CAPACITY.max(self.tooltip_requests.len());
        trim_frame_vec_capacity(
            &mut self.tooltip_requests,
            tooltip_request_target,
            FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER,
        );
        trim_frame_vec_capacity(
            &mut self.cursor_styles,
            FRAME_MIN_RETAINED_CAPACITY,
            FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER,
        );
        self.retained_scene_segments.trim(FRAME_MIN_RETAINED_CAPACITY, FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER);
        let index_target = FRAME_MIN_RETAINED_CAPACITY.max(self.retained_scene_index.len());
        if self.retained_scene_index.capacity()
            > index_target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
        {
            self.retained_scene_index.shrink_to(index_target);
        }
        let view_target = FRAME_MIN_RETAINED_CAPACITY.max(self.view_retentions.len());
        if self.view_retentions.capacity() > view_target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER) {
            self.view_retentions.shrink_to(view_target);
        }
        self.view_retention_records.trim(FRAME_MIN_RETAINED_CAPACITY, FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER);
        self.tab_stops.trim_retained_capacity(false);
    }

    /// Clears this scratch frame and adapts its retained capacity to the frame that just won the
    /// swap. Stable large pages keep their hot allocations; a large-to-small page transition
    /// returns only capacity that is far above the new working set.
    pub(crate) fn clear_for_reuse(&mut self, current: &Self) {
        // The active publication may still be on the renderer. Keep just the
        // backing arrays and give the owner one more frame to retire them.
        let spare = self.paint.as_ref()
            .filter(|paint| Arc::strong_count(paint) > 1)
            .map(|paint| paint.scene.paint_operations.spare_primitives(current.scene()));
        self.clear();
        self.spare_primitives = spare.unwrap_or_default();
        self.scroll_rows.trim_for_reuse(&current.scroll_rows);
        self.painter
            .trim_for_reuse(&current.painter, current.scene());

        macro_rules! trim_vec_against {
            ($field:ident) => {{
                let target = FRAME_MIN_RETAINED_CAPACITY.max(current.$field.len());
                if self.$field.capacity()
                    > target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
                {
                    self.$field.shrink_to(target);
                }
            }};
        }

        self.accessed_element_states.trim_for_reuse(&current.accessed_element_states);
        self.dispatch_tree.trim_for_reuse(&current.dispatch_tree);
        trim_vec_against!(mouse_listeners);
        trim_vec_against!(mounted_scroll_sources);
        self.hitboxes.trim_for_reuse(&current.hitboxes);
        trim_vec_against!(layer_inputs);
        trim_vec_against!(window_control_hitboxes);
        trim_vec_against!(deferred_draws);
        trim_vec_against!(input_handlers);
        trim_vec_against!(tooltip_requests);
        trim_vec_against!(cursor_styles);
        trim_vec_against!(retained_scene_segments);
        let index_target = FRAME_MIN_RETAINED_CAPACITY.max(current.retained_scene_index.len());
        if self.retained_scene_index.capacity()
            > index_target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
        {
            self.retained_scene_index.shrink_to(index_target);
        }

        trim_vec_against!(view_retention_records);
        let view_target = FRAME_MIN_RETAINED_CAPACITY.max(current.view_retentions.len());
        if self.view_retentions.capacity()
            > view_target.saturating_mul(FRAME_IDLE_TRIM_WATERMARK_MULTIPLIER)
        {
            self.view_retentions.shrink_to(view_target);
        }
        self.tab_stops.trim_for_reuse(&current.tab_stops);
    }

    /// Lower bound on retained metadata backing storage; excludes hash control
    /// bytes, Arc/Rc allocations, and allocator overhead. This is not RSS.
    pub(super) fn retained_metadata_inline_bytes(&self) -> usize {
        self.view_retentions.capacity()
            .saturating_mul(std::mem::size_of::<(u64, RecordId)>())
            .saturating_add(self.view_retention_records.retained_inline_bytes())
            .saturating_add(self.retained_scene_segments.retained_inline_bytes())
            .saturating_add(self.mounted_scroll_sources.retained_inline_bytes())
    }

    pub(super) fn trim_retained_capacity_for_level(&mut self, level: GpuiMemoryTrimLevel) {
        self.spare_primitives = Default::default();
        match level {
            GpuiMemoryTrimLevel::Light => self.trim_retained_capacity(),
            GpuiMemoryTrimLevel::Moderate | GpuiMemoryTrimLevel::Aggressive => {
                let floor = if matches!(level, GpuiMemoryTrimLevel::Aggressive) {
                    0
                } else {
                    FRAME_MIN_RETAINED_CAPACITY
                };
                self.accessed_element_states.trim(true);
                self.dispatch_tree
                    .trim_retained_capacity(matches!(level, GpuiMemoryTrimLevel::Aggressive));
                self.mouse_listeners.shrink_to(floor);
                self.mounted_scroll_sources.shrink_to(floor);
                self.hitboxes.trim(true, floor);
                self.layer_inputs.shrink_to(floor);
                self.window_control_hitboxes.shrink_to(floor);
                self.deferred_draws.shrink_to(floor);
                self.input_handlers.shrink_to(floor);
                self.tooltip_requests.shrink_to(floor);
                self.cursor_styles.shrink_to(floor);
                self.retained_scene_segments.shrink_to(floor);
                self.retained_scene_index.shrink_to(floor.max(self.retained_scene_index.len()));
                self.view_retentions.shrink_to(floor.max(self.view_retentions.len()));
                self.view_retention_records.shrink_to(floor.max(self.view_retention_records.len()));
                self.tab_stops
                    .trim_retained_capacity(matches!(level, GpuiMemoryTrimLevel::Aggressive));
                #[cfg(any(test, feature = "test-support"))]
                {
                    self.debug_bounds
                        .shrink_to(floor.max(self.debug_bounds.len()));
                    self.debug_bounds_records
                        .shrink_to(floor.max(self.debug_bounds_records.len()));
                }
                #[cfg(any(feature = "inspector", debug_assertions))]
                {
                    self.next_inspector_instance_ids
                        .shrink_to(floor.max(self.next_inspector_instance_ids.len()));
                    self.inspector_hitboxes
                        .shrink_to(floor.max(self.inspector_hitboxes.len()));
                }
            }
        }
    }

    fn debug_container_capacity(&self) -> usize {
        let capacity = 0;
        #[cfg(any(test, feature = "test-support"))]
        let capacity =
            capacity + self.debug_bounds.capacity() + self.debug_bounds_records.capacity();
        #[cfg(any(feature = "inspector", debug_assertions))]
        let capacity = capacity
            + self.next_inspector_instance_ids.capacity()
            + self.inspector_hitboxes.capacity();
        capacity
    }

}

fn trim_frame_vec_capacity<T>(vec: &mut Vec<T>, floor: usize, multiplier: usize) {
    if vec.capacity() > floor.saturating_mul(multiplier) {
        vec.shrink_to(floor);
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn boundary_candidate_rebases_dispatch_and_preserves_committed_frame() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let root = old.dispatch_tree.push_node();
        old.dispatch_tree.push_node(); // retired sibling
        old.dispatch_tree.pop_node();
        let kept = old.dispatch_tree.push_node();
        let owner = EntityId::from(71_u64);
        old.dispatch_tree.set_view_id(owner);
        let child = old.dispatch_tree.push_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.freeze();

        replacement.dispatch_tree.push_node();
        replacement.dispatch_tree.push_node();
        replacement.dispatch_tree.pop_node();
        replacement.dispatch_tree.pop_node();
        replacement.dispatch_tree.freeze();

        let bounds = Bounds::new(point(ScaledPixels(0.), ScaledPixels(0.)),
            size(ScaledPixels(16.), ScaledPixels(16.)));
        old.painter.insert_primitive(Quad {
            bounds, content_mask: ContentMask::new(bounds), ..Default::default()
        });
        old.painter.finish();
        let old_paint = old.publish(PaintGeometry::default(), None, true);
        replacement.painter.finish();
        let empty = RecordSplicePlan::new(0, 0, &[]).unwrap();
        let plan = RecordSplicePlan::new(4, 2, &[(1..2, 0..2)]).unwrap();
        let next = old.prepare_boundary_records(
            &replacement, &[], &empty, &empty, &plan, root, &empty, &empty, true,
        ).expect("independent child replacement");
        assert_eq!(next.dispatch.tree().len(), 5);
        assert_eq!(next.dispatch.tree().dispatch_path(DispatchNodeId(2)).as_slice(),
            &[root, DispatchNodeId(1), DispatchNodeId(2)]);
        assert_eq!(next.dispatch.tree().dispatch_path(DispatchNodeId(4)).as_slice(),
            &[root, DispatchNodeId(3), DispatchNodeId(4)]);
        assert!(next.dispatch.has_view_route(&old.dispatch_tree, owner));
        assert_eq!(next.hitboxes.len(), 0);
        assert!(next.state_access.is_none());
        assert!(next.callbacks.mouse.is_none());
        assert!(next.callbacks.ime.is_none());
        assert_eq!(next.paint.scene.len(), old.scene().len());
        assert!(std::ptr::eq(&next.paint.scene.quads[0], &old_paint.scene.quads[0]));
        assert_ne!(next.paint.scene.revision, old_paint.scene.revision);

        // A retained child cannot refer to a retired parent. The old
        // record stream and routes remain untouched after rejection.
        let orphan = RecordSplicePlan::new(4, 2, &[(2..3, 0..0)]).unwrap();
        assert!(old.prepare_boundary_records(
            &replacement, &[], &empty, &empty, &orphan, root, &empty, &empty, true,
        ).is_none());
        assert_eq!(old.dispatch_tree.len(), 4);
        assert_eq!(old.dispatch_tree.dispatch_path(child).as_slice(), &[root, kept, child]);
        assert!(old.dispatch_tree.has_view_route(owner));

        replacement.dispatch_tree.set_active_node(DispatchNodeId(0));
        replacement.dispatch_tree.set_view_id(owner);
        replacement.dispatch_tree.pop_node();
        replacement.dispatch_tree.freeze();
        assert!(old.prepare_boundary_records(
            &replacement, &[], &empty, &empty, &plan, root, &empty, &empty, true,
        ).is_none());
        assert!(old.dispatch_tree.has_view_route(owner));
    }

    #[test]
    fn boundary_mounted_reads_adopt_without_rebuilding_source_storage() {
        use crate::{MouseDownEvent, StateVersion, window::hitbox::MouseListener};
        use super::super::scroll_dependencies::MountedScrollSource;

        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let root = old.dispatch_tree.push_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.freeze();
        old.painter.finish();
        old.publish(PaintGeometry::default(), None, true);
        replacement.painter.finish();
        replacement.dispatch_tree.freeze();

        let owner = EntityId::from(1);
        let states = [StateVersion::placement(), StateVersion::placement()];
        for index in 0..64 {
            if index == 5 || index == 15 {
                let identity = old.mouse_listeners.next_occurrence();
                old.mounted_scroll_sources.push(MountedScrollSource::new_native(
                    identity, owner, &states[if index == 15 { 1 } else { 0 }],
                ));
            }
            old.mouse_listeners.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.mouse_listeners.freeze();
        for _ in 0..3 {
            replacement.mouse_listeners.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        let empty = RecordSplicePlan::new(0, 0, &[]).unwrap();
        let mouse = RecordSplicePlan::new(64, 3, &[(1..2, 0..3)]).unwrap();

        // Retiring even one mounted listener, or entering a fresh
        // mounted source, is not an eligible independent boundary.
        let cut = RecordSplicePlan::new(64, 3, &[(5..6, 0..3)]).unwrap();
        assert!(BoundaryCallbackCandidate::prepare(&old, &replacement, &cut, &empty).is_none());
        replacement.mounted_scroll_sources.push(MountedScrollSource::new_native(
            replacement.mouse_listeners.identity_at(0).unwrap(), owner, &states[0],
        ));
        assert!(BoundaryCallbackCandidate::prepare(&old, &replacement, &mouse, &empty).is_none());
        replacement.mounted_scroll_sources.clear();

        let allocation = &old.mounted_scroll_sources[0] as *const _;
        let capacity = old.mounted_scroll_sources.capacity();
        states[0].bump();
        states[1].bump();
        {
            let mut abandoned = BoundaryCallbackCandidate::prepare(&old, &replacement, &mouse, &empty).unwrap();
            assert!(abandoned.acknowledge_mounted_source(&old, 0, EntityId::from(2), &states[0]).is_none());
            abandoned.acknowledge_mounted_source(&old, 0, owner, &states[0]).unwrap();
            assert!(abandoned.acknowledge_mounted_source(&old, 0, owner, &states[0]).is_none());
        }
        assert!(old.mounted_scroll_sources.iter().all(|source| !source.unchanged()));

        let dispatch = RecordSplicePlan::new(1, 0, &[]).unwrap();
        let mut candidate = old.prepare_boundary_records(
            &replacement, &[], &empty, &empty, &dispatch, root, &mouse, &empty, true,
        ).unwrap();
        candidate.callbacks.acknowledge_mounted_source(&old, 0, owner, &states[0]).unwrap();
        assert_eq!(candidate.callbacks.mounted_reads.len(), 1);
        assert!(old.mounted_scroll_sources.iter().all(|source| !source.unchanged()));
        let retired = candidate.adopt(&mut old, &mut replacement).unwrap();
        assert_eq!(&old.mounted_scroll_sources[0] as *const _, allocation);
        assert_eq!(old.mounted_scroll_sources.capacity(), capacity);
        assert_eq!(old.mounted_scroll_sources[0].listener_position(&old.mouse_listeners), Some(7));
        assert_eq!(old.mounted_scroll_sources[1].listener_position(&old.mouse_listeners), Some(17));
        assert!(old.mounted_scroll_sources[0].unchanged());
        assert!(!old.mounted_scroll_sources[1].unchanged());
        assert_eq!(retired.mouse.len(), 64);
    }

    #[test]
    fn prepared_boundary_adopts_paint_and_dispatch_together() {
        let keymap = Rc::new(RefCell::new(crate::Keymap::default()));
        let actions = Rc::new(crate::ActionRegistry::default());
        let mut old = Frame::new(DispatchTree::new(keymap.clone(), actions.clone()));
        let mut replacement = Frame::new(DispatchTree::new(keymap, actions));
        let root = old.dispatch_tree.push_node();
        old.dispatch_tree.push_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.pop_node();
        old.dispatch_tree.freeze();
        replacement.dispatch_tree.push_node();
        replacement.dispatch_tree.push_node();
        replacement.dispatch_tree.pop_node();
        replacement.dispatch_tree.pop_node();
        replacement.dispatch_tree.freeze();
        old.painter.finish();
        let previous = old.publish(PaintGeometry::default(), None, true);
        replacement.painter.finish();
        let empty = RecordSplicePlan::new(0, 0, &[]).unwrap();
        let dispatch = RecordSplicePlan::new(2, 2, &[(1..2, 0..2)]).unwrap();
        let candidate = old.prepare_boundary_records(
            &replacement, &[], &empty, &empty, &dispatch, root, &empty, &empty, true,
        ).unwrap();
        let expected = candidate.paint.clone();
        let retired = candidate.adopt(&mut old, &mut replacement).unwrap();
        assert!(Arc::ptr_eq(&old.published_paint(), &expected));
        assert!(Arc::ptr_eq(retired.paint.as_ref().unwrap(), &previous));
        assert_eq!(old.dispatch_tree.len(), 3);
        assert_eq!(retired.dispatch.len(), 2);
        assert_eq!(old.dispatch_tree.dispatch_path(DispatchNodeId(2)).as_slice(),
            &[root, DispatchNodeId(1), DispatchNodeId(2)]);
        assert_eq!(old.input_clip_epoch, 1);
    }

    #[test]
    fn boundary_phase_spans_do_not_adopt_other_phase_insertions() {
        let plan = RecordSplicePlan::new(8, 4, &[(3..3, 0..2), (3..3, 2..4)]).unwrap();
        assert_eq!(plan.enclosing_edit_span(1..3, 0..1), Some(1..5));
        assert_eq!(plan.enclosing_edit_span(3..6, 1..2), Some(5..10));
        assert_eq!(plan.enclosing_edit_span(1..4, 0..1), None);
        assert_eq!(plan.enclosing_edit_span(3..3, 0..0), Some(3..3));
        assert_eq!(plan.enclosing_edit_span(3..3, 1..1), Some(5..5));
        assert_eq!(plan.enclosing_edit_span(3..3, 2..2), Some(7..7));
        assert_eq!(plan.enclosing_edit_span(2..4, 1..1), None);
        assert_eq!(plan.retained_span(3..3), None);
        assert_eq!(plan.edit_count(), 2);
    }

    #[test]
    fn scoped_view_domains_split_shared_phase_checkpoints() {
        let plan = RecordSplicePlan::new(8, 4, &[(3..3, 0..2), (3..3, 2..4)]).unwrap();
        let unchanged = RecordSplicePlan::new(8, 0, &[]).unwrap();
        let maps = BoundaryIndexSplices {
            scene: &plan, hitboxes: &plan, states: &plan, dispatch: &plan,
            mouse: &plan, ime: &unchanged, text: None,
            state_prepaint_edits: None, text_prepaint_edits: None,
        };
        let domain = |range: Range<usize>| RowDomainEdits {
            scene: range.clone(), dispatch: range.clone(), hitboxes: range.clone(),
            mouse: range.clone(), states: [range.clone(), range],
            ..Default::default()
        };
        let pre = |i| PrepaintStateIndex {
            hitboxes_index: i, dispatch_tree_index: i, accessed_element_states_index: i,
            ..Default::default()
        };
        let paint = |i| PaintIndex {
            scene_index: i, mouse_listeners_index: i, accessed_element_states_index: i,
            ..Default::default()
        };
        let a = domain(0..1);
        let b = domain(1..2);
        assert_eq!(maps.scoped_prepaint(&(pre(1)..pre(3)), &a).unwrap().end.hitboxes_index, 5);
        assert_eq!(maps.scoped_paint(&(paint(3)..paint(6)), &b).unwrap().start.scene_index, 5);
        let mut both = a.clone();
        both.append(&b).unwrap();
        assert_eq!(maps.scoped_paint(&(paint(1)..paint(6)), &both).unwrap().end.scene_index, 10);
        assert!(both.append(&a).is_none());
    }

    #[test]
    fn adjacent_layer_domains_claim_only_their_own_insertions() {
        let plan = RecordSplicePlan::new(8, 4, &[(3..3, 0..2), (3..3, 2..4)]).unwrap();
        let domains = [
            RowInputDomain { owner: 1, hitboxes: 1..3, edits: 0..1 },
            RowInputDomain { owner: 2, hitboxes: 3..6, edits: 1..2 },
        ];
        let layer = |owner, hitboxes| LayerInput {
            hitboxes,
            viewport: Bounds::default(),
            layout_owner: owner,
            geometry: None,
        };
        assert_eq!(plan.project_layer(&layer(Some(1), 1..3), &domains), Some(1..5));
        assert_eq!(plan.project_layer(&layer(Some(2), 3..6), &domains), Some(5..10));
        assert_eq!(plan.project_layer(&layer(None, 3..6), &domains), None);
        assert_eq!(plan.project_layer(&layer(None, 6..8), &domains), Some(10..12));
        let duplicate = [
            RowInputDomain { owner: 1, hitboxes: 1..3, edits: 0..1 },
            RowInputDomain { owner: 1, hitboxes: 1..3, edits: 1..2 },
        ];
        assert_eq!(plan.project_layer(&layer(Some(1), 1..3), &duplicate), None);
    }

    #[test]
    fn enclosing_and_replacement_spans_have_explicit_ownership() {
        let plan = RecordSplicePlan::new(10, 3, &[(2..2, 0..1), (4..6, 1..3)]).unwrap();
        assert_eq!(plan.enclosing_span(2..6), Some(2..7));
        assert_eq!(plan.enclosing_span(0..10), Some(0..11));
        assert_eq!(plan.enclosing_span(3..9), None);
        assert_eq!(plan.retained_span(2..2), None);
        assert_eq!(plan.replacement_span(1..3), Some(5..7));
        assert_eq!(plan.replacement_span(1..1), None);
        let repeated = RecordSplicePlan::new(4, 2, &[(1..2, 0..2), (3..4, 0..2)]).unwrap();
        assert_eq!(repeated.replacement_span(0..1), None);
        let inserted = RecordSplicePlan::new(0, 2, &[(0..0, 0..2)]).unwrap();
        assert_eq!(inserted.enclosing_span(0..0), Some(0..2));
    }

    #[test]
    fn boundary_indices_relocate_each_stream_without_guessing_empty_ownership() {
        let scene = RecordSplicePlan::new(10, 2, &[(2..3, 0..2)]).unwrap();
        let hitboxes = RecordSplicePlan::new(10, 0, &[(2..4, 0..0)]).unwrap();
        let states = RecordSplicePlan::new(10, 3, &[(1..1, 0..3)]).unwrap();
        let dispatch = RecordSplicePlan::new(10, 1, &[(2..5, 0..1)]).unwrap();
        let maps = BoundaryIndexSplices {
            scene: &scene, hitboxes: &hitboxes, states: &states, state_prepaint_edits: None, dispatch: &dispatch,
            mouse: &states, ime: &scene, text: None, text_prepaint_edits: None,
        };
        let pre = PrepaintStateIndex {
            hitboxes_index: 5, dispatch_tree_index: 6, accessed_element_states_index: 7,
            tooltips_index: 2, ..Default::default()
        }..PrepaintStateIndex {
            hitboxes_index: 7, dispatch_tree_index: 8, accessed_element_states_index: 9,
            tooltips_index: 3, ..Default::default()
        };
        let moved = maps.retained_prepaint(&pre).unwrap();
        assert_eq!(moved.start.hitboxes_index..moved.end.hitboxes_index, 3..5);
        assert_eq!(moved.start.dispatch_tree_index..moved.end.dispatch_tree_index, 4..6);
        assert_eq!(moved.start.accessed_element_states_index..moved.end.accessed_element_states_index, 10..12);
        assert_eq!(moved.start.tooltips_index..moved.end.tooltips_index, 2..3);
        let paint = PaintIndex { scene_index: 4, accessed_element_states_index: 5,
            mouse_listeners_index: 5, input_handlers_index: 4, ..Default::default() }
            ..PaintIndex { scene_index: 8, accessed_element_states_index: 9,
                mouse_listeners_index: 7, input_handlers_index: 8, ..Default::default() };
        let moved = maps.retained_paint(&paint).unwrap();
        assert_eq!(moved.start.scene_index..moved.end.scene_index, 5..9);
        assert_eq!(moved.start.mouse_listeners_index..moved.end.mouse_listeners_index, 8..10);
        assert_eq!(moved.start.input_handlers_index..moved.end.input_handlers_index, 5..9);
        assert_eq!(moved.start.accessed_element_states_index..moved.end.accessed_element_states_index, 8..12);
        assert_eq!(states.retained_span(1..1), None);
        assert_eq!(hitboxes.retained_span(3..3), None);
        assert_eq!(hitboxes.retained_span(4..4), Some(2..2));
        assert_eq!(scene.retained_span(2..2), Some(2..2));
        assert_eq!(scene.retained_span(3..3), Some(4..4));
    }

    #[test]
    fn native_frame_publication_survives_frame_retirement() {
        let keymap = Rc::new(RefCell::new(crate::input::Keymap::default()));
        let actions = Rc::new(crate::input::ActionRegistry::default());
        let mut frame = Frame::new(DispatchTree::new(keymap, actions));
        frame.painter.finish();
        let paint = frame.publish(PaintGeometry::default(), None, true);
        let proof = Arc::downgrade(&paint);
        frame.clear();
        assert!(proof.upgrade().is_some());
        drop(paint);
        assert!(proof.upgrade().is_none());
    }

    #[test]
    fn optional_owner_splice_defers_retirement_until_after_publication() {
        struct Owner(usize, Rc<Cell<usize>>);
        impl Drop for Owner {
            fn drop(&mut self) { self.1.set(self.1.get() + 1); }
        }
        let drops = Rc::new(Cell::new(0));
        let mut old = InputHandlerStore::default();
        let mut new = InputHandlerStore::default();
        old.push(Some(Owner(0, drops.clone())));
        old.push(None);
        old.push(Some(Owner(2, drops.clone())));
        new.push(Some(Owner(3, drops.clone())));
        new.push(None);
        new.push(Some(Owner(5, drops.clone())));
        let plan = RecordSplicePlan::new(3, 3, &[(1..3, 0..2)]).unwrap();
        let retained = old.capture_span(0..1).unwrap();
        let replaced = old.capture_span(1..3).unwrap();
        let result = old.with_spliced_records(&new, &plan).unwrap();
        assert_eq!(result.resolve_span(retained), Some(0..1));
        assert!(result.resolve_span(replaced).is_none());
        assert_eq!(drops.get(), 0);
        drop(old);
        drop(new);
        assert_eq!(drops.get(), 2);
        assert_eq!(result.take(0).unwrap().0, 0);
        assert_eq!(result.take(1).unwrap().0, 3);
        assert!(result.take(2).is_none());
        drop(result);
        assert_eq!(drops.get(), 4);
    }

    #[test]
    fn closed_coverage_rejects_interior_edits_and_ambiguous_empty_checkpoints() {
        let shift = RecordSplicePlan::new(40, 4, &[(2..3, 0..4)]).unwrap();
        assert!(shift.preserves_closed_coverage(12..20, false));
        assert!(!shift.preserves_closed_coverage(12..20, true));
        assert!(shift.preserves_closed_coverage(24..24, false));
        assert!(!shift.preserves_closed_coverage(24..24, true));
        let replace = RecordSplicePlan::new(40, 1, &[(14..15, 0..1)]).unwrap();
        assert!(!replace.preserves_closed_coverage(12..20, false));
        assert!(replace.preserves_closed_coverage(20..28, true));
        assert!(!replace.preserves_closed_coverage(15..15, false));
        let insert = RecordSplicePlan::new(40, 1, &[(12..12, 0..1)]).unwrap();
        assert!(!insert.preserves_closed_coverage(12..20, false));
        assert!(!insert.preserves_closed_coverage(4..12, false));
        assert!(!insert.preserves_closed_coverage(12..12, false));
        assert!(insert.preserves_closed_coverage(20..22, false));
        assert!(!insert.preserves_closed_coverage(25..20, false));
    }

    #[test]
    fn record_splice_plan_maps_retained_intervals_without_crossing_edits() {
        let plan = RecordSplicePlan::new(12, 6, &[
            (2..2, 0..2), (4..7, 2..3), (9..10, 3..6),
        ]).unwrap();
        assert_eq!(plan.len(), 14);
        assert_eq!(plan.retained_range(0..2), Some(0..2));
        assert_eq!(plan.retained_range(2..4), Some(4..6));
        assert_eq!(plan.retained_range(7..9), Some(7..9));
        assert_eq!(plan.retained_range(10..12), Some(12..14));
        assert_eq!(plan.retained_range(1..3), None);
        assert_eq!(plan.retained_range(3..5), None);
        assert_eq!(plan.retained_range(5..6), None);
        assert_eq!(plan.retained_range(2..2), None);
        assert_eq!(plan.retained_range(12..13), None);
        assert!(RecordSplicePlan::new(5, 3, &[(0..3, 0..1), (2..4, 1..2)]).is_none());
        assert!(RecordSplicePlan::new(5, 3, &[(0..1, 0..4)]).is_none());
        assert!(RecordSplicePlan::new(usize::MAX, 1, &[(0..0, 0..1)]).is_none());
    }

    #[test]
    fn record_splice_plan_matches_all_small_retained_singletons() {
        for a in 0..=5 {
            for b in a..=5 {
                for c in b..=5 {
                    for d in c..=5 {
                        for n in 0..=2 {
                            for m in 0..=2 {
                                let plan = RecordSplicePlan::new(5, 2, &[
                                    (a..b, 0..n), (c..d, 0..m),
                                ]).unwrap();
                                let mut result = Vec::new();
                                plan.visit_ranges(|source, range| {
                                    result.extend(range.map(|i| match source {
                                        SpliceSource::Retained => Some(i),
                                        SpliceSource::Replacement => None,
                                    }));
                                });
                                assert_eq!(result.len(), plan.len());
                                for i in 0..5 {
                                    let expected = result.iter().position(|record| *record == Some(i))
                                        .map(|index| index..index + 1);
                                    assert_eq!(plan.retained_range(i..i + 1), expected);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn aborted_candidate_restores_noncloneable_input_handler_ownership() {
        let mut committed = InputHandlerStore::default();
        committed.push(Some(String::from("IME")));
        committed.push(None);
        committed.push(Some(String::from("Text")));
        let mut speculative = InputHandlerStore::default();
        speculative.push(committed.take(0));
        speculative.push(committed.take(2));
        let mut transfers = vec![(0, 0), (2, 1)];
        assert_eq!(committed.rollback_replay(&speculative, &mut transfers), 2);
        assert_eq!(committed.take(0).as_deref(), Some("IME"));
        assert!(committed.take(1).is_none());
        assert_eq!(committed.take(2).as_deref(), Some("Text"));
        assert!(speculative.take(0).is_none() && speculative.take(1).is_none());
        assert!(transfers.is_empty());
    }

    #[test]
    fn rollback_does_not_take_a_fresh_input_handler_without_a_replay_record() {
        let mut committed = InputHandlerStore::default();
        committed.push(None::<u64>);
        let mut candidate = InputHandlerStore::default();
        candidate.push(Some(17));
        let mut transfers = Vec::new();
        assert_eq!(committed.rollback_replay(&candidate, &mut transfers), 0);
        assert_eq!(candidate.take(0), Some(17));
    }

    #[test]
    fn published_paint_moves_without_copying_and_next_build_is_independent() {
        let mut frame = Frame::new(DispatchTree::new(Default::default(), Default::default()));
        let mut previous = Frame::new(DispatchTree::new(Default::default(), Default::default()));
        let bounds = crate::bounds(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            size(ScaledPixels(16.), ScaledPixels(16.)),
        );
        let quad = Quad {
            bounds,
            content_mask: ContentMask::new(bounds),
            ..Default::default()
        };
        frame.painter.insert_primitive(quad);
        let original = frame.painter.paint_operations.storage_identity(0);
        frame.finish(&mut previous);
        let paint = frame.publish(PaintGeometry::default(), None, true);
        let operation = paint.scene.paint_operations.storage_identity(0);
        assert_eq!(original, operation, "publication moves existing payload");
        {
            let mut presentation = crate::window::state::PresentationState::default();
            presentation.publish_pending(Arc::clone(&paint), []);
            assert!(presentation.activate_pending());
            let packet = PresentationPacket::new(
                presentation.active_paint().expect("active Paint"),
                [],
                [],
                Instant::now(),
                DirtyRegion::empty(),
                crate::BackdropBlurDamagePlan::default(),
                PartialPresentMode::FullRedraw,
            );
            assert!(
                Arc::ptr_eq(&paint, &packet.paint),
                "queue and renderer consume the original publication"
            );
        }
        assert!(frame.painter.paint_operations.views().next().is_none());
        frame.clear();
        frame.painter.insert_primitive(quad);
        assert_eq!(paint.scene.len(), 1);
        assert_eq!(paint.scene.paint_operations.storage_identity(0), operation);
        assert_eq!(Arc::strong_count(&paint), 1);
    }
}
