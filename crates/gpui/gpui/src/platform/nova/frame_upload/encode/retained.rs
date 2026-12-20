#[cfg(test)]
mod cache_tests;

use super::*;
/// Do not emit hundreds of native draws when static/animated Quads alternate.
/// The paint stream itself is the only source of truth: measure the split
/// heuristic in the encoding pass, then merge at most nine tentative batches
/// when splitting would be counterproductive.
const MIN_STATIC_QUAD_RUN: usize = 8;
const MAX_QUAD_ANIMATION_TRANSITIONS: usize = 8;

impl FrameUpload {
    pub(super) fn encode_quad_range<'a>(
        &mut self,
        quads: impl IntoIterator<Item = &'a crate::Quad>,
        is_solid: bool,
        summary: &mut FrameUploadSummary,
    ) -> u32 {
        let initial_batch = self.batches.len();
        let initial_quad = (self.quads.len() / PACKED_QUAD_BYTES) as u32;
        let mut batch_first = initial_quad;
        let mut batch_count = 0_u32;
        let mut total_count = 0_u32;
        let mut previous_animated = None;
        let mut transitions = 0usize;
        let mut static_run = 0usize;
        let mut longest_static_run = 0usize;
        let mut batch_visual_bounds = None;
        let mut batch_cullable = true;

        // Pack and classify in the same pass. Split tentatively at the first
        // eight state changes; after the ninth we keep one continuing batch.
        // Invalid and clipped Quads do not enter GPU memory or the heuristic.
        for quad in quads {
            if clip_is_degenerate(&quad.content_mask) {
                continue;
            }
            let animated = quad.animation_id.is_some();
            let primitive_index = (self.quads.len() / PACKED_QUAD_BYTES) as u32;
            if previous_animated.is_some_and(|old| old != animated) {
                transitions = transitions.saturating_add(1);
                if transitions <= MAX_QUAD_ANIMATION_TRANSITIONS {
                    self.append_quad_batch(batch_first, batch_count, is_solid, batch_visual_bounds);
                    batch_first = primitive_index;
                    batch_count = 0;
                    batch_visual_bounds = None;
                    batch_cullable = true;
                }
            }
            previous_animated = Some(animated);
            if animated {
                static_run = 0;
            } else {
                static_run = static_run.saturating_add(1);
                longest_static_run = longest_static_run.max(static_run);
            }
            if batch_cullable && !merge_static_quad_bounds(&mut batch_visual_bounds, quad) {
                batch_cullable = false;
                batch_visual_bounds = None;
            }
            self.quads.write(|bytes| write_quad(bytes, quad));
            register_scene_animated_primitive(
                self,
                summary,
                quad.animation_id.map(|_| crate::Primitive::Quad(*quad)),
                AnimatedPrimitiveKind::Quad,
                primitive_index,
            );
            batch_count = batch_count.saturating_add(1);
            total_count = total_count.saturating_add(1);
        }

        if batch_count != 0 {
            self.append_quad_batch(batch_first, batch_count, is_solid, batch_visual_bounds);
        }
        // Mixed runs are worth splitting only when they contain a substantial
        // static section and no more than eight state changes. Collapse the
        // tentative contiguous batches in-place otherwise; no new Scene,
        // Upload stream, or temporary batch vector is created.
        if transitions > 0
            && (transitions > MAX_QUAD_ANIMATION_TRANSITIONS
                || longest_static_run < MIN_STATIC_QUAD_RUN)
        {
            self.batches.truncate(initial_batch);
            self.batch_visual_bounds.truncate(initial_batch);
            self.append_quad_batch(initial_quad, total_count, is_solid, None);
        }
        // Count exactly the written instances once, independent of how many
        // candidate batches were retained or collapsed.
        summary.quad_count = summary.quad_count.saturating_add(total_count);
        total_count
    }

    fn append_quad_batch(
        &mut self,
        first: u32,
        count: u32,
        is_solid: bool,
        visual_bounds: Option<crate::Bounds<crate::ScaledPixels>>,
    ) {
        self.batches.push(if is_solid {
            UploadedBatch::SolidQuads { first, count }
        } else {
            UploadedBatch::Quads { first, count }
        });
        self.batch_visual_bounds.push(visual_bounds);
    }
}

