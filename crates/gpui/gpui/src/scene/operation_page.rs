//! Physical ordered operation pages: compact tags plus typed payloads.
//! Indices are local to their immutable owner, not to the Scene or frame.
use super::*;
use super::operations::{ScopeChange, ScopeSummary};
use crate::{Bounds, ScaledPixels};
use super::primitive_stream::{DrawPermutation, Ordered};
use std::{mem::size_of, ops::{Index, Range}, sync::Arc};

/// Empty typed pages need only one nullable pointer. A nonempty page can
/// publish its actual allocation to the sorted draw stream without retaining
/// the operation page or allocating another primitive vector.
#[derive(Clone)]
struct TypedPayload<T>(Option<Arc<Vec<T>>>);

impl<T> Default for TypedPayload<T> {
    fn default() -> Self { Self(None) }
}

impl<T> TypedPayload<T> {
    fn len(&self) -> usize { self.0.as_ref().map_or(0, |v| v.len()) }
    fn capacity(&self) -> usize { self.0.as_ref().map_or(0, |v| v.capacity()) }
    // Hold only plain primitive arrays across presentation, never the Paint
    // or its resources. Drop large buffers after a smaller frame.
    fn spare(&self, demand: usize) -> Self {
        if self.capacity() <= demand.saturating_mul(2) {
            Self(self.0.clone())
        } else {
            Self::default()
        }
    }

    fn reclaim(&mut self, mut spare: Self) {
        if spare.capacity() > self.capacity() {
            spare.clear();
            if spare.0.is_some() {
                *self = spare;
            }
        }
    }

    fn push(&mut self, value: T) {
        Arc::get_mut(self.0.get_or_insert_with(|| Arc::new(Vec::new())))
            .expect("mutable operation payload must be unique")
            .push(value);
    }
    fn clear(&mut self) {
        if let Some(owner) = &mut self.0
            && let Some(values) = Arc::get_mut(owner)
        {
            values.clear();
        } else {
            self.0 = None;
        }
    }
    fn shrink_to(&mut self, floor: usize) {
        if let Some(owner) = &mut self.0
            && let Some(values) = Arc::get_mut(owner)
        {
            values.shrink_to(floor);
        }
    }
}

impl<T> Index<usize> for TypedPayload<T> {
    type Output = T;
    fn index(&self, index: usize) -> &T {
        &self.0.as_ref().expect("nonempty typed payload")[index]
    }
}

impl<T: Ordered + PartialEq> TypedPayload<T> {
    /// Directly share sorted physical ranges, including a logical permutation
    /// when the sorted slots can be represented by a bounded number of runs.
    fn share_sorted_run(
        &self,
        indices: &[OperationIndex],
        kind: u32,
        stream: &mut PrimitiveStream<T>,
    ) -> bool {
        let Some(owner) = &self.0 else { return false };
        let Some(first) = indices.first() else { return false };
        let start = first.slot();
        if indices.iter().enumerate().all(|(i, index)| {
            index.kind() == kind && index.slot() == start + i
        }) {
            let range = start..start + indices.len();
            if owner[range.clone()].is_sorted_by_key(T::sort_key) {
                stream.share_sorted_page(owner, range);
                return true;
            }
        }

        // The logical sequence may be permuted relative to the already
        // sorted physical page. Sort narrow operation slots, not primitives.
        // Preserve logical insertion order for equal keys.
        if indices.iter().any(|index| index.kind() != kind) {
            return false;
        }
        let mut slots: Vec<_> = indices.iter().map(|index| index.slot()).collect();
        slots.sort_by_key(|&slot| owner[slot].sort_key());
        let mut ranges = smallvec::SmallVec::<[Range<usize>; 8]>::new();
        // Bound descriptor and encoder fragmentation, not just payload bytes.
        // A rejected candidate has not mutated the destination stream.
        let max_runs = (slots.len() / 4).max(8).min(
            (slots.len().saturating_mul(size_of::<T>()) / (4 * size_of::<usize>())).max(1),
        );
        for slot in slots {
            if let Some(last) = ranges.last_mut()
                && last.end == slot
            {
                last.end += 1;
            } else {
                if ranges.len() >= max_runs { return false; }
                ranges.push(slot..slot + 1);
            }
        }
        for range in ranges {
            stream.share_sorted_page(owner, range);
        }
        true
    }

