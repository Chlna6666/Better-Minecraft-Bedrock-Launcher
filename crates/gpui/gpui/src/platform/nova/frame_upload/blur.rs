use super::*;
#[cfg(test)]
mod damage_tests;

const BLUR_ORDER_OFFSET: usize = 0;
const BLUR_DOWNSAMPLE_OFFSET: usize = 4;
const BLUR_LEVELS_OFFSET: usize = 8;
const BLUR_RECOMPUTE_OVERLAP_OFFSET: usize = 12;
const BLUR_BOUNDS_X_OFFSET: usize = 16;
const BLUR_BOUNDS_Y_OFFSET: usize = 20;
const BLUR_BOUNDS_WIDTH_OFFSET: usize = 24;
const BLUR_BOUNDS_HEIGHT_OFFSET: usize = 28;
const BLUR_RADIUS_OFFSET: usize = 112;
const BLUR_COMPOSITE_KIND_OFFSET: usize = 132;
const BLUR_LENS_AMPLITUDE_OFFSET: usize = 136;
/// Draw-order sentinel used only by renderer-side damage lookup. The packed GPU primitive keeps its
/// real order; Nova's backdrop shader does not consume this config order. This lets a retained
/// composite-only animation ignore Scene's conservative self-animation `mark_full` without hiding
/// real source damage from other animations or static scene changes.
const BLUR_IGNORE_ANIMATION_DAMAGE_ORDER: u32 = u32::MAX;

/// Renderer target-layout identity for one blur slot.
///
/// Radius is deliberately excluded: it changes the convolution coefficients, not the texture
/// dimensions/resource bindings. Keeping it out of the target key lets animated radius reuse the
/// same ping/pong allocation instead of tearing down GPU resources every frame.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::platform::nova) struct BackdropBlurReuseKey {
    source_group: u32,
    downsample: u8,
    levels: u8,
}

/// One renderer-side canonical blur configuration.
///
/// `member_first..=member_last` identifies the primitive span owned by one reusable GPU target.
/// Bounds and radius deliberately do not participate in target-layout identity, so animated
/// glass can move or change sigma without destroying and recreating ping/pong textures.
#[derive(Clone, Copy, Debug)]
pub(in crate::platform::nova) struct BackdropBlurConfig {
    source_group: u32,
    member_first: u32,
    member_last: u32,
    order: u32,
    order_last: u32,
    downsample: u8,
    levels: u8,
    radius_bits: u32,
    bounds_bits: [u32; 4],
    animation_slot_plus_one: u32,
    recompute_overlap: bool,
}

impl BackdropBlurConfig {
    fn new(
        source_group: u32,
        member_index: u32,
        order: u32,
        downsample: u8,
        levels: u8,
        radius: f32,
        bounds: [f32; 4],
        recompute_overlap: bool,
    ) -> Self {
        let downsample = downsample.max(1);
        let levels = levels.clamp(1, MAX_BACKDROP_BLUR_LEVELS);
        let radius = if radius.is_finite() {
            radius.max(0.0)
        } else {
            0.0
        };
        // The style layer owns the quality policy. Respect its explicit downsample request instead
        // of silently forcing small/medium-radius glass back to full resolution. This keeps Nova's
        // bandwidth policy identical on DX12 and Vulkan and allows full-window effects to opt into
        // lower-resolution separable filtering without changing their visual radius.
        let bounds = bounds.map(|value| if value.is_finite() { value } else { 0.0 });
        Self {
            source_group,
            member_first: member_index,
            member_last: member_index,
            order,
            order_last: order,
            downsample,
            levels,
            radius_bits: radius.to_bits(),
            bounds_bits: bounds.map(f32::to_bits),
            animation_slot_plus_one: 0,
            recompute_overlap,
        }
    }

    pub(in crate::platform::nova) fn downsample(self) -> u8 {
        self.downsample
    }

    /// Blur radius in source/device pixels. It is intentionally not quantized; 0.1px stays 0.1px.
    pub(in crate::platform::nova) fn radius(self) -> f32 {
        f32::from_bits(self.radius_bits)
    }

