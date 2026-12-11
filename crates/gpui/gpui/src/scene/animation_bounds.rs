use super::{Scene, SceneAnimationId};
use crate::{Bounds, ScaledPixels};

impl Scene {
    /// Returns the tight visual bounds of root-scene paint operations owned by one retained
    /// animation id. Structural layout layers are intentionally ignored because they do not
    /// produce pixels and may cover the whole viewport while animated content is local.
    pub(crate) fn animation_visual_bounds(
        &self,
        animation_id: SceneAnimationId,
    ) -> Option<Bounds<ScaledPixels>> {
        let mut bounds: Option<Bounds<ScaledPixels>> = None;
        self.paint_operations
            .visit_animation_candidates(|operation| {
                if operation.animation_id() == Some(animation_id)
                    && let Some(visual) = operation.visual_bounds()
                {
                    bounds = Some(bounds.map_or(visual, |previous| previous.union(&visual)));
                }
            });
        bounds
    }
}
