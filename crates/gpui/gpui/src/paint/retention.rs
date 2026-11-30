//! Content validation for retained filter sources, independent of window damage.
use crate::{Scene, SceneAnimationValue};
use crate::scene::{PaintOperationRef, PrimitiveRef};
use std::ops::Range;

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