    /// Returns `[x, y, width, height]` in source/device pixels.
    pub(in crate::platform::nova) fn bounds(self) -> [f32; 4] {
        self.bounds_bits.map(f32::from_bits)
    }

    pub(in crate::platform::nova) fn order_range(self) -> std::ops::RangeInclusive<u32> {
        self.order..=self.order_last
    }

    pub(in crate::platform::nova) fn animation_slot_plus_one(self) -> u32 {
        self.animation_slot_plus_one
    }

    fn with_animation_slot(mut self, animation_slot_plus_one: u32) -> Self {
        self.animation_slot_plus_one = animation_slot_plus_one;
        self
    }

    pub(in crate::platform::nova) fn reuse_key(self) -> BackdropBlurReuseKey {
        BackdropBlurReuseKey {
            source_group: self.source_group,
            downsample: self.downsample,
            levels: self.levels,
        }
    }

    /// Stable GPU-target identity. Animated bounds, radius and draw order are intentionally excluded.
    pub(in crate::platform::nova) fn same_target_slot(self, other: Self) -> bool {
        self.reuse_key() == other.reuse_key()
            && self.member_first == other.member_first
            && self.member_last == other.member_last
            && self.recompute_overlap == other.recompute_overlap
    }

    /// Returns whether this canonical target owns the primitive represented by `other`.
    pub(in crate::platform::nova) fn owns(self, other: Self) -> bool {
        self.reuse_key() == other.reuse_key()
            && other.member_first == other.member_last
            && other.member_first >= self.member_first
            && other.member_first <= self.member_last
            && (!self.recompute_overlap || self.same_target_slot(other))
    }

    pub(in crate::platform::nova) fn covers(self, other: Self) -> bool {
        self.owns(other)
    }

    /// Returns whether this canonical target owns the packed blur primitive at `index`.
    ///
    /// This deliberately ignores source-group/reuse metadata. Target allocation uses it only to
    /// decide whether an element-filter capture needs a separate source texture; the caller already
    /// knows the queried index belongs to an element capture.
    pub(in crate::platform::nova) fn contains_member_index(self, index: u32) -> bool {
        index >= self.member_first && index <= self.member_last
    }

    /// Merged outputs never provide an independently reusable captured source.
    pub(in crate::platform::nova) fn exclusively_contains_member_index(self, index: u32) -> bool {
        self.member_first == index && self.member_last == index
    }

    fn ignores_animation_damage(self) -> bool {
        self.order == BLUR_IGNORE_ANIMATION_DAMAGE_ORDER
            && self.order_last == BLUR_IGNORE_ANIMATION_DAMAGE_ORDER
    }

    fn should_merge_with(self, other: Self) -> bool {
        !self.recompute_overlap
            && !other.recompute_overlap
            // Damage-order sentinels are draw-time metadata, not actual scene order. Never merge a
            // composite-only sentinel config with a regular config or its order range would span
            // real scene orders and accidentally re-enable the conservative full refresh.
            && self.ignores_animation_damage() == other.ignores_animation_damage()
            // Separate simultaneously visible filters with different kernels. Radius is excluded
            // only from allocation identity, not from filtered-result reuse.
            && self.radius_bits == other.radius_bits
            // One Gaussian pass can sample only one renderer animation slot.
            && self.animation_slot_plus_one == other.animation_slot_plus_one
            && self.reuse_key() == other.reuse_key()
            && self.member_last.saturating_add(1) == other.member_first
            && source_regions_overlap(self, other)
    }

