use crate::{Bounds, ScaledPixels, SceneFrameMetrics};
use collections::FxHashSet;

use std::{ops::Range, sync::atomic::{AtomicU64, Ordering}};

pub(super) fn next_scene_revision() -> u64 {
    static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
    NEXT_REVISION.fetch_add(1, Ordering::Relaxed)
}

use super::{
    BatchIterator, MonochromeSprite, PaintBackdropBlur, PaintBlur, PaintOperationRef, PrimitiveRef,
    PaintRendererExtension, PaintSurface, Path, PolychromeSprite, PreparedSceneBatch,
    PreparedSceneBatches, PrimitiveBatch, SceneAnimationId, SceneAnimationValue, Shadow,
    Underline,
};

/// Completed Paint data shared with rendering; mutable construction state stays in Painter.
#[derive(Default)]
pub(crate) struct Scene {
    pub(crate) revision: u64,
    pub(crate) paint_operations: super::Operations,
    pub(crate) shadows: super::PrimitiveStream<Shadow>,
    pub(crate) quads: super::PrimitiveStream<super::Quad>,
    pub(crate) paths: Vec<Path<ScaledPixels>>,
    pub(crate) underlines: Vec<Underline>,
    pub(crate) monochrome_sprites: super::PrimitiveStream<MonochromeSprite>,
    pub(crate) polychrome_sprites: super::PrimitiveStream<PolychromeSprite>,
    pub(crate) surfaces: Vec<PaintSurface>,
    pub(crate) backdrop_blurs: Vec<PaintBackdropBlur>,
    pub(crate) blurs: Vec<PaintBlur>,
    pub(super) capture_groups: Vec<super::geometry::CaptureGroup>,
    pub(crate) renderer_extensions: Vec<PaintRendererExtension>,
    pub(crate) animation_values: Vec<SceneAnimationValue>,
    pub(crate) prepared_batches: PreparedSceneBatches,
    pub(crate) replayed_primitives: usize,
}

#[cfg(test)]
mod time_dependent_extension_tests {
    use super::*;
    struct AnimatedInput;
    impl crate::RendererExtension for AnimatedInput {
        fn is_time_dependent(&self) -> bool {
            true
        }
        fn create_renderer(
            &self,
            _: &mut dyn crate::ExtensionDevice,
            _: crate::RendererExtensionContext,
        ) -> crate::Result<Box<dyn crate::RendererExtensionRenderer>> {
            anyhow::bail!("CPU scheduling test does not create GPU resources")
        }
    }
    #[test]
    fn time_dependent_extension_damage_respects_the_clip() {
        let mut scene = Scene::default();
        assert!(!scene.has_time_dependent_extensions());
        let bounds = Bounds::new(
            crate::point(ScaledPixels(0.), ScaledPixels(0.)),
            crate::size(ScaledPixels(20.), ScaledPixels(20.)),
        );
        let clip = Bounds::new(
            crate::point(ScaledPixels(2.), ScaledPixels(3.)),
            crate::size(ScaledPixels(5.), ScaledPixels(6.)),
        );
        scene.renderer_extensions.push(PaintRendererExtension::new(
            bounds,
            crate::ContentMask::new(clip),
            std::sync::Arc::new(AnimatedInput),
        ));
        assert!(scene.has_time_dependent_extensions());
        let mut damage = Vec::new();
        scene.for_each_time_dependent_extension_bounds(|bounds| damage.push(bounds));
        assert_eq!(damage, vec![clip]);
    }
}

impl Scene {
    /// Operations-only fixture for relative identity and splice tests.
    /// This does not construct a renderable Scene or capture geometry.
    #[cfg(test)]
    pub(crate) fn from_operations_fixture(paint_operations: super::Operations) -> Self {
        Self { paint_operations, ..Self::default() }
    }

