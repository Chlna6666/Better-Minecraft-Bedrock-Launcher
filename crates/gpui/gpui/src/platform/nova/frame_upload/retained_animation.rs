use super::*;

impl FrameUpload {
    /// Refresh the mutable prefix of an upload for the same Scene revision.
    /// Captured child scenes contributed immutable samples during encoding.
    pub(in crate::platform::nova) fn refresh_retained_animation_values(
        &mut self,
        scene: &crate::Scene,
        presentation_animation_values: &[crate::SceneAnimationValue],
        summary: &mut FrameUploadSummary,
    ) {
        let mut count = 0;
        for value in scene.animation_values.iter().chain(presentation_animation_values) {
            let Some(property) = AnimationProperty::from_transition_property(value.property) else {
                continue;
            };
            if count == self.root_animation_value_count {
                // A saturated table already truncated the remaining samples.
                if count == MAX_ANIMATION_VALUES {
                    break;
                }
                count += 1;
                break;
            }
            let previous = &mut self.sampled_animation_values[count];
            if previous.animation_id != value.animation_id
                || previous.property != value.property
                || previous.from != value.from
                || previous.to != value.to
            {
                break;
            }
            if previous != value {
                let start = count * PACKED_ANIMATION_VALUE_BYTES;
                write_animation_value_at(
                    &mut self.animation_values[start..start + PACKED_ANIMATION_VALUE_BYTES],
                    value.animation_id,
                    property,
                    value.progress,
                    value.from,
                    value.to,
                );
                *previous = *value;
            }
            count += 1;
        }

        if count != self.root_animation_value_count {
            self.animation_values.clear();
            self.sampled_animation_values.clear();
            summary.animation_value_count = 0;
            self.append_retained_animation_values(scene, presentation_animation_values, summary, true);
        } else {
            summary.animation_value_count = self.sampled_animation_values.len() as u32;
        }
    }

    fn append_retained_animation_values(
        &mut self,
        scene: &crate::Scene,
        presentation_animation_values: &[crate::SceneAnimationValue],
        summary: &mut FrameUploadSummary,
        root: bool,
    ) {
        for value in scene
            .animation_values
            .iter()
            .chain(presentation_animation_values)
        {
            let Some(property) = AnimationProperty::from_transition_property(value.property) else {
                continue;
            };
            if self.animation_values.len() / PACKED_ANIMATION_VALUE_BYTES >= MAX_ANIMATION_VALUES {
                break;
            }
            write_animation_value(
                &mut self.animation_values,
                value.animation_id,
                property,
                value.progress,
                value.from,
                value.to,
            );
            summary.animation_value_count = summary.animation_value_count.saturating_add(1);
            self.sampled_animation_values.push(*value);
        }

        if root {
            self.root_animation_value_count = self.sampled_animation_values.len();
        }

        // Keep the traversal identical to `encode_scene`: each child blur scene is encoded when its
        // `PreparedSceneBatch::Blurs` entry is encountered. This matters when callers construct
        // nested scenes with independent animation-value arrays.
        if scene.blurs.is_empty() {
            return;
        }
        for batch in scene.prepared_batches() {
            let PreparedSceneBatch::Blurs(range) = batch else {
                continue;
            };
            for blur in &scene.blurs[range.clone()] {
                if self.animation_values.len() / PACKED_ANIMATION_VALUE_BYTES
                    >= MAX_ANIMATION_VALUES
                {
                    return;
                }
                self.append_retained_animation_values(&blur.content, &[], summary, false);
            }
        }
    }
}