    fn union_bounds(self, other: Self) -> Self {
        let left = self.bounds();
        let right = other.bounds();
        let x = left[0].min(right[0]);
        let y = left[1].min(right[1]);
        let right_edge = (left[0] + left[2]).max(right[0] + right[2]);
        let bottom_edge = (left[1] + left[3]).max(right[1] + right[3]);
        let mut merged = Self::new(
            self.source_group,
            self.member_first,
            self.order.min(other.order),
            self.downsample,
            self.levels,
            self.radius(),
            [x, y, (right_edge - x).max(0.0), (bottom_edge - y).max(0.0)],
            false,
        );
        merged.member_last = other.member_last.max(self.member_last);
        merged.order_last = self.order_last.max(other.order_last);
        merged.animation_slot_plus_one = self.animation_slot_plus_one;
        merged
    }
}

impl PartialEq for BackdropBlurConfig {
    fn eq(&self, other: &Self) -> bool {
        self.same_target_slot(*other)
    }
}

impl Eq for BackdropBlurConfig {}

#[cfg(test)]
pub(in crate::platform::nova) fn test_zero_radius_blur_config(
    member_index: u32,
) -> BackdropBlurConfig {
    BackdropBlurConfig::new(
        0,
        member_index,
        member_index,
        1,
        1,
        0.0,
        [0.0, 0.0, 64.0, 32.0],
        false,
    )
}

#[cfg(test)]
pub(in crate::platform::nova) fn test_backdrop_blur_config(
    downsample: u8,
    levels: u8,
) -> BackdropBlurConfig {
    BackdropBlurConfig::new(
        0,
        0,
        0,
        downsample,
        levels,
        12.0,
        [0.0, 0.0, 64.0, 32.0],
        false,
    )
}