    pub(crate) fn account_storage(&self, accounting: &mut crate::diagnostics::frame_storage::Accounting) {
        use crate::diagnostics::frame_storage::Kind;
        self.paint_operations.account_storage(accounting);
        self.shadows.account_storage(accounting);
        self.quads.account_storage(accounting);
        self.monochrome_sprites.account_storage(accounting);
        self.polychrome_sprites.account_storage(accounting);
        self.prepared_batches.account_storage(accounting);
        accounting.add(&self.paths, Kind::Primitive);
        accounting.add(&self.underlines, Kind::Primitive);
        accounting.add(&self.surfaces, Kind::Primitive);
        accounting.add(&self.backdrop_blurs, Kind::Primitive);
        accounting.add(&self.blurs, Kind::Primitive);
        accounting.add(&self.renderer_extensions, Kind::Primitive);
        accounting.add(&self.animation_values, Kind::Primitive);
        accounting.add(&self.capture_groups, Kind::Operation);
    }

    /// Build one immutable publication from certified changed native markers.
    /// The first direct-commit path deliberately excludes draw formats
    /// whose physical storage is not yet independently shareable.
    pub(crate) fn with_scroll_placements(
        &self, placements: &[(usize, crate::window::scroll_paint::ScrollPlacement)],
    ) -> Option<Self> {
        if self.revision == 0 || !self.surfaces.is_empty() || !self.backdrop_blurs.is_empty()
            || !self.blurs.is_empty() || !self.capture_groups.is_empty()
            || !self.renderer_extensions.is_empty() || !self.animation_values.is_empty()
        {
            return None;
        }
        let operations = self.paint_operations.with_scroll_placements(placements)?;
        Some(self.with_shared_root_draws(operations))
    }

    /// Prepare a variable-length row-marker Scene without touching the
    /// ordinary root draw indices. New rows already own their independent
    /// scroll paint payload; they must not introduce ordinary root primitives.
    /// The caller must validate retained CPU records and layer composition
    /// before publishing this candidate.
    #[allow(dead_code)] // Used by the forthcoming boundary Frame transaction.
    pub(crate) fn with_spliced_row_markers(
        &self,
        replacement: &super::Operations,
        edits: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
        if self.revision == 0 || !self.surfaces.is_empty() || !self.backdrop_blurs.is_empty()
            || !self.blurs.is_empty() || !self.capture_groups.is_empty()
            || !self.renderer_extensions.is_empty() || !self.animation_values.is_empty()
        {
            return None;
        }

        // Unlike an ordinary draw edit, a deferred row marker has no root
        // BoundsTree leaf or prepared draw batch. Restrict both sides of
        // every edit to these records, including hidden buffered rows.
        let row_markers = |operations: &super::Operations, range: Range<usize>| {
            operations.get_range(range).is_some_and(|range| {
                range.runs().all(|run| {
                    // Physical pages may also contain root primitives
                    // outside this selected slice. Only the actual edit
                    // needs to consist entirely of row markers.
                    run.iter().all(|operation| {
                        matches!(operation, PaintOperationRef::DeferredScroll(row) if row.is_row_placement())
                    })
                })
            })
        };
        for (old, new) in edits {
            if !row_markers(&self.paint_operations, old.clone())
                || !row_markers(replacement, new.clone())
            {
                return None;
            }
        }
        let operations = self.paint_operations.with_spliced_ranges(replacement, edits)?;
        Some(self.with_shared_root_draws(operations))
    }