    /// The window painter records draw payload exactly once. The independent
    /// Scene builder still supports immediate draw reads; it can only adopt
    /// the operation allocation when its original sequence agrees.
    fn publish_sorted(
        &mut self,
        indices: &mut [OperationIndex],
        kind: u32,
        stream: &mut PrimitiveStream<T>,
        scratch: &mut DrawPermutation,
        exclusive: bool,
    ) {
        let Some(owner) = &mut self.0 else { return };
        let Some(values) = Arc::get_mut(owner) else {
            assert!(!exclusive, "unpublished draw page must have unique ownership");
            return;
        };
        if values.is_empty() || (!exclusive && !stream.matches_fresh_pending(values)) {
            return;
        }
        scratch.apply(values, |target| {
            for index in indices {
                if index.kind() == kind {
                    *index = OperationIndex::new(kind, target[index.slot()] as usize);
                }
            }
        });
        if exclusive {
            stream.share_sorted_page(owner, 0..owner.len());
        } else {
            stream.adopt_fresh_sorted(Arc::clone(owner));
        }
    }
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct OperationIndex(u32);

impl OperationIndex {
    const SLOT_MASK: u32 = (1 << 28) - 1;
    fn new(kind: u32, slot: usize) -> Self {
        let slot = u32::try_from(slot).expect("paint page slot overflow");
        assert!(slot <= Self::SLOT_MASK, "paint page slot overflow");
        Self((kind << 28) | slot)
    }

    fn kind(self) -> u32 { self.0 >> 28 }
    fn slot(self) -> usize { (self.0 & Self::SLOT_MASK) as usize }
}

/// All payload vectors are contiguous. Empty kinds allocate no payload.
/// Sharing a logical range retains its page owner and its stable local slots.
#[derive(Clone, Default)]
pub(super) struct OperationPage {
    indices: Vec<OperationIndex>,
    scope_offsets: Vec<usize>,
    scope: ScopeSummary,
    // A compacted logical page may reference only some slots of an original
    // typed allocation. Dense builders need no per-operation coverage walk.
    sparse_typed: u8,
    shadows: TypedPayload<Shadow>,
    quads: TypedPayload<Quad>,
    paths: Vec<Path<ScaledPixels>>,
    underlines: Vec<Underline>,
    mono: TypedPayload<MonochromeSprite>,
    poly: TypedPayload<PolychromeSprite>,
    surfaces: Vec<PaintSurface>,
    backdrop: Vec<PaintBackdropBlur>,
    blurs: Vec<PaintBlur>,
    extensions: Vec<PaintRendererExtension>,
    scrolls: Vec<crate::window::scroll_paint::ScrollPlacement>,
    layers: Vec<Bounds<ScaledPixels>>,
    captures: Vec<BlurCapture>,
}

#[derive(Default)]
pub(crate) struct SparePrimitives {
    quads: TypedPayload<Quad>,
    mono: TypedPayload<MonochromeSprite>,
}

impl SparePrimitives {
    pub(crate) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        use crate::diagnostics::frame_storage::Kind;
        if let Some(owner) = &self.quads.0 {
            accounting.add(owner, Kind::Primitive);
        }
        if let Some(owner) = &self.mono.0 {
            accounting.add(owner, Kind::Primitive);
        }
    }
}

impl OperationPage {
    pub(super) fn spare_primitives(&self, current: &Scene) -> SparePrimitives {
        SparePrimitives {
            quads: self.quads.spare(current.quads.len()),
            mono: self.mono.spare(current.monochrome_sprites.len()),
        }
    }

    pub(super) fn reclaim_primitives(&mut self, spare: SparePrimitives) {
        self.quads.reclaim(spare.quads);
        self.mono.reclaim(spare.mono);
    }

    pub(super) fn len(&self) -> usize { self.indices.len() }
    pub(super) fn is_empty(&self) -> bool { self.indices.is_empty() }
    pub(super) fn is_scroll_only(&self) -> bool {
        self.indices.len() == self.scrolls.len()
    }
    pub(super) fn capacity(&self) -> usize { self.indices.capacity() }

