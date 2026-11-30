//! The single immutable publication shared by UI history, the owner queue and rendering.
use super::*;

/// Geometry provenance belongs to the Paint generation, not the current native drawable.
#[derive(Clone, Copy)]
pub(crate) struct PaintGeometry {
    pub(crate) layout_extent: Option<(u32, u32)>,
    pub(crate) layout_epoch: u64,
    pub(crate) scale_factor: f32,
}

impl Default for PaintGeometry {
    fn default() -> Self {
        Self {
            layout_extent: None,
            layout_epoch: 0,
            scale_factor: 1.0,
        }
    }
}

/// One authoritative Paint payload and native scene layers.
/// All consumers share this publication; there is no second drawing stream or resource registry.
#[derive(Default)]
pub(crate) struct Paint {
    pub(crate) scene: Scene,
    // Historical root chunk fixtures still exercise the encoder, but
    // application Paint publications do not carry that recorder.
    #[cfg(test)]
    pub(crate) retained_paint: Arc<crate::window::retained::RetainedPaint>,
    pub(crate) geometry: PaintGeometry,
    pub(crate) layers: SceneLayers,
    // Created only after an owner-side raster miss. The original logical
    // publication stays authoritative for UI replay and subsequent retries.
    materialized_scroll_root: std::sync::OnceLock<Arc<Paint>>,
    fallback_atlas_tiles: Box<[(crate::AtlasTextureId, u32)]>,
}

impl Paint {
    pub(crate) fn new_native(scene: Scene, geometry: PaintGeometry) -> Self {
        #[cfg(test)]
        {
            let mut scene = scene;
            let mut retention = crate::window::retained::RetainedPaint::default();
            retention.finish(&mut scene);
            Self::new(scene, Arc::new(retention), geometry)
        }
        #[cfg(not(test))]
        {
            Self { scene, geometry, ..Default::default() }
        }
    }

    /// Temporary encoder compatibility for legacy root-chunk tests.
    /// Native layers do not depend on the old root recorder.
    pub(crate) fn legacy_root_chunks(&self) -> &crate::window::retained::RetainedPaint {
        #[cfg(test)]
        { &self.retained_paint }
        #[cfg(not(test))]
        { &crate::window::retained::EMPTY_ROOT_CHUNKS }
    }

    #[cfg(test)]
    pub(crate) fn new(
        scene: Scene,
        retained_paint: Arc<crate::window::retained::RetainedPaint>,
        geometry: PaintGeometry,
    ) -> Self {
        Self {
            scene,
            retained_paint,
            geometry,
            layers: SceneLayers::default(),
            materialized_scroll_root: std::sync::OnceLock::new(),
            fallback_atlas_tiles: Box::default(),
        }
    }

    /// Create a new GPU-visible immutable Paint while the committed UI
    /// frame keeps ownership of its existing input and layout records.
    #[cfg(test)]
    pub(in crate::window) fn with_scroll_placement(
        &self, index: usize, placement: crate::window::scroll_paint::ScrollPlacement,
        window_opaque: bool,
    ) -> Option<Arc<Self>> {
        self.with_scroll_placements(&[(index, placement)], window_opaque)
    }

    pub(in crate::window) fn with_scroll_placements(
        &self, placements: &[(usize, crate::window::scroll_paint::ScrollPlacement)],
        window_opaque: bool,
    ) -> Option<Arc<Self>> {
        let scene = self.scene.with_scroll_placements(placements)?;
        #[cfg(test)]
        let mut result = {
            let retention = Arc::new(self.retained_paint.placement_variant(&self.scene, &scene)?);
            Self::new(scene, retention, self.geometry)
        };
        #[cfg(not(test))]
        let mut result = Self::new_native(scene, self.geometry);
        // Compact row bounds move with the row. Flat non-LCD roots can
        // retain their ordering and raster proof; other roots recertify.
        let mut bounds_changed = false;
        let mut visibility_changed = false;
        for (index, placement) in placements {
            match self.scene.paint_operations.view(*index) {
                Some(crate::scene::PaintOperationRef::DeferredScroll(old)) => {
                    bounds_changed |= old.visual_bounds() != placement.visual_bounds();
                    visibility_changed |= old.is_visible() != placement.is_visible();
                }
                _ => visibility_changed = true,
            }
        }
        result.layers = if visibility_changed {
            self.layers.with_row_visibility_delta(placements, window_opaque)
        } else {
            self.layers.with_scroll_placements_checked(placements, window_opaque, bounds_changed)
        }
            .unwrap_or_else(|| SceneLayers::capture_against(
                &result.scene, Some((&self.scene, &self.layers)), window_opaque,
            ));
        Some(Arc::new(result))
    }