    /// Substitute just the changed draws of independent leaf ranges. A layer
    /// contributes its bounds once to the ordering tree. Inside it the ink
    /// may change, but the original draw slots and batches must still agree.
    pub(crate) fn with_leaf_edits(
        &self, fresh: &Self, edits: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
        use super::{Operations, PaintOperation, PaintOperationRef as Op, PrimitiveRef as Draw};

        let mut delta = Operations::default();
        let mut positions = Vec::new();
        let mut rebatch = false;
        let mut quads = Vec::new();
        let mut mono = Vec::new();
        let mut poly = Vec::new();
        for (old, new) in edits {
            if old.len() != new.len() || !self.paint_operations.range_is_replayable(old.clone()) {
                return None;
            }
            let mut depth = 0usize;
            let before = self.paint_operations.get_range(old.clone())?.views();
            let after = fresh.paint_operations.get_range(new.clone())?.views();
            for (i, (a, b)) in before.zip(after).enumerate() {
                match (a, b) {
                    (Op::StartLayer(a), Op::StartLayer(b)) if a == b => depth += 1,
                    (Op::EndLayer, Op::EndLayer) => depth = depth.checked_sub(1)?,
                    (Op::Primitive(a), Op::Primitive(b)) => {
                        if a.animation_id().is_some() || b.animation_id().is_some()
                            || depth == 0 && super::Painter::ordering_bounds(a) != super::Painter::ordering_bounds(b)
                        {
                            return None;
                        }
                        let mut draw = b.to_primitive();
                        draw.set_order(a.order());
                        if a.visually_eq(draw.as_ref()) { continue; }
                        if std::mem::discriminant(&a) != std::mem::discriminant(&b) { return None; }
                        rebatch |= !a.has_same_batch_topology(draw.as_ref());
                        let j = positions.len();
                        match a {
                            Draw::Quad(q) => quads.push((self.quads.position_of(q)?, j)),
                            Draw::MonochromeSprite(g) => mono.push((self.monochrome_sprites.position_of(g)?, j)),
                            Draw::PolychromeSprite(g) => poly.push((self.polychrome_sprites.position_of(g)?, j)),
                            _ => return None,
                        }
                        positions.push(old.start + i);
                        delta.push(PaintOperation::Primitive(draw));
                    }
                    _ => return None,
                }
            }
            if depth != 0 { return None; }
        }
        delta.finish();
        let operations = self.paint_operations.replaced(&delta, &positions)?;
        let mut result = self.with_shared_root_draws(operations);
        result.quads.patch(&delta, &mut quads, false, |r, s| r.share_quad_run(s))?;
        let source = if rebatch { &result.paint_operations } else { &delta };
        result.monochrome_sprites.patch(source, &mut mono, rebatch, |r, s| r.share_mono_run(s))?;
        result.polychrome_sprites.patch(source, &mut poly, rebatch, |r, s| r.share_poly_run(s))?;
        if rebatch { result.prepare_batches(); }
        result.replayed_primitives -= positions.len();
        Some(result)
    }

    /// Both equal-length placement and marker-only boundary candidates
    /// have exactly the same ordinary root draw topology.
    fn with_shared_root_draws(&self, operations: super::Operations) -> Self {
        let mut scene = Self {
            paint_operations: operations,
            // Fixed draw indices keep their order. Path copies share the
            // immutable triangle allocation with the previous publication.
            paths: self.paths.clone(),
            underlines: self.underlines.clone(),
            ..Self::default()
        };
        scene.shadows.share(&self.shadows, 0..self.shadows.len());
        scene.quads.share(&self.quads, 0..self.quads.len());
        scene.monochrome_sprites.share(&self.monochrome_sprites, 0..self.monochrome_sprites.len());
        scene.polychrome_sprites.share(&self.polychrome_sprites, 0..self.polychrome_sprites.len());
        scene.prepared_batches.share_from(&self.prepared_batches);
        scene.replayed_primitives = self.primitive_count();
        scene.revision = next_scene_revision();
        scene
    }

    pub(crate) fn has_time_dependent_extensions(&self) -> bool {
        self.renderer_extensions
            .iter()
            .any(|primitive| primitive.extension.is_time_dependent())
            || self
                .blurs
                .iter()
                .any(|blur| blur.content.has_time_dependent_extensions())
    }

    pub(crate) fn for_each_time_dependent_extension_bounds(
        &self,
        mut visit: impl FnMut(Bounds<ScaledPixels>),
    ) {
        for primitive in &self.renderer_extensions {
            if primitive.extension.is_time_dependent() {
                visit(primitive.bounds.intersect(&primitive.content_mask.bounds));
            }
        }
        for blur in &self.blurs {
            if blur.content.has_time_dependent_extensions() {
                visit(blur.bounds.intersect(&blur.content_mask.bounds));
            }
        }
    }
    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    /// An independent fragment with no isolated capture can carry its old
    /// visual bounds across replay. Draw-order and path-id rebinding do not
    /// change those bounds. Captures may regenerate geometry when closed.
    pub(crate) fn can_reuse_range_bounds(&self, range: Range<usize>) -> bool {
        if !self.paint_operations.range_is_replayable(range.clone()) {
            return false;
        }
        if range.is_empty() {
            return true;
        }
        // Groups are ordered by their closing boundary. Independence rules
        // out a capture crossing either endpoint, including nested captures.
        let first = self.capture_groups.partition_point(|group| group.range.end <= range.start);
        self.capture_groups.get(first).is_none_or(|group| group.range.start >= range.end)
    }