impl RetainedChunkCache {
    pub(super) fn begin_frame(&mut self) {
        // Zero is reserved as the never-used marker. On wrap, retire all
        // map entries rather than accidentally validating an ancient epoch.
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        if self.frame_epoch == 0 {
            self.layer_scene_encodings.clear();
            self.frame_epoch = 1;
        }
    }

    pub(super) fn prune_retained_chunks(&mut self) {
        let epoch = self.frame_epoch;
        self.layer_scene_encodings
            .retain(|_, layer| layer.last_used_epoch == epoch);
    }
}

#[cfg(test)]
mod static_dynamic_batch_tests {

    use super::*;

    #[test]
    fn dense_canvas_keeps_following_animated_quads() {
        let rect = crate::bounds(
            crate::point(crate::ScaledPixels(0.), crate::ScaledPixels(0.)),
            crate::size(crate::ScaledPixels(8.), crate::ScaledPixels(8.)),
        );
        let plain = crate::Quad {
            bounds: rect,
            content_mask: crate::ContentMask::new(rect),
            ..Default::default()
        };
        let animated = crate::Quad {
            animation_id: Some(crate::SceneAnimationId(7)),
            ..plain
        };
        let mut upload = FrameUpload::default();
        let mut summary = FrameUploadSummary::default();
        upload.encode_quad_range(std::iter::repeat_n(&plain, 24_576), false, &mut summary);
        let count = upload.encode_quad_range(std::iter::repeat_n(&animated, 768), false, &mut summary);
        assert_eq!(count, 768);
        assert_eq!(summary.animation_binding_count, 768);
        assert_eq!(summary.quad_count, 25_344);
        assert_eq!(upload.quads.len(), 25_344 * PACKED_QUAD_BYTES);
    }


    #[test]
    fn long_static_runs_near_one_animation_become_separately_cullable_batches() {
        let rect = crate::bounds(
            crate::point(crate::ScaledPixels(10.0), crate::ScaledPixels(15.0)),
            crate::size(crate::ScaledPixels(20.0), crate::ScaledPixels(25.0)),
        );
        let plain = crate::Quad {
            bounds: rect,
            content_mask: crate::ContentMask::new(rect),
            ..Default::default()
        };
        let mut animated = plain;
        animated.animation_id = Some(crate::SceneAnimationId(7));
        let mut source = vec![plain; 10];
        source.push(animated);
        source.extend([plain; 10]);

        let mut upload = FrameUpload::default();
        let mut summary = FrameUploadSummary::default();
        let count = upload.encode_quad_range(&source, false, &mut summary);
        assert_eq!(count, 21);
        assert_eq!(summary.quad_count, 21);
        assert_eq!(upload.quads.len(), 21 * PACKED_QUAD_BYTES);
        assert_eq!(upload.batches.len(), 3);
        assert!(matches!(
            upload.batches[0],
            UploadedBatch::Quads { count: 10, .. }
        ));
        assert!(matches!(
            upload.batches[1],
            UploadedBatch::Quads { count: 1, .. }
        ));
        assert!(matches!(
            upload.batches[2],
            UploadedBatch::Quads { count: 10, .. }
        ));
    }


    #[test]
    fn heavily_interleaved_animations_remain_a_single_gpu_draw_batch() {
        let rect = crate::bounds(
            crate::point(crate::ScaledPixels(10.0), crate::ScaledPixels(15.0)),
            crate::size(crate::ScaledPixels(20.0), crate::ScaledPixels(25.0)),
        );
        let plain = crate::Quad {
            bounds: rect,
            content_mask: crate::ContentMask::new(rect),
            ..Default::default()
        };
        let mut animated = plain;
        animated.animation_id = Some(crate::SceneAnimationId(7));
        let source: Vec<_> = (0..32)
            .map(|index| if index % 2 == 0 { plain } else { animated })
            .collect();
        let mut upload = FrameUpload::default();
        let mut summary = FrameUploadSummary::default();
        upload.encode_quad_range(&source, false, &mut summary);
        assert_eq!(upload.batches.len(), 1);
        assert_eq!(upload.batch_visual_bounds.len(), 1);
        assert!(upload.batch_visual_bounds[0].is_none());
        assert_eq!(summary.quad_count, 32);
    }