    /// A variable-length row-only publication shares ordinary draw
    /// streams and prepares retention/layer metadata in its new coordinates.
    /// The UI must still adopt every corresponding CPU record atomically.
    #[allow(dead_code)]
    pub(in crate::window) fn with_spliced_row_markers(
        &self, replacement: &Scene, edits: &[(Range<usize>, Range<usize>)], window_opaque: bool,
    ) -> Option<Arc<Self>> {
        let _plan = RecordSplicePlan::new(self.scene.len(), replacement.len(), edits)?;
        let scene = self.scene.with_spliced_row_markers(&replacement.paint_operations, edits)?;
        #[cfg(test)]
        let mut result = {
            let retention = Arc::new(self.retained_paint.row_marker_variant(&self.scene, &scene, &_plan)?);
            Self::new(scene, retention, self.geometry)
        };
        #[cfg(not(test))]
        let mut result = Self::new_native(scene, self.geometry);
        result.layers = SceneLayers::capture_against(
            &result.scene, Some((&self.scene, &self.layers)), window_opaque,
        );
        Some(Arc::new(result))
    }

    /// Owner-side fallback reconstruction is intentionally independent of
    /// UI history. The materialized Scene has new operation indices and
    /// does not inherit the original native layer descriptors.
    fn materialize_deferred_scroll(&self) -> Option<Self> {
        if !self.scene.paint_operations.range_is_replayable(0..self.scene.len()) {
            return None;
        }
        let mut painter = crate::scene::Painter::default();
        painter.replay(0..self.scene.len(), &self.scene, std::iter::empty());
        painter.finish();
        let scene = painter.into_scene();
        let mut materialized = Self::new_native(scene, self.geometry);
        // The expanded visible Scene is not the complete liveness proof:
        // a retry or a later scroll may still need the original overscan.
        let mut live = collections::FxHashSet::default();
        self.collect_atlas_tile_ids_into(&mut live);
        materialized.fallback_atlas_tiles = live.into_iter().collect();
        Some(materialized)
    }

    pub(crate) fn collect_atlas_tile_ids_into(
        &self,
        live: &mut collections::FxHashSet<(crate::AtlasTextureId, u32)>,
    ) {
        self.scene.collect_atlas_tile_ids_into(live);
        self.layers.collect_atlas_tile_ids_into(live);
        live.extend(self.fallback_atlas_tiles.iter().copied());
    }

    /// Static image eviction needs polychrome sprites and frozen overscan
    /// dependencies, not the root monochrome glyph stream.
    pub(in crate::window) fn collect_image_tile_ids_into(
        &self,
        live: &mut collections::FxHashSet<(crate::AtlasTextureId, u32)>,
    ) {
        self.scene.collect_polychrome_tile_ids_into(live);
        self.layers.collect_atlas_tile_ids_into(live);
        live.extend(self.fallback_atlas_tiles.iter().copied());
    }

    /// Ordinary Paint has no deferred work. Only a real deferred publication
    /// allocates a materialized root, and subsequent owner retries reuse it.
    pub(crate) fn owner_fallback(&self) -> crate::Result<Option<Arc<Self>>> {
        if !self.scene.paint_operations.has_deferred_scroll() {
            return Ok(None);
        }
        if let Some(materialized) = self.materialized_scroll_root.get() {
            return Ok(Some(Arc::clone(materialized)));
        }
        let materialized = self.materialize_deferred_scroll()
            .ok_or_else(|| anyhow::anyhow!("cannot materialize deferred scroll root"))?;
        Ok(Some(Arc::clone(self.materialized_scroll_root.get_or_init(|| Arc::new(materialized)))))
    }
}

impl std::ops::Deref for Paint {
    type Target = Scene;
    fn deref(&self) -> &Scene {
        &self.scene
    }
}