    pub(crate) fn bounds_for_range(&self, range: Range<usize>) -> Option<Bounds<ScaledPixels>> {
        let mut bounds = None::<Bounds<ScaledPixels>>;
        for operation in self.paint_operations.get_range(range.clone())?.views() {
            if let Some(operation_bounds) = operation.visual_bounds() {
                bounds = Some(match bounds {
                    Some(bounds) => bounds.union(&operation_bounds),
                    None => operation_bounds,
                });
            }
        }
        if !self.blurs.is_empty() {
            let first = self.capture_groups.partition_point(|group| group.range.end <= range.start);
            for group in &self.capture_groups[first..] {
                if group.range.start < range.end {
                    bounds = Some(match bounds {
                        Some(bounds) => bounds.union(&group.bounds),
                        None => group.bounds,
                    });
                }
            }
        }
        bounds
    }

    pub(crate) fn has_backdrop_blurs(&self) -> bool {
        !self.backdrop_blurs.is_empty()
            || self
                .blurs
                .iter()
                .any(|blur| blur.content.has_backdrop_blurs())
    }

    /// Returns the prior captured source for a uniquely identified compositor layer.
    ///
    /// Duplicate retained identities are ambiguous and deliberately do not provide a reuse
    /// candidate. The current frame can still capture and render the layer normally.
    pub(crate) fn blur_content_for(
        &self,
        layer_id: &u64,
    ) -> Option<std::sync::Arc<Scene>> {
        fn visit(
            scene: &Scene,
            layer_id: &u64,
            found: &mut Option<std::sync::Arc<Scene>>,
            ambiguous: &mut bool,
        ) {
            for blur in &scene.blurs {
                if blur.layer_id.as_ref() == Some(layer_id) {
                    if found.is_some() {
                        *ambiguous = true;
                        return;
                    }
                    *found = Some(std::sync::Arc::clone(&blur.content));
                }
                visit(&blur.content, layer_id, found, ambiguous);
                if *ambiguous {
                    return;
                }
            }
        }

        let mut found = None;
        let mut ambiguous = false;
        visit(self, layer_id, &mut found, &mut ambiguous);
        (!ambiguous).then_some(found).flatten()
    }

    pub(crate) fn animation_value(
        &self,
        animation_id: SceneAnimationId,
    ) -> Option<&SceneAnimationValue> {
        self.animation_values
            .iter()
            .find(|value| value.animation_id == animation_id)
    }

    /// Collects every atlas allocation referenced by this retained scene, including nested
    /// element-blur/compositor scenes.
    ///
    /// Render backends use this immediately before submission to guarantee that an atlas
    /// retirement can never invalidate a tile still sampled by the Scene being encoded.
    pub(crate) fn collect_atlas_tile_ids_into(
        &self,
        ids: &mut FxHashSet<(crate::AtlasTextureId, u32)>,
    ) {
        ids.extend(
            self.monochrome_sprites
                .iter()
                .map(|sprite| (sprite.tile.texture_id, sprite.tile.tile_id.0)),
        );
        ids.extend(
            self.polychrome_sprites
                .iter()
                .map(|sprite| (sprite.tile.texture_id, sprite.tile.tile_id.0)),
        );
        if self.paint_operations.has_deferred_scroll() {
            for placement in self.paint_operations.deferred_scrolls() {
                placement.collect_atlas_tile_ids_into(ids);
            }
        }
        for blur in &self.blurs {
            blur.content.collect_atlas_tile_ids_into(ids);
        }
    }