#[cfg(test)]
pub(in crate::platform::nova) fn test_gaussian_capture_config(
    member_index: u32,
) -> BackdropBlurConfig {
    BackdropBlurConfig::new(
        0,
        member_index,
        member_index,
        1,
        2,
        12.0,
        [0.0, 0.0, 64.0, 32.0],
        false,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::platform::nova) struct BackdropBlurRun {
    pub(in crate::platform::nova) first: u32,
    pub(in crate::platform::nova) count: u32,
    pub(in crate::platform::nova) config: BackdropBlurConfig,
}

impl FrameUpload {
    pub(in crate::platform::nova) fn backdrop_blur_configs(&self) -> &[BackdropBlurConfig] {
        &self.backdrop_blur_configs
    }

    pub(in crate::platform::nova) fn blur_config_at(
        &self,
        index: u32,
    ) -> Option<BackdropBlurConfig> {
        self.backdrop_blur_config_at(index, index)
    }

    pub(in crate::platform::nova) fn refresh_backdrop_blur_configs(&mut self) {
        let mut configs = std::mem::take(&mut self.backdrop_blur_configs);
        configs.clear();
        for batch in &self.batches {
            match *batch {
                UploadedBatch::BackdropBlurs { first, count } => {
                    self.append_backdrop_blur_configs_for_range(&mut configs, first, count);
                }
                UploadedBatch::CompositeBlur { index } => {
                    // The packed compositor descriptor keeps its shader index,
                    // but Window Root Color is not a Filter target or Gaussian pass.
                    if self.root_color.map(|root| root.index) != Some(index)
                        && let Some(config) = self.blur_config_at(index)
                    {
                        configs.push(config);
                    }
                }
                UploadedBatch::SolidQuads { .. }
                | UploadedBatch::Quads { .. }
                | UploadedBatch::Shadows { .. }
                | UploadedBatch::PathRasterization { .. }
                | UploadedBatch::Paths { .. }
                | UploadedBatch::MonoSprites { .. }
                | UploadedBatch::PolySprites { .. }
                | UploadedBatch::Underlines { .. }
                | UploadedBatch::BeginBlur { .. }
                | UploadedBatch::EndBlur { .. }
                | UploadedBatch::RendererExtensions { .. } => {}
            }
        }
        self.backdrop_blur_configs = configs;
    }

    pub(in crate::platform::nova) fn blur_configs_in_range(
        &self,
        first: u32,
        count: u32,
    ) -> Vec<BackdropBlurConfig> {
        let mut configs = Vec::<BackdropBlurConfig>::new();
        self.append_backdrop_blur_configs_for_range(&mut configs, first, count);
        configs
    }

    fn append_backdrop_blur_configs_for_range(
        &self,
        configs: &mut Vec<BackdropBlurConfig>,
        first: u32,
        count: u32,
    ) {
        let Some(end) = first.checked_add(count) else {
            return;
        };
        for primitive_index in first..end {
            let Some(config) = self.backdrop_blur_config_at(primitive_index, first) else {
                continue;
            };
            if let Some(previous) = configs.last_mut()
                && previous.should_merge_with(config)
            {
                *previous = previous.union_bounds(config);
            } else {
                configs.push(config);
            }
        }
    }

    /// Rebuilds the two axis pass records. Both source axes are still full resolution at the point
    /// where their convolution runs; X is downsampled by the first target and Y by the second.
    pub(in crate::platform::nova) fn rebuild_backdrop_blur_passes(&mut self) {
        self.backdrop_blur_passes.clear();
        self.backdrop_blur_passes.reserve(
            self.backdrop_blur_configs
                .len()
                .saturating_mul(BACKDROP_BLUR_PASS_BYTES * 2),
        );
        let mut cached_key = None::<(u32, u32)>;
        let mut cached_pass = [0_u8; BACKDROP_BLUR_PASS_BYTES];
        for config in &self.backdrop_blur_configs {
            let radius = config.radius().max(1.0 / 4096.0);
            let animation_slot_plus_one = config.animation_slot_plus_one();
            let key = (radius.to_bits(), animation_slot_plus_one);
            if cached_key == Some(key) {
                self.backdrop_blur_passes.extend_from_slice(&cached_pass);
                self.backdrop_blur_passes.extend_from_slice(&cached_pass);
                continue;
            }

            let start = self.backdrop_blur_passes.len();
            write_animated_blur_pass(
                &mut self.backdrop_blur_passes,
                radius,
                animation_slot_plus_one,
            );
            let end = self.backdrop_blur_passes.len();
            debug_assert_eq!(end.saturating_sub(start), BACKDROP_BLUR_PASS_BYTES);
            if let Some(record) = self.backdrop_blur_passes.get(start..end) {
                cached_pass.copy_from_slice(record);
                cached_key = Some(key);
            }
            self.backdrop_blur_passes.extend_from_within(start..end);
        }
    }

    pub(in crate::platform::nova) fn for_each_backdrop_blur_run(
        &self,
        first: u32,
        count: u32,
        mut visit: impl FnMut(BackdropBlurRun),
    ) {
        let Some(end) = first.checked_add(count) else {
            return;
        };
        for primitive_index in first..end {
            let Some(config) = self.backdrop_blur_config_at(primitive_index, first) else {
                continue;
            };
            visit(BackdropBlurRun {
                first: primitive_index,
                count: 1,
                config,
            });
        }
    }

    fn backdrop_blur_config_at(
        &self,
        primitive_index: u32,
        source_group: u32,
    ) -> Option<BackdropBlurConfig> {
        // Composite-only animation uses the unanimated primitive as the filter description. The
        // sampled primitive remains in `backdrop_blurs`/AnimatedUpload.bytes for the final GPU
        // composite, so scale/opacity can move at frame rate without changing Gaussian coverage.
        if self
            .backdrop_blur_use_base_filter_indices
            .contains(&primitive_index)
            && let Some(blur) = self.base_animated_backdrop_blur(primitive_index)
        {
            let order = if self
                .backdrop_blur_ignore_animation_damage_indices
                .contains(&primitive_index)
            {
                BLUR_IGNORE_ANIMATION_DAMAGE_ORDER
            } else {
                blur.order
            };
            return Some(BackdropBlurConfig::new(
                source_group,
                primitive_index,
                order,
                blur.downsample,
                blur.levels,
                blur.radius.0,
                dilated_bounds(
                    [
                        blur.bounds.origin.x.0,
                        blur.bounds.origin.y.0,
                        blur.bounds.size.width.0,
                        blur.bounds.size.height.0,
                    ],
                    blur.lens_footprint(),
                ),
                blur.recompute_overlap,
            ));
        }

        let primitive_usize = usize::try_from(primitive_index).ok()?;
        let offset = primitive_usize.checked_mul(PACKED_BACKDROP_BLUR_BYTES)?;
        let record = self
            .backdrop_blurs
            .get(offset..offset.checked_add(PACKED_BACKDROP_BLUR_BYTES)?)?;
        let order = read_u32(record, BLUR_ORDER_OFFSET)?;
        let downsample = read_u32(record, BLUR_DOWNSAMPLE_OFFSET)?;
        let levels = read_u32(record, BLUR_LEVELS_OFFSET)?;
        let recompute_overlap = read_u32(record, BLUR_RECOMPUTE_OVERLAP_OFFSET)? != 0;
        let radius = f32::from_bits(read_u32(record, BLUR_RADIUS_OFFSET)?);
        let animation_slot_plus_one = read_u32(record, BLUR_COMPOSITE_KIND_OFFSET)? >> 2;
        let bounds = [
            f32::from_bits(read_u32(record, BLUR_BOUNDS_X_OFFSET)?),
            f32::from_bits(read_u32(record, BLUR_BOUNDS_Y_OFFSET)?),
            f32::from_bits(read_u32(record, BLUR_BOUNDS_WIDTH_OFFSET)?),
            f32::from_bits(read_u32(record, BLUR_BOUNDS_HEIGHT_OFFSET)?),
        ];
        Some(
            BackdropBlurConfig::new(
                source_group,
                primitive_index,
                order,
                u8::try_from(downsample).ok()?.max(1),
                u8::try_from(levels)
                    .ok()?
                    .clamp(1, MAX_BACKDROP_BLUR_LEVELS),
                radius,
                dilated_bounds(
                    bounds,
                    crate::backdrop_lens_footprint(f32::from_bits(read_u32(
                        record,
                        BLUR_LENS_AMPLITUDE_OFFSET,
                    )?)),
                ),
                recompute_overlap,
            )
            .with_animation_slot(animation_slot_plus_one),
        )
    }
}

fn source_regions_overlap(left: BackdropBlurConfig, right: BackdropBlurConfig) -> bool {
    let support = 3.0 * left.radius().max(right.radius()).max(0.0) + 1.0;
    let left = dilated_bounds(left.bounds(), support);
    let right = dilated_bounds(right.bounds(), support);
    rects_overlap(left, right)
}

fn dilated_bounds(bounds: [f32; 4], amount: f32) -> [f32; 4] {
    [
        bounds[0] - amount,
        bounds[1] - amount,
        (bounds[2] + amount * 2.0).max(0.0),
        (bounds[3] + amount * 2.0).max(0.0),
    ]
}

fn rects_overlap(left: [f32; 4], right: [f32; 4]) -> bool {
    let left_right = left[0] + left[2];
    let left_bottom = left[1] + left[3];
    let right_right = right[0] + right[2];
    let right_bottom = right[1] + right[3];
    left[0] <= right_right
        && right[0] <= left_right
        && left[1] <= right_bottom
        && right[1] <= left_bottom
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_ne_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_blur_record(
        upload: &mut FrameUpload,
        order: u32,
        downsample: u8,
        levels: u8,
        radius: f32,
        bounds: [f32; 4],
        recompute_overlap: bool,
    ) {
        let start = upload.backdrop_blurs.len();
        upload
            .backdrop_blurs
            .resize(start + PACKED_BACKDROP_BLUR_BYTES, 0);
        upload.backdrop_blurs[start + BLUR_ORDER_OFFSET..start + BLUR_ORDER_OFFSET + 4]
            .copy_from_slice(&order.to_ne_bytes());
        upload.backdrop_blurs[start + BLUR_DOWNSAMPLE_OFFSET..start + BLUR_DOWNSAMPLE_OFFSET + 4]
            .copy_from_slice(&u32::from(downsample).to_ne_bytes());
        upload.backdrop_blurs[start + BLUR_LEVELS_OFFSET..start + BLUR_LEVELS_OFFSET + 4]
            .copy_from_slice(&u32::from(levels).to_ne_bytes());
        upload.backdrop_blurs
            [start + BLUR_RECOMPUTE_OVERLAP_OFFSET..start + BLUR_RECOMPUTE_OVERLAP_OFFSET + 4]
            .copy_from_slice(&u32::from(recompute_overlap).to_ne_bytes());
        for (offset, value) in [
            (BLUR_BOUNDS_X_OFFSET, bounds[0]),
            (BLUR_BOUNDS_Y_OFFSET, bounds[1]),
            (BLUR_BOUNDS_WIDTH_OFFSET, bounds[2]),
            (BLUR_BOUNDS_HEIGHT_OFFSET, bounds[3]),
        ] {
            upload.backdrop_blurs[start + offset..start + offset + 4]
                .copy_from_slice(&value.to_bits().to_ne_bytes());
        }
        upload.backdrop_blurs[start + BLUR_RADIUS_OFFSET..start + BLUR_RADIUS_OFFSET + 4]
            .copy_from_slice(&radius.to_bits().to_ne_bytes());
    }

    #[test]
    fn animated_blur_pass_carries_renderer_animation_slot_without_changing_stride() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        let slot_plus_one = 3_u32;
        upload.backdrop_blurs[BLUR_COMPOSITE_KIND_OFFSET..BLUR_COMPOSITE_KIND_OFFSET + 4]
            .copy_from_slice(&(1_u32 | (slot_plus_one << 2)).to_ne_bytes());
        upload
            .batches
            .push(UploadedBatch::CompositeBlur { index: 0 });

        upload.refresh_backdrop_blur_configs();
        assert_eq!(upload.backdrop_blur_configs().len(), 1);
        assert_eq!(
            upload.backdrop_blur_configs()[0].animation_slot_plus_one(),
            slot_plus_one
        );
        upload.rebuild_backdrop_blur_passes();
        assert_eq!(
            upload.backdrop_blur_passes.len(),
            BACKDROP_BLUR_PASS_BYTES * 2
        );
        assert_eq!(
            read_u32(&upload.backdrop_blur_passes, 40),
            Some(slot_plus_one)
        );
    }

    #[test]
    fn overlapping_adjacent_blurs_share_one_filter_target_by_default() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        push_blur_record(
            &mut upload,
            10,
            1,
            2,
            18.0,
            [200.0, 20.0, 300.0, 80.0],
            false,
        );
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 2 });

        upload.refresh_backdrop_blur_configs();
        let configs = upload.backdrop_blur_configs();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].bounds(), [0.0, 0.0, 500.0, 100.0]);
    }

    #[test]
    fn overlapping_blurs_with_different_radii_do_not_share_filter_results() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 10, 1, 2, 12.0, [0.0, 0.0, 300.0, 80.0], false);
        push_blur_record(
            &mut upload,
            10,
            1,
            2,
            18.0,
            [200.0, 20.0, 300.0, 80.0],
            false,
        );
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 2 });

        upload.refresh_backdrop_blur_configs();
        assert_eq!(upload.backdrop_blur_configs().len(), 2);
    }

    #[test]
    fn disjoint_equal_blurs_keep_separate_filter_targets() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 10, 1, 2, 18.0, [0.0, 0.0, 100.0, 60.0], false);
        push_blur_record(
            &mut upload,
            10,
            1,
            2,
            18.0,
            [800.0, 400.0, 100.0, 60.0],
            false,
        );
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 2 });

        upload.refresh_backdrop_blur_configs();
        assert_eq!(upload.backdrop_blur_configs().len(), 2);
    }

    #[test]
    fn overlap_recompute_parameter_keeps_independent_targets() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], true);
        push_blur_record(
            &mut upload,
            10,
            1,
            2,
            18.0,
            [200.0, 20.0, 300.0, 80.0],
            true,
        );
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 2 });

        upload.refresh_backdrop_blur_configs();
        assert_eq!(upload.backdrop_blur_configs().len(), 2);
    }

    #[test]
    fn target_set_equality_ignores_animated_bounds() {
        let left = BackdropBlurConfig::new(0, 0, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        let right = BackdropBlurConfig::new(0, 0, 10, 1, 2, 18.0, [12.0, 4.0, 320.0, 80.0], false);
        assert_eq!(left, right);
    }

    #[test]
    fn target_set_equality_ignores_animated_radius() {
        let left = BackdropBlurConfig::new(0, 0, 10, 1, 2, 12.0, [0.0, 0.0, 300.0, 80.0], false);
        let right = BackdropBlurConfig::new(0, 0, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        assert_eq!(left, right);
    }

    #[test]
    fn ignored_animation_damage_does_not_merge_with_regular_order() {
        let ignored = BackdropBlurConfig::new(
            0,
            0,
            BLUR_IGNORE_ANIMATION_DAMAGE_ORDER,
            1,
            2,
            18.0,
            [0.0, 0.0, 300.0, 80.0],
            false,
        );
        let regular =
            BackdropBlurConfig::new(0, 1, 10, 1, 2, 18.0, [200.0, 20.0, 300.0, 80.0], false);
        assert!(!ignored.should_merge_with(regular));
    }

    #[test]
    fn different_source_groups_never_share_targets() {
        let left = BackdropBlurConfig::new(0, 0, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        let right = BackdropBlurConfig::new(2, 0, 10, 1, 2, 18.0, [0.0, 0.0, 300.0, 80.0], false);
        assert_ne!(left.reuse_key(), right.reuse_key());
    }

    #[test]
    fn requested_downsample_is_preserved_for_ui_glass() {
        let config = BackdropBlurConfig::new(0, 0, 10, 4, 2, 2.0, [0.0, 0.0, 1200.0, 80.0], false);
        assert_eq!(config.downsample(), 4);
    }

    #[test]
    fn subpixel_blur_radius_is_not_quantized_to_one_pixel() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 1, 1, 1, 0.1, [8.0, 12.0, 320.0, 180.0], false);
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 1 });

        upload.refresh_backdrop_blur_configs();
        let configs = upload.backdrop_blur_configs();
        assert_eq!(configs.len(), 1);
        assert!((configs[0].radius() - 0.1).abs() <= f32::EPSILON);
    }

    #[test]
    fn gaussian_pass_parameters_are_precomputed_and_normalized() {
        let mut upload = FrameUpload::default();
        push_blur_record(&mut upload, 1, 1, 1, 0.1, [8.0, 12.0, 320.0, 180.0], false);
        upload
            .batches
            .push(UploadedBatch::BackdropBlurs { first: 0, count: 1 });
        upload.refresh_backdrop_blur_configs();
        upload.rebuild_backdrop_blur_passes();

        assert_eq!(
            upload.backdrop_blur_passes.len(),
            BACKDROP_BLUR_PASS_BYTES * 2
        );
        assert_eq!(
            &upload.backdrop_blur_passes[..BACKDROP_BLUR_PASS_BYTES],
            &upload.backdrop_blur_passes[BACKDROP_BLUR_PASS_BYTES..]
        );
        for pass in 0..2 {
            let base = pass * BACKDROP_BLUR_PASS_BYTES;
            let read_f32 = |offset: usize| {
                f32::from_ne_bytes(
                    upload.backdrop_blur_passes[base + offset..base + offset + 4]
                        .try_into()
                        .unwrap(),
                )
            };
            let offsets = [read_f32(0), read_f32(4), read_f32(8), read_f32(12)];
            let weights = [read_f32(16), read_f32(20), read_f32(24), read_f32(28)];
            let center = read_f32(32);
            assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(weights.iter().all(|weight| *weight >= 0.0));
            let sum = center + weights.iter().sum::<f32>() * 2.0;
            assert!((sum - 1.0).abs() < 1e-5);
        }
    }
}