    fn scope_change(&self, index: usize) -> ScopeChange {
        match self.indices[index].kind() {
            10 => ScopeChange::DeferredScroll,
            11 => ScopeChange::StartLayer,
            12 => ScopeChange::StartBlur,
            13 => ScopeChange::EndLayer,
            14 => ScopeChange::EndBlur,
            _ => ScopeChange::of(self.view(index)),
        }
    }

    pub(super) fn scope_events(&self, range: Range<usize>, mask: u8) -> impl Iterator<Item = (usize, ScopeChange)> + '_ {
        debug_assert!(range.start <= range.end && range.end <= self.len());
        // A dense marker page already encodes all positions implicitly.
        // Mixed pages alone need a sparse physical offset directory.
        let dense = if self.is_scroll_only() && mask & ScopeChange::DeferredScroll.mask() != 0 {
            range.clone()
        } else { 0..0 };
        dense.map(|index| (index, ScopeChange::DeferredScroll))
            .chain(self.scope_offsets(&range, mask).iter().filter_map(move |&index| {
                let change = self.scope_change(index);
                (change.mask() & mask != 0).then_some((index, change))
            }))
    }

    fn scope_offsets(&self, range: &Range<usize>, mask: u8) -> &[usize] {
        if self.scope.flags & mask == 0 { return &[]; }
        let first = self.scope_offsets.partition_point(|index| *index < range.start);
        let end = self.scope_offsets.partition_point(|index| *index < range.end);
        &self.scope_offsets[first..end]
    }

    pub(super) fn visit_animation_candidates(
        &self,
        range: Range<usize>,
        mut visit: impl FnMut(PaintOperationRef<'_>),
    ) {
        let offsets = self.scope_offsets(&range, super::operations::ANIMATION_SCOPE_MASK);
        let visit = |index| visit(self.view(index));
        // A contiguous pass avoids an indirect index load on animation-heavy pages.
        if offsets.len() > range.len() / 2 {
            range.for_each(visit);
        } else {
            offsets.iter().copied().for_each(visit);
        }
    }

    pub(super) fn scope_summary(&self, range: Range<usize>) -> ScopeSummary {
        debug_assert!(range.start <= range.end && range.end <= self.len());
        if range.is_empty() || self.scope.flags == 0 { return ScopeSummary::default(); }
        if (range.start == 0 && range.end == self.len()) || self.is_scroll_only() { return self.scope; }
        let mut summary = ScopeSummary::default();
        for (_, change) in self.scope_events(range, u8::MAX) { summary.append(change); }
        summary
    }

    /// Publication preserves logical operation order while draw streams borrow
    /// the very same typed allocations in physical sorted order.
    #[cfg(test)]
    pub(super) fn publish_fresh_draw_payloads(
        &mut self,
        shadows: &mut PrimitiveStream<Shadow>,
        quads: &mut PrimitiveStream<Quad>,
        mono: &mut PrimitiveStream<MonochromeSprite>,
    ) {
        self.publish_draw_payloads(shadows, quads, mono, &mut PrimitiveStream::default(), &mut DrawPermutation::default(), false);
    }

    pub(super) fn publish_draw_payloads(
        &mut self,
        shadows: &mut PrimitiveStream<Shadow>,
        quads: &mut PrimitiveStream<Quad>,
        mono: &mut PrimitiveStream<MonochromeSprite>,
        poly: &mut PrimitiveStream<PolychromeSprite>,
        scratch: &mut DrawPermutation,
        exclusive: bool,
    ) {
        self.shadows.publish_sorted(&mut self.indices, 0, shadows, scratch, exclusive);
        self.quads.publish_sorted(&mut self.indices, 1, quads, scratch, exclusive);
        self.mono.publish_sorted(&mut self.indices, 4, mono, scratch, exclusive);
        self.poly.publish_sorted(&mut self.indices, 5, poly, scratch, exclusive);
    }

    pub(super) fn share_quad_run(
        &self, range: Range<usize>, stream: &mut PrimitiveStream<Quad>,
    ) -> bool {
        self.quads.share_sorted_run(&self.indices[range], 1, stream)
    }

    pub(super) fn share_mono_run(
        &self, range: Range<usize>, stream: &mut PrimitiveStream<MonochromeSprite>,
    ) -> bool {
        self.mono.share_sorted_run(&self.indices[range], 4, stream)
    }

    pub(super) fn share_poly_run(
        &self, range: Range<usize>, stream: &mut PrimitiveStream<PolychromeSprite>,
    ) -> bool {
        self.poly.share_sorted_run(&self.indices[range], 5, stream)
    }

    pub(super) fn collect_pending_poly_tiles(&self, ids: &mut collections::FxHashSet<(crate::AtlasTextureId, u32)>) {
        if let Some(owner) = &self.poly.0 {
            ids.extend(owner.iter().map(|sprite| (sprite.tile.texture_id, sprite.tile.tile_id.0)));
        }
    }

    pub(super) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        use crate::diagnostics::frame_storage::Kind;
        accounting.add(&self.indices, Kind::Operation);
        accounting.add(&self.scope_offsets, Kind::Descriptor);
        accounting.add(&self.layers, Kind::Operation);
        accounting.add(&self.captures, Kind::Operation);
        accounting.add(&self.scrolls, Kind::Operation);
        if let Some(owner) = &self.shadows.0 {
            accounting.add(owner, Kind::Primitive);
        }
        if let Some(owner) = &self.quads.0 {
            accounting.add(owner, Kind::Primitive);
        }
        if let Some(owner) = &self.mono.0 {
            accounting.add(owner, Kind::Primitive);
        }
        if let Some(owner) = &self.poly.0 {
            accounting.add(owner, Kind::Primitive);
        }
        accounting.add(&self.paths, Kind::Primitive);
        accounting.add(&self.underlines, Kind::Primitive);
        accounting.add(&self.surfaces, Kind::Primitive);
        accounting.add(&self.backdrop, Kind::Primitive);
        accounting.add(&self.blurs, Kind::Primitive);
        accounting.add(&self.extensions, Kind::Primitive);
    }

    pub(super) fn capacity_bytes(&self) -> usize {
        self.indices.capacity().saturating_mul(size_of::<OperationIndex>())
            .saturating_add(self.scope_offsets.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.shadows.capacity().saturating_mul(size_of::<Shadow>()))
            .saturating_add(self.quads.capacity().saturating_mul(size_of::<Quad>()))
            .saturating_add(self.paths.capacity().saturating_mul(size_of::<Path<ScaledPixels>>()))
            .saturating_add(self.underlines.capacity().saturating_mul(size_of::<Underline>()))
            .saturating_add(self.mono.capacity().saturating_mul(size_of::<MonochromeSprite>()))
            .saturating_add(self.poly.capacity().saturating_mul(size_of::<PolychromeSprite>()))
            .saturating_add(self.surfaces.capacity().saturating_mul(size_of::<PaintSurface>()))
            .saturating_add(self.backdrop.capacity().saturating_mul(size_of::<PaintBackdropBlur>()))
            .saturating_add(self.blurs.capacity().saturating_mul(size_of::<PaintBlur>()))
            .saturating_add(self.extensions.capacity().saturating_mul(size_of::<PaintRendererExtension>()))
            .saturating_add(self.scrolls.capacity().saturating_mul(size_of::<crate::window::scroll_paint::ScrollPlacement>()))
            .saturating_add(self.layers.capacity().saturating_mul(size_of::<Bounds<ScaledPixels>>()))
            .saturating_add(self.captures.capacity().saturating_mul(size_of::<BlurCapture>()))
    }

    pub(super) fn clear(&mut self) {
        self.indices.clear();
        self.scope_offsets.clear();
        self.scope = ScopeSummary::default();
        self.sparse_typed = 0;
        self.shadows.clear();
        self.quads.clear();
        self.paths.clear();
        self.underlines.clear();
        self.mono.clear();
        self.poly.clear();
        self.surfaces.clear();
        self.backdrop.clear();
        self.blurs.clear();
        self.extensions.clear();
        self.scrolls.clear();
        self.layers.clear();
        self.captures.clear();
    }

    pub(super) fn shrink_to(&mut self, floor: usize) {
        self.indices.shrink_to(floor);
        self.scope_offsets.shrink_to(floor.min(self.scope_offsets.capacity()));
        self.shadows.shrink_to(floor.min(self.shadows.capacity()));
        self.quads.shrink_to(floor.min(self.quads.capacity()));
        self.paths.shrink_to(floor.min(self.paths.capacity()));
        self.underlines.shrink_to(floor.min(self.underlines.capacity()));
        self.mono.shrink_to(floor.min(self.mono.capacity()));
        self.poly.shrink_to(floor.min(self.poly.capacity()));
        self.surfaces.shrink_to(floor.min(self.surfaces.capacity()));
        self.backdrop.shrink_to(floor.min(self.backdrop.capacity()));
        self.blurs.shrink_to(floor.min(self.blurs.capacity()));
        self.extensions.shrink_to(floor.min(self.extensions.capacity()));
        self.scrolls.shrink_to(floor.min(self.scrolls.capacity()));
        self.layers.shrink_to(floor.min(self.layers.capacity()));
        self.captures.shrink_to(floor.min(self.captures.capacity()));
    }

    pub(super) fn push(&mut self, operation: PaintOperation) {
        macro_rules! store {
            ($kind:expr, $field:ident, $value:expr) => {{
                let index = OperationIndex::new($kind, self.$field.len());
                self.$field.push($value);
                index
            }};
        }
        let was_dense = self.is_scroll_only();
        let index = match operation {
            PaintOperation::Primitive(Primitive::Shadow(value)) => store!(0, shadows, value),
            PaintOperation::Primitive(Primitive::Quad(value)) => store!(1, quads, value),
            PaintOperation::Primitive(Primitive::Path(value)) => store!(2, paths, value),
            PaintOperation::Primitive(Primitive::Underline(value)) => store!(3, underlines, value),
            PaintOperation::Primitive(Primitive::MonochromeSprite(value)) => store!(4, mono, value),
            PaintOperation::Primitive(Primitive::PolychromeSprite(value)) => store!(5, poly, value),
            PaintOperation::Primitive(Primitive::Surface(value)) => store!(6, surfaces, value),
            PaintOperation::Primitive(Primitive::BackdropBlur(value)) => store!(7, backdrop, value),
            PaintOperation::Primitive(Primitive::Blur(value)) => store!(8, blurs, value),
            PaintOperation::Primitive(Primitive::RendererExtension(value)) => store!(9, extensions, value),
            PaintOperation::DeferredScroll(value) => store!(10, scrolls, value),
            PaintOperation::StartLayer(value) => store!(11, layers, value),
            PaintOperation::StartBlur(value) => store!(12, captures, value),
            PaintOperation::EndLayer => OperationIndex::new(13, 0),
            PaintOperation::EndBlur => OperationIndex::new(14, 0),
        };
        // Compaction can mix a previously dense marker prefix with
        // ordinary draws or scopes. Materialize its local offsets once.
        if was_dense && index.kind() != 10 {
            self.scope_offsets.extend(0..self.indices.len());
        }
        self.indices.push(index);
        let position = self.indices.len() - 1;
        let change = self.scope_change(position);
        if change != ScopeChange::None {
            if !self.is_scroll_only() { self.scope_offsets.push(position); }
            self.scope.append(change);
        }
    }

    /// Rebind committed draw payloads to one enclosing layer. The indices
    /// preserve logical insertion order even after the source was sorted.
    pub(super) fn replay_layer_draws(
        &mut self,
        source: &Self,
        range: Range<usize>,
        order: DrawOrder,
    ) -> usize {
        let start = self.indices.len();
        let was_dense = self.is_scroll_only();
        let source_start = range.start;
        let mut indices = source.indices[range].iter().peekable();
        macro_rules! append {
            ($kind:literal, $field:ident) => {{
                let values = Arc::get_mut(self.$field.0.get_or_insert_with(Arc::default))
                    .expect("mutable operation payload must be unique");
                while let Some(index) = indices.next_if(|index| index.kind() == $kind) {
                    let mut value = source.$field[index.slot()];
                    value.order = order;
                    self.indices.push(OperationIndex::new($kind, values.len()));
                    values.push(value);
                }
            }};
        }
        while let Some(index) = indices.peek() {
            match index.kind() {
                0 => append!(0, shadows),
                1 => append!(1, quads),
                4 => append!(4, mono),
                5 => append!(5, poly),
                _ => break,
            }
        }
        if was_dense && self.indices.len() != start {
            self.scope_offsets.extend(0..start);
        }
        let count = self.indices.len() - start;
        for (index, change) in source.scope_events(source_start..source_start + count, ScopeChange::AnimatedDraw.mask()) {
            self.scope_offsets.push(start + index - source_start);
            self.scope.append(change);
        }
        count
    }

    pub(super) fn view(&self, index: usize) -> PaintOperationRef<'_> {
        let index = self.indices[index];
        let slot = index.slot();
        match index.kind() {
            0 => PaintOperationRef::Primitive(PrimitiveRef::Shadow(&self.shadows[slot])),
            1 => PaintOperationRef::Primitive(PrimitiveRef::Quad(&self.quads[slot])),
            2 => PaintOperationRef::Primitive(PrimitiveRef::Path(&self.paths[slot])),
            3 => PaintOperationRef::Primitive(PrimitiveRef::Underline(&self.underlines[slot])),
            4 => PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(&self.mono[slot])),
            5 => PaintOperationRef::Primitive(PrimitiveRef::PolychromeSprite(&self.poly[slot])),
            6 => PaintOperationRef::Primitive(PrimitiveRef::Surface(&self.surfaces[slot])),
            7 => PaintOperationRef::Primitive(PrimitiveRef::BackdropBlur(&self.backdrop[slot])),
            8 => PaintOperationRef::Primitive(PrimitiveRef::Blur(&self.blurs[slot])),
            9 => PaintOperationRef::Primitive(PrimitiveRef::RendererExtension(&self.extensions[slot])),
            10 => PaintOperationRef::DeferredScroll(&self.scrolls[slot]),
            11 => PaintOperationRef::StartLayer(&self.layers[slot]),
            12 => PaintOperationRef::StartBlur(&self.captures[slot]),
            13 => PaintOperationRef::EndLayer,
            14 => PaintOperationRef::EndBlur,
            _ => unreachable!("valid operation tag"),
        }
    }

    #[cfg(test)]
    pub(super) fn range_identity(&self, range: Range<usize>) -> *const () {
        self.indices[range].as_ptr().cast()
    }
    
    /// Construct only the requested sparse source range, preserving order.
    pub(super) fn append_range(&mut self, source: &Self, range: Range<usize>) {
        self.indices.reserve(range.len());
        for i in range {
            self.push(source.view(i).to_operation());
        }
    }

    /// Compact logical indices without independently copying draw payload.
    /// All ranges appended to this destination belong to one source page.
    pub(super) fn append_shared_range(&mut self, source: &Self, range: Range<usize>) {
        self.indices.reserve(range.len());
        for i in range {
            let index = source.indices[i];
            macro_rules! retain {
                ($field:ident) => {{
                    if self.$field.0.is_none() {
                        self.$field.0 = source.$field.0.clone();
                    }
                    self.sparse_typed |= 1 << index.kind();
                    if self.is_scroll_only() {
                        self.scope_offsets.extend(0..self.indices.len());
                    }
                    let position = self.indices.len();
                    self.indices.push(index);
                    let change = self.scope_change(position);
                    if change != ScopeChange::None {
                        self.scope_offsets.push(position);
                        self.scope.append(change);
                    }
                }};
            }
            match index.kind() {
                0 => retain!(shadows),
                1 => retain!(quads),
                4 => retain!(mono),
                5 => retain!(poly),
                _ => self.push(source.view(i).to_operation()),
            }
        }
    }

    /// Fast unique-page scope mutation. The index and typed payload address
    /// are unchanged; no other primitive is visited or cloned.
    pub(super) fn clip_layer(&mut self, index: usize, tight: Bounds<ScaledPixels>) {
        let index = self.indices[index];
        debug_assert_eq!(index.kind(), 11);
        let bounds = &mut self.layers[index.slot()];
        *bounds = bounds.intersect(&tight);
    }

    pub(super) fn set_blur_bounds(&mut self, index: usize, tight: Bounds<ScaledPixels>) {
        let index = self.indices[index];
        debug_assert_eq!(index.kind(), 12);
        self.captures[index.slot()].bounds = tight;
    }
}