    /// Collects atlas allocation identities referenced by image/emoji sprites in this retained
    /// scene, including nested element-blur scenes.
    ///
    /// Window image residency pruning intersects this set with the static image-tile lookup, so
    /// non-image polychrome sprites are harmless: they never match an image cache entry.
    pub(crate) fn collect_polychrome_tile_ids_into(
        &self,
        ids: &mut FxHashSet<(crate::AtlasTextureId, u32)>,
    ) {
        ids.extend(
            self.polychrome_sprites
                .iter()
                .map(|sprite| (sprite.tile.texture_id, sprite.tile.tile_id.0)),
        );
        if self.paint_operations.has_deferred_scroll() {
            for placement in self.paint_operations.deferred_scrolls() {
                placement.collect_atlas_tile_ids_into(ids);
            }
        }
        for blur in &self.blurs {
            blur.content.collect_polychrome_tile_ids_into(ids);
        }
    }

    pub(crate) fn collect_animation_ids_into(&self, ids: &mut FxHashSet<SceneAnimationId>) {
        for (_, operation) in self.paint_operations.animation_operations(0..self.paint_operations.len()) {
            if let Some(animation_id) = operation.animation_id() {
                ids.insert(animation_id);
            }
            if let PaintOperationRef::Primitive(PrimitiveRef::Blur(blur)) = operation {
                blur.content.collect_animation_ids_into(ids);
            }
        }
    }

    pub(crate) fn animation_ids(&self) -> FxHashSet<SceneAnimationId> {
        let mut ids = FxHashSet::default();
        self.collect_animation_ids_into(&mut ids);
        ids
    }

    pub(crate) fn frame_metrics(&self) -> SceneFrameMetrics {
        SceneFrameMetrics {
            primitives: self.prepared_batches.primitive_count,
            batches: self.prepared_batches.batch_count,
            replayed_primitives: self.replayed_primitives,
            retained_capacity: self.retained_capacity(),
            ..SceneFrameMetrics::default()
        }
    }

    pub(crate) fn prepared_batches(&self) -> &[PreparedSceneBatch] {
        self.prepared_batches.as_slice()
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub(crate) fn batches(&self) -> impl Iterator<Item = PrimitiveBatch<'_>> {
        BatchIterator {
            fronts: None,
            shadows_iter: self.shadows.cursor(),
            quads_iter: self.quads.cursor(),
            paths: &self.paths,
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines: &self.underlines,
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_iter: self.monochrome_sprites.cursor(),
            polychrome_sprites_iter: self.polychrome_sprites.cursor(),
            surfaces: &self.surfaces,
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
            backdrop_blurs: &self.backdrop_blurs,
            backdrop_blurs_start: 0,
            backdrop_blurs_iter: self.backdrop_blurs.iter().peekable(),
            blurs: &self.blurs,
            blurs_start: 0,
            blurs_iter: self.blurs.iter().peekable(),
            renderer_extensions: &self.renderer_extensions,
            renderer_extensions_start: 0,
            renderer_extensions_iter: self.renderer_extensions.iter().peekable(),
        }
    }

    pub(super) fn primitive_count(&self) -> usize {
        self.shadows.len()
            + self.quads.len()
            + self.paths.len()
            + self.underlines.len()
            + self.monochrome_sprites.len()
            + self.polychrome_sprites.len()
            + self.surfaces.len()
            + self.backdrop_blurs.len()
            + self.blurs.len()
            + self.renderer_extensions.len()
    }

    pub(super) fn retained_capacity(&self) -> usize {
        self.paint_operations.capacity()
            + self.shadows.capacity()
            + self.quads.capacity()
            + self.paths.capacity()
            + self.underlines.capacity()
            + self.monochrome_sprites.capacity()
            + self.polychrome_sprites.capacity()
            + self.surfaces.capacity()
            + self.backdrop_blurs.capacity()
            + self.blurs.capacity()
            + self.renderer_extensions.capacity()
            + self.animation_values.capacity()
            + self.prepared_batches.capacity()
    }
}