    #[test]
    fn short_static_runs_merge_without_paint_order_or_bounds_loss() {
        let rect = crate::bounds(
            crate::point(crate::ScaledPixels(10.0), crate::ScaledPixels(15.0)),
            crate::size(crate::ScaledPixels(20.0), crate::ScaledPixels(25.0)),
        );
        let plain = crate::Quad {
            bounds: rect,
            content_mask: crate::ContentMask::new(rect),
            ..Default::default()
        };
        let mut animated = plain;
        animated.animation_id = Some(crate::SceneAnimationId(7));
        let source = [plain, plain, animated, plain, plain];
        let mut upload = FrameUpload::default();
        let mut summary = FrameUploadSummary::default();
        assert_eq!(upload.encode_quad_range(&source, false, &mut summary), 5);
        assert_eq!(summary.quad_count, 5);
        assert_eq!(upload.quads.len(), 5 * PACKED_QUAD_BYTES);
        assert_eq!(upload.batches.len(), 1);
        assert_eq!(upload.batch_visual_bounds, vec![None]);
        assert!(matches!(
            upload.batches[0],
            UploadedBatch::Quads { first: 0, count: 5 }
        ));
    }

    #[test]
    fn split_policy_matches_the_previous_full_scan_for_visible_quads() {
        let rect = crate::bounds(
            crate::point(crate::ScaledPixels(5.0), crate::ScaledPixels(5.0)),
            crate::size(crate::ScaledPixels(8.0), crate::ScaledPixels(8.0)),
        );
        let plain = crate::Quad {
            bounds: rect,
            content_mask: crate::ContentMask::new(rect),
            ..Default::default()
        };
        let mut animated = plain;
        animated.animation_id = Some(crate::SceneAnimationId(11));
        let mut clipped = plain;
        clipped.content_mask = crate::ContentMask::default();
        let mut seed = 0x9e37_79b9_u32;
        for _ in 0..400 {
            let len = (seed as usize % 80) + 1;
            let mut source = Vec::with_capacity(len);
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                source.push(match seed % 9 {
                    0 | 1 | 2 => animated,
                    3 => clipped,
                    _ => plain,
                });
            }
            let visible: Vec<_> = source
                .iter()
                .filter(|quad| !clip_is_degenerate(&quad.content_mask))
                .collect();
            let transitions = visible
                .windows(2)
                .filter(|pair| pair[0].animation_id.is_some() != pair[1].animation_id.is_some())
                .count();
            let mut longest_static_run = 0usize;
            let mut static_run = 0usize;
            for quad in &visible {
                if quad.animation_id.is_some() {
                    static_run = 0;
                } else {
                    static_run += 1;
                    longest_static_run = longest_static_run.max(static_run);
                }
            }
            let should_split = transitions > 0
                && transitions <= MAX_QUAD_ANIMATION_TRANSITIONS
                && longest_static_run >= MIN_STATIC_QUAD_RUN;
            let mut expected_counts = Vec::new();
            if should_split {
                for quad in &visible {
                    let animated = quad.animation_id.is_some();
                    if expected_counts
                        .last()
                        .is_none_or(|(state, _)| *state != animated)
                    {
                        expected_counts.push((animated, 0u32));
                    }
                    expected_counts.last_mut().unwrap().1 += 1;
                }
            } else if !visible.is_empty() {
                expected_counts.push((
                    visible.iter().any(|q| q.animation_id.is_some()),
                    visible.len() as u32,
                ));
            }
            let mut upload = FrameUpload::default();
            let mut summary = FrameUploadSummary::default();
            let emitted = upload.encode_quad_range(&source, false, &mut summary);
            assert_eq!(emitted as usize, visible.len());
            assert_eq!(summary.quad_count, emitted);
            assert_eq!(upload.quads.len(), emitted as usize * PACKED_QUAD_BYTES);
            assert_eq!(upload.quads.owned_len(), upload.quads.len());
            assert_eq!(upload.batches.len(), expected_counts.len());
            assert_eq!(upload.batch_visual_bounds.len(), expected_counts.len());
            let mut first = 0u32;
            for (index, (animated, count)) in expected_counts.into_iter().enumerate() {
                assert!(matches!(
                    upload.batches[index],
                    UploadedBatch::Quads { first: actual_first, count: actual_count }
                        if actual_first == first && actual_count == count
                ));
                assert_eq!(upload.batch_visual_bounds[index].is_none(), animated);
                first += count;
            }
        }
    }
}

