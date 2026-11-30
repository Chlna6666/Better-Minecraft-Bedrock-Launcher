//! Content validation for retained filter sources, independent of window damage.
#[cfg(test)]
use crate::{DrawOrder, scene::geometry::is_solid_quad};
use crate::{Scene, SceneAnimationValue};
use crate::scene::{PaintOperationRef, PrimitiveRef};
use std::ops::Range;

#[cfg(test)]
const MIN_RETAINED_QUADS: usize = 32;
#[cfg(test)]
const MIN_RETAINED_MONOCHROME_SPRITES: usize = 8;

/// The lower bound across all supported GPU chunk formats. Reject smaller
/// candidates at recording time, not after allocating and sorting metadata.
#[cfg(test)]
pub(crate) const MIN_RETAINED_OPERATIONS: usize = if MIN_RETAINED_QUADS < MIN_RETAINED_MONOCHROME_SPRITES {
    MIN_RETAINED_QUADS
} else {
    MIN_RETAINED_MONOCHROME_SPRITES
};

/// A static, exclusive Quad run proven against one sorted Paint generation.
#[cfg(test)]
pub(crate) struct QuadChunkProof {
    pub(crate) range: Range<usize>,
    pub(crate) is_solid: bool,
}

#[cfg(test)]
pub(crate) struct MonochromeSpriteChunkProof {
    pub(crate) range: Range<usize>,
    pub(crate) texture_id: crate::AtlasTextureId,
    pub(crate) sampling: crate::MonochromeSpriteSampling,
}

#[cfg(test)]
pub(crate) enum RetainedChunkProof {
    Quad(QuadChunkProof),
    MonochromeSprite(MonochromeSpriteChunkProof),
}

/// Temporary qualification work for one Window Chunk planning pass.
/// Borrows the only Paint payload and lazily indexes order numbers, never retaining a render tree.
#[cfg(test)]
pub(crate) struct RetainedChunkPlanner<'a> {
    scene: &'a Scene,
    use_order_index: bool,
    sorted_orders: Option<Vec<DrawOrder>>,
}

#[cfg(test)]
impl<'a> RetainedChunkPlanner<'a> {
    pub(crate) fn new(scene: &'a Scene, candidates: usize) -> Self {
        Self {
            scene,
            use_order_index: candidates >= 8 && scene.len() >= 128,
            sorted_orders: None,
        }
    }

    /// Proves one static retained primitive run with one Paint-operation scan.
    ///
    /// Rejects animated, mixed-state, captured, incomplete or nonexclusive ranges.
    pub(crate) fn prove(&mut self, range: Range<usize>) -> Option<RetainedChunkProof> {
        let operations = self.scene.paint_operations.get_range(range.clone())?;
        let first_operation = operations.views().next()?;
        let is_quad = matches!(
            first_operation,
            PaintOperationRef::Primitive(PrimitiveRef::Quad(_))
        );
        let is_monochrome_sprite = matches!(
            first_operation,
            PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(_))
        );
        if !is_quad && !is_monochrome_sprite {
            return None;
        }
        if (is_quad && operations.len() < MIN_RETAINED_QUADS)
            || (is_monochrome_sprite && operations.len() < MIN_RETAINED_MONOCHROME_SPRITES)
        {
            return None;
        }

        if is_quad {
            let (first, last, is_solid) = static_quad_orders(operations)?;
            return self.prove_static_quad(range, first, last, is_solid);
        }