/// Typed coverage is shared by logical Paint and sorted draw ranges.
pub(super) trait DrawPayload<T: Ordered> {
    fn draw_owner(&self) -> Option<&Arc<Vec<T>>>;
    fn has_sparse_draw_coverage(&self) -> bool;
    fn draw_coverage<'a>(&'a self, out: &mut Vec<(&'a Arc<Vec<T>>, Range<usize>)>);
    fn remap_draw(&mut self, page: &super::page_compaction::CompactedPage<Vec<T>>);
}

macro_rules! draw_payload {
    ($ty:ty, $field:ident, $tag:expr) => {
        impl DrawPayload<$ty> for OperationPage {
            fn draw_owner(&self) -> Option<&Arc<Vec<$ty>>> {
                self.$field.0.as_ref()
            }

            fn has_sparse_draw_coverage(&self) -> bool {
                self.sparse_typed & (1 << $tag) != 0
            }

            fn draw_coverage<'a>(&'a self, out: &mut Vec<(&'a Arc<Vec<$ty>>, Range<usize>)>) {
                let Some(owner) = self.$field.0.as_ref() else { return };
                if self.sparse_typed & (1 << $tag) == 0 {
                    if !owner.is_empty() {
                        out.push((owner, 0..owner.len()));
                    }
                    return;
                }
                for index in &self.indices {
                    if index.kind() != $tag { continue; }
                    let slot = index.slot();
                    if let Some((previous, range)) = out.last_mut()
                        && Arc::ptr_eq(previous, owner)
                        && range.end == slot
                    {
                        range.end += 1;
                    } else {
                        out.push((owner, slot..slot + 1));
                    }
                }
            }

            fn remap_draw(&mut self, page: &super::page_compaction::CompactedPage<Vec<$ty>>) {
                let mut count = 0;
                for index in &mut self.indices {
                    if index.kind() == $tag {
                        let slot = index.slot();
                        *index = OperationIndex::new($tag, page.remap(slot..slot + 1).start);
                        count += 1;
                    }
                }
                self.$field.0 = Some(Arc::clone(&page.owner));
                // Every source slot appears at most once per operation page.
                if count == page.owner.len() {
                    self.sparse_typed &= !(1 << $tag);
                }
            }
        }
    };
}

draw_payload!(Shadow, shadows, 0);
draw_payload!(Quad, quads, 1);
draw_payload!(MonochromeSprite, mono, 4);
draw_payload!(PolychromeSprite, poly, 5);

impl super::page_compaction::PagePayload for OperationPage {
    fn len(&self) -> usize { self.len() }
    fn with_capacity(len: usize) -> Self {
        Self { indices: Vec::with_capacity(len), ..Self::default() }
    }
    fn append_range(&mut self, source: &Self, range: Range<usize>) {
        self.append_range(source, range);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn animation_events_survive_shared_compaction_and_layer_replay() {
        let mut source = OperationPage::default();
        for index in 0..20 {
            source.push(PaintOperation::Primitive(Primitive::Quad(Quad {
                animation_id: (index % 5 == 2).then_some(crate::SceneAnimationId(7)),
                ..Quad::default()
            })));
        }
        let mask = ScopeChange::AnimatedDraw.mask();
        let events = |page: &OperationPage| page.scope_events(0..page.len(), mask)
            .map(|(index, _)| index).collect::<Vec<_>>();
        assert_eq!(events(&source), vec![2, 7, 12, 17]);
        let mut shared = OperationPage::default();
        shared.append_shared_range(&source, 1..4);
        shared.append_shared_range(&source, 10..19);
        assert_eq!(events(&shared), vec![1, 5, 10]);
        let mut replay = OperationPage::default();
        replay.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        assert_eq!(replay.replay_layer_draws(&source, 5..18, 1), 13);
        assert_eq!(events(&replay), vec![3, 8, 13]);
        replay.clear();
        assert!(events(&replay).is_empty());
    }

    #[test]
    fn sorted_draw_payload_is_the_same_allocation_as_logical_operations() {
        let mut page = OperationPage::default();
        let mut quads = PrimitiveStream::default();
        for (order, x) in [(3, 10.), (1, 20.), (1, 30.), (2, 40.)] {
            let mut quad = Quad { order, ..Quad::default() };
            quad.bounds.origin.x = ScaledPixels(x);
            quads.push(quad);
            page.push(PaintOperation::Primitive(Primitive::Quad(quad)));
            page.push(PaintOperation::EndLayer);
        }
        page.publish_fresh_draw_payloads(
            &mut PrimitiveStream::default(), &mut quads, &mut PrimitiveStream::default(),
        );
        quads.finish();
        let logical_to_sorted = [3, 0, 1, 2];
        for (logical, sorted) in logical_to_sorted.into_iter().enumerate() {
            let PaintOperationRef::Primitive(PrimitiveRef::Quad(quad)) = page.view(logical * 2) else {
                panic!("expected quad");
            };
            assert!(std::ptr::eq(quad, &quads[sorted]));
            assert_eq!(quad.bounds.origin.x, ScaledPixels(10. * (logical + 1) as f32));
            assert!(matches!(page.view(logical * 2 + 1), PaintOperationRef::EndLayer));
        }
        assert_eq!(quads.slices(0..4).count(), 1);
        page.clear();
        assert_eq!(quads[0].bounds.origin.x, ScaledPixels(20.));
    }

    #[test]
    fn replay_merges_sorted_views_without_joining_a_descending_boundary() {
        let mut page = OperationPage::default();
        let mut quads = PrimitiveStream::default();
        for order in [2, 3, 1, 4] {
            page.push(PaintOperation::Primitive(Primitive::Quad(Quad { order, ..Quad::default() })));
        }
        let mut permuted = PrimitiveStream::default();
        assert!(page.share_quad_run(0..4, &mut permuted));
        permuted.finish();
        assert_eq!(permuted.iter().map(|quad| quad.order).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert!(page.share_quad_run(0..2, &mut quads));
        assert!(page.share_quad_run(2..4, &mut quads));
        quads.finish();
        assert_eq!(quads.iter().map(|quad| quad.order).collect::<Vec<_>>(), [1, 2, 3, 4]);
        for (logical, sorted) in [1, 2, 0, 3].into_iter().enumerate() {
            let PaintOperationRef::Primitive(PrimitiveRef::Quad(quad)) = page.view(logical) else {
                panic!("expected quad");
            };
            assert!(std::ptr::eq(quad, &quads[sorted]));
            assert!(std::ptr::eq(quad, &permuted[sorted]));
        }
    }

    #[test]
    fn spare_buffers_require_exclusive_ownership_and_observe_downsizing() {
        let mut source = TypedPayload::default();
        for i in 0..128 { source.push(i); }
        let mut next = TypedPayload::default();
        let ptr = source.0.as_ref().unwrap().as_ptr();
        assert!(source.spare(4).0.is_none());
        next.reclaim(source.spare(128));
        assert_eq!(next.capacity(), 0);
        assert_eq!(source[127], 127);

        let spare = source.spare(128);
        drop(source);
        next.reclaim(spare);
        assert_eq!(next.len(), 0);
        next.push(9);
        assert_eq!(next.0.as_ref().unwrap().as_ptr(), ptr);
        assert_eq!(next[0], 9);
    }

    #[test]
    fn different_draw_payload_does_not_adopt_operation_allocation() {
        let mut page = OperationPage::default();
        let mut quads = PrimitiveStream::default();
        page.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        quads.push(Quad { order: 1, ..Quad::default() });
        page.publish_fresh_draw_payloads(
            &mut PrimitiveStream::default(), &mut quads, &mut PrimitiveStream::default(),
        );
        quads.finish();
        let PaintOperationRef::Primitive(PrimitiveRef::Quad(quad)) = page.view(0) else {
            panic!("expected quad");
        };
        assert!(!std::ptr::eq(quad, &quads[0]));
        assert_eq!(quads[0].order, 1);
    }

    #[test]
    fn index_is_four_bytes_and_markers_own_no_primitive_slots() {
        assert_eq!(size_of::<OperationIndex>(), 4);
        let mut page = OperationPage::default();
        page.push(PaintOperation::EndLayer);
        page.push(PaintOperation::Primitive(Primitive::Quad(Quad::default())));
        page.push(PaintOperation::EndBlur);
        assert_eq!(page.indices.len(), 3);
        assert_eq!(page.quads.len(), 1);
        assert_eq!(page.shadows.capacity(), 0);
        assert!(matches!(page.view(0), PaintOperationRef::EndLayer));
        assert!(matches!(page.view(1), PaintOperationRef::Primitive(PrimitiveRef::Quad(_))));
        assert!(matches!(page.view(2), PaintOperationRef::EndBlur));
        assert_eq!(OperationIndex::new(14, OperationIndex::SLOT_MASK as usize).slot(),
            OperationIndex::SLOT_MASK as usize);
    }
}