#[cfg(test)]
mod retained_monochrome_sprite_tests {
    use super::*;

    fn sprite(x: f32) -> crate::MonochromeSprite {
        let bounds = crate::bounds(
            crate::point(crate::ScaledPixels(x), crate::ScaledPixels(4.)),
            crate::size(crate::ScaledPixels(8.), crate::ScaledPixels(8.)),
        );
        crate::MonochromeSprite {
            order: 0,
            pad: crate::MonochromeSpriteSampling::Glyph as u32,
            animation_id: None,
            bounds,
            content_mask: crate::ContentMask::new(bounds),
            color: crate::rgb(0xffffff),
            tile: crate::AtlasTile {
                texture_id: crate::AtlasTextureId {
                    index: 0,
                    kind: crate::AtlasTextureKind::Monochrome,
                },
                tile_id: crate::TileId(0),
                padding: 1,
                bounds: crate::bounds(
                    crate::point(crate::DevicePixels(1), crate::DevicePixels(1)),
                    crate::size(crate::DevicePixels(8), crate::DevicePixels(8)),
                ),
            },
            transformation: crate::TransformationMatrix::unit(),
        }
    }

    #[test]
    fn native_glyph_layer_reuses_packed_bytes_and_rejects_relocated_atlas() {
        let mut child = crate::scene::Painter::default();
        for index in 0..16 {
            child.insert_primitive(sprite(index as f32 * 8.));
        }
        child.finish();
        let child = Arc::new(child.into_scene());
        let bounds = crate::bounds(
            crate::point(crate::ScaledPixels(0.), crate::ScaledPixels(0.)),
            crate::size(crate::ScaledPixels(128.), crate::ScaledPixels(64.)),
        );
        let mut root = crate::scene::Painter::default();
        root.insert_primitive(crate::PaintBlur {
            order: 0, animation_id: None, layer_id: None, bounds,
            content_mask: crate::ContentMask::new(bounds),
            radius: crate::ScaledPixels(0.), opacity: 1.,
            content: Arc::clone(&child),
        });
        root.finish();
        let size = DrawableSize { width: 128, height: 64 };
        let encode = |upload: &mut FrameUpload, cache: &mut RetainedChunkCache| {
            upload.encode(cache, &root, &[], size, size, &RenderingParameters::system(), false, BackdropBlurQuality::Full)
        };
        let mut cache = RetainedChunkCache::default();
        cache.set_atlas_placement_generation(4);
        let mut upload = FrameUpload::default();
        let first = encode(&mut upload, &mut cache);
        assert_eq!(first.mono_sprite_count, 16);
        assert_eq!(first.retained_chunk_hits, 0);
        let cached = &cache.layer_scene_encodings[&child.revision];
        let first_id = cached.id;
        let first_bytes = Arc::clone(cached.mono_sprites.as_ref().unwrap());
        assert_eq!(upload.resident_monochrome_sprite_spans[0].range, 0..first_bytes.len());
        let second = encode(&mut upload, &mut cache);
        assert_eq!(second.mono_sprite_count, 16);
        assert_eq!(second.retained_chunk_hits, 1);
        assert_eq!(second.retained_chunk_reused_bytes, first_bytes.len());
        assert_eq!(upload.mono_sprites.to_vec(), *first_bytes);
        assert_eq!(upload.mono_sprites.owned_len(), 0);
        assert_eq!(upload.resident_monochrome_sprite_spans[0].id, first_id);
        assert!(Arc::ptr_eq(upload.mono_sprites.shared_bytes().next().unwrap(), &first_bytes));
        cache.set_atlas_placement_generation(5);
        let relocated = encode(&mut upload, &mut cache);
        assert_eq!(relocated.mono_sprite_count, 16);
        assert_eq!(relocated.retained_chunk_hits, 0);
        let cached = &cache.layer_scene_encodings[&child.revision];
        assert_eq!(cached.atlas_placement_generation, 5);
        assert_ne!(cached.id, first_id);
        assert!(!Arc::ptr_eq(cached.mono_sprites.as_ref().unwrap(), &first_bytes));
    }

}