        let (first, last, texture_id, sampling) = static_monochrome_sprite_orders(operations)?;
        let start = self
            .scene
            .monochrome_sprites
            .partition_point(|sprite| sprite.order < first);
        let end = self
            .scene
            .monochrome_sprites
            .partition_point(|sprite| sprite.order <= last);
        if end.saturating_sub(start) != operations.len()
            || !self.order_is_exclusive(range, first, last, operations.len())
        {
            return None;
        }
        Some(RetainedChunkProof::MonochromeSprite(
            MonochromeSpriteChunkProof {
                range: start..end,
                texture_id,
                sampling,
            },
        ))
    }

    /// Static type, order endpoints and solid state are either scanned
    /// locally or proven by exact immutable operation storage identity.
    /// Typed indices and exclusivity always belong to the destination.
    pub(crate) fn prove_static_quad(
        &mut self,
        range: Range<usize>,
        first: DrawOrder,
        last: DrawOrder,
        is_solid: bool,
    ) -> Option<RetainedChunkProof> {
        let count = range.len();
        if count < MIN_RETAINED_QUADS || first > last {
            return None;
        }
        let start = self.scene.quads.partition_point(|quad| quad.order < first);
        let end = self.scene.quads.partition_point(|quad| quad.order <= last);
        if end.saturating_sub(start) != count
            || !self.order_is_exclusive(range, first, last, count)
        {
            return None;
        }
        Some(RetainedChunkProof::Quad(QuadChunkProof { range: start..end, is_solid }))
    }

    fn order_is_exclusive(
        &mut self,
        range: Range<usize>,
        first: DrawOrder,
        last: DrawOrder,
        count: usize,
    ) -> bool {
        if self.use_order_index {
            let orders = self.sorted_orders.get_or_insert_with(|| {
                let mut orders: Vec<_> = self
                    .scene
                    .paint_operations
                    .views()
                    .filter_map(|operation| match operation {
                        PaintOperationRef::Primitive(primitive) => Some(primitive.order()),
                        _ => None,
                    })
                    .collect();
                orders.sort_unstable();
                orders
            });
            return retained_order_range_is_exclusive(orders, first, last, count);
        }
        self.scene
            .paint_operations
            .views()
            .enumerate()
            .all(|(index, operation)| {
                range.contains(&index)
                    || match operation {
                        PaintOperationRef::Primitive(primitive) => {
                            primitive.order() < first || primitive.order() > last
                        }
                        _ => true,
                    }
            })
    }
}

#[cfg(test)]
fn static_quad_orders(
    operations: crate::scene::OperationRange<'_>,
) -> Option<(DrawOrder, DrawOrder, bool)> {
    let mut first = DrawOrder::MAX;
    let mut last = DrawOrder::MIN;
    let mut is_solid = None;
    for operation in operations.views() {
        let PaintOperationRef::Primitive(PrimitiveRef::Quad(quad)) = operation else {
            return None;
        };
        let solid = is_solid_quad(quad);
        if quad.animation_id.is_some() || is_solid.is_some_and(|previous| previous != solid) {
            return None;
        }
        first = first.min(quad.order);
        last = last.max(quad.order);
        is_solid = Some(solid);
    }
    Some((first, last, is_solid?))
}

#[cfg(test)]
fn static_monochrome_sprite_orders(
    operations: crate::scene::OperationRange<'_>,
) -> Option<(
    DrawOrder,
    DrawOrder,
    crate::AtlasTextureId,
    crate::MonochromeSpriteSampling,
)> {
    let mut first = DrawOrder::MAX;
    let mut last = DrawOrder::MIN;
    let mut texture_id = None;
    let mut sampling = None;
    for operation in operations.views() {
        let PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(sprite)) = operation else {
            return None;
        };
        if sprite.animation_id.is_some()
            || texture_id.is_some_and(|previous| previous != sprite.tile.texture_id)
            || sampling.is_some_and(|previous| previous != sprite.sampling())
        {
            return None;
        }
        first = first.min(sprite.order);
        last = last.max(sprite.order);
        texture_id = Some(sprite.tile.texture_id);
        sampling = Some(sprite.sampling());
    }
    Some((first, last, texture_id?, sampling?))
}

/// Counts all Primitive orders, including captured children and duplicates absent from flat Quads.
#[cfg(test)]
pub(crate) fn retained_order_range_is_exclusive(
    sorted: &[DrawOrder],
    first: DrawOrder,
    last: DrawOrder,
    count: usize,
) -> bool {
    let start = sorted.partition_point(|&order| order < first);
    let end = sorted.partition_point(|&order| order <= last);
    end - start == count
}

/// Proves a Paint range does not inherit a Layer or Capture from outside the range.
/// Invalid ranges and unmatched closing scopes reject reuse; an empty valid range is independent.
pub(crate) fn range_is_replayable(scene: &Scene, range: Range<usize>) -> bool {
    scene.paint_operations.range_is_replayable(range)
}

/// Exact source-cache proof for an isolated element filter.
///
/// Window damage is NOT element-filter input damage: an unrelated overlay
/// above the filter can intersect its output rectangle without changing any
/// of its captured pixels. Compare the captured painter operations instead.
/// Samples must be the complete resolved set consumed by the GPU, including
/// caller-sampled values registered in ancestor scenes. Missing samples
/// execute at identity; every property track participates in this proof.
pub(crate) fn filter_source_matches(
    scene: &Scene,
    previous: &Scene,
    animation_values: &[SceneAnimationValue],
    previous_animation_values: &[SceneAnimationValue],
) -> bool {
    // A time-dependent extension can change GPU pixels without a Scene
    // commit or a GPUI animation sample. Never use identity as a raster proof.
    if scene.has_time_dependent_extensions() || previous.has_time_dependent_extensions() {
        return false;
    }
    // The exact immutable Scene and the complete GPU sample vector are a
    // sufficient source-content proof for static sources. Avoid traversing every paint operation
    // (including recursive Blur captures) on unchanged compositor ticks.
    // When samples differ, fall back to the full recursive check: unrelated
    // animation tracks must not wrongly invalidate a retained filter target.
    if std::ptr::eq(scene, previous) && animation_values == previous_animation_values {
        return true;
    }
    if animation_values == previous_animation_values {
        return scene
            .paint_operations
            .matches_views(&previous.paint_operations, |current, old| {
                current.visually_eq(old)
            });
    }
    if scene.paint_operations.len() != previous.paint_operations.len() {
        return false;
    }

    for (current, old) in scene
        .paint_operations
        .views()
        .zip(previous.paint_operations.views())
    {
        if !current.visually_eq(old) {
            return false;
        }
        // A nested filtered child can have a dynamic GPU-sampled source
        // even when its own composite primitive and the enclosing scene
        // retain identical static bytes. Traverse it before deciding to
        // reuse the parent filter result.
        if let (
            PaintOperationRef::Primitive(PrimitiveRef::Blur(current_blur)),
            PaintOperationRef::Primitive(PrimitiveRef::Blur(previous_blur)),
        ) = (current, old)
            && !crate::paint::retention::filter_source_matches(
                &current_blur.content,
                &previous_blur.content,
                animation_values,
                previous_animation_values,
            )
        {
            return false;
        }
        let animation_id = match current {
            PaintOperationRef::Primitive(primitive) => primitive.animation_id(),
            PaintOperationRef::StartBlur(blur) => blur.animation_id,
            PaintOperationRef::StartLayer(_) | PaintOperationRef::EndLayer | PaintOperationRef::EndBlur | PaintOperationRef::DeferredScroll(_) => {
                None
            }
        };
        let Some(animation_id) = animation_id else {
            continue;
        };
        let mut current_values = animation_values
            .iter()
            .filter(|value| value.animation_id == animation_id);
        let mut previous_values = previous_animation_values
            .iter()
            .filter(|value| value.animation_id == animation_id);
        if !current_values.clone().eq(previous_values.clone())
            && !(current_values.all(crate::paint::animation_sample_is_identity)
                && previous_values.all(crate::paint::animation_sample_is_identity))
        {
            return false;
        }
    }
    true
}
