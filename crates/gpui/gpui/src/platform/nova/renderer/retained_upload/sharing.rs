use super::*;

impl StaticUploadSignature {
    fn stream_mut(&mut self, stream: BufferStream) -> &mut StaticStreamToken {
        match stream {
            BufferStream::TextRaster => &mut self.text_raster,
            BufferStream::Quad => &mut self.quad,
            BufferStream::Shadow => &mut self.shadow,
            BufferStream::PathVertices => &mut self.path_rasterization_vertex,
            BufferStream::PathSprites => &mut self.path_sprite,
            BufferStream::MonoSprites => &mut self.mono_sprite,
            BufferStream::PolySprites => &mut self.poly_sprite,
            BufferStream::Underlines => &mut self.underline,
            BufferStream::BlurPasses => &mut self.backdrop_blur_pass,
            BufferStream::BlurRecords => &mut self.backdrop_blur,
        }
    }
}

fn invalid_token() -> StaticStreamToken {
    StaticStreamToken {
        content: BufferContentToken {
            byte_len: usize::MAX,
            byte_hash: u64::MAX,
        },
        animation_topology: BufferContentToken::default(),
    }
}

impl RetainedUpload {
    pub(in crate::platform::nova::renderer) fn update_shareability(
        &mut self,
        upload: &FrameUpload,
    ) {
        // The GPU frame encodes each CPU-patched primitive exactly once.
        // Mark its owning stream unshareable in the same linear walk instead
        // of scanning the entire animated stream ten times on every frame.
        self.current_shareable.fill(true);
        for primitive in &upload.animated_primitives {
            let stream = match primitive.kind {
                AnimatedPrimitiveKind::Quad => BufferStream::Quad,
                AnimatedPrimitiveKind::Shadow => BufferStream::Shadow,
                AnimatedPrimitiveKind::MonochromeSprite => BufferStream::MonoSprites,
                AnimatedPrimitiveKind::PolychromeSprite => BufferStream::PolySprites,
                AnimatedPrimitiveKind::BackdropBlur => BufferStream::BlurRecords,
            };
            self.current_shareable[stream.index()] = false;
        }
        // CPU/filter-driven blur pass parameters have their own source
        // stream. Never infer its shareability from BlurRecords alone.
        if upload.has_animated_backdrop_blurs() {
            self.current_shareable[BufferStream::BlurPasses.index()] = false;
        }
    }

    pub(in crate::platform::nova::renderer) fn stream_shareable(
        &self,
        stream: BufferStream,
    ) -> bool {
        let index = stream.index();
        self.current_shareable[index]
    }

    pub(in crate::platform::nova::renderer) fn stream_state(
        &self,
        slot: usize,
        stream: BufferStream,
    ) -> (bool, bool, bool) {
        let index = stream.index();
        let Some(mut current) = self.static_signature else {
            return (false, false, true);
        };
        let previous = self.uploaded_slots.get(slot).copied().flatten();
        let matches = previous
            .is_some_and(|mut previous| previous.stream_mut(stream) == current.stream_mut(stream));
        let reusable = matches
            && self.current_shareable[index]
            && self
                .uploaded_shareable
                .get(slot)
                .is_some_and(|streams| streams[index]);
        (reusable, previous.is_some(), !matches)
    }

    pub(in crate::platform::nova::renderer) fn invalidate_stream(
        &mut self,
        slot: usize,
        stream: BufferStream,
    ) {
        if let Some(Some(signature)) = self.uploaded_slots.get_mut(slot) {
            *signature.stream_mut(stream) = invalid_token();
        }
        match stream {
            BufferStream::Quad => {
                if let Some(layout) = self.uploaded_quad_layouts.get_mut(slot) {
                    *layout = None;
                }
            }
            BufferStream::MonoSprites => {
                if let Some(layout) = self.uploaded_monochrome_sprite_layouts.get_mut(slot) {
                    *layout = None;
                }
            }
            _ => {}
        }
    }

    pub(in crate::platform::nova::renderer) fn inherit_stream(
        &mut self,
        slot: usize,
        source: usize,
        stream: BufferStream,
    ) {
        let Some(mut signature) = self.static_signature else {
            return;
        };
        let mut previous = self.uploaded_slots[slot].unwrap_or_else(|| {
            let mut signature = StaticUploadSignature::default();
            signature.global = invalid_token();
            for stream in BufferStream::ALL {
                *signature.stream_mut(stream) = invalid_token();
            }
            signature
        });
        *previous.stream_mut(stream) = *signature.stream_mut(stream);
        self.uploaded_slots[slot] = Some(previous);
        let index = stream.index();
        self.uploaded_shareable[slot][index] = true;
        if stream == BufferStream::Quad {
            self.uploaded_quad_layouts[slot] = self.uploaded_quad_layouts[source].clone();
        } else if stream == BufferStream::MonoSprites {
            self.uploaded_monochrome_sprite_layouts[slot] =
                self.uploaded_monochrome_sprite_layouts[source].clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resident(upload: &FrameUpload) -> RetainedUpload {
        let mut retained = RetainedUpload::default();
        retained.replace(
            UploadKey {
                scene_revision: 1,
                atlas_placement_generation: 0,
                size: DrawableSize {
                    width: 16,
                    height: 16,
                },
                target_size: DrawableSize {
                    width: 16,
                    height: 16,
                },
                premultiplied_alpha: false,
                blur_quality: BackdropBlurQuality::Full,
            },
            FrameUploadSummary::default(),
            2,
            StaticUploadSignature::from_frame_upload(upload).0,
            RetainedChunkLayouts::from_upload_reusing(&RetainedChunkLayouts::default(), upload),
        );
        retained.update_shareability(upload);
        retained.mark_uploaded(0);
        retained
    }

    #[test]
    fn every_stream_preserves_cpu_patch_history_until_real_static_replacement() {
        let upload = FrameUpload::default();
        for stream in BufferStream::ALL {
            let mut retained = resident(&upload);
            retained.current_shareable[stream.index()] = false;
            retained.mark_uploaded(0);
            for candidate in BufferStream::ALL {
                assert_eq!(
                    retained.stream_state(0, candidate).0,
                    candidate != stream,
                    "only the patched stream must stop sharing"
                );
            }
            // Clearing the animation flag without changing base bytes must
            // not claim the slot contains a new immutable static version.
            retained.update_shareability(&upload);
            retained.mark_uploaded(0);
            assert!(!retained.stream_state(0, stream).0);
            retained.invalidate_stream(0, stream);
            retained.mark_uploaded(0);
            assert!(retained.stream_state(0, stream).0);
        }
    }

    #[test]
    fn unchanged_frame_restores_all_stream_shareability_only_when_valid() {
        let upload = FrameUpload::default();
        let mut retained = resident(&upload);
        assert!(
            BufferStream::ALL
                .into_iter()
                .all(|stream| retained.stream_shareable(stream))
        );

        let quad = BufferStream::Quad;
        retained.current_shareable[quad.index()] = false;
        retained.mark_uploaded(0);
        assert!(!retained.stream_state(0, quad).0);
        retained.update_shareability(&upload);
        retained.mark_uploaded(0);
        assert!(
            !retained.stream_state(0, quad).0,
            "matching CPU-patched bytes must not be shared"
        );
        retained.invalidate_stream(0, quad);
        retained.mark_uploaded(0);
        assert!(
            retained.stream_state(0, quad).0,
            "a fresh static replacement restores sharing"
        );
        for stream in BufferStream::ALL {
            assert!(retained.stream_shareable(stream));
        }
    }

    #[test]
    fn slot_signature_mismatch_changes_only_its_stream_provenance() {
        let upload = FrameUpload::default();
        let mut retained = resident(&upload);
        let changed = BufferStream::PolySprites;
        let untouched = BufferStream::Quad;
        retained.current_shareable[changed.index()] = false;
        retained.mark_uploaded(0);
        retained.update_shareability(&upload);
        retained.invalidate_stream(0, changed);
        assert!(retained.stream_state(0, changed).2);
        retained.mark_uploaded(0);
        assert!(retained.stream_state(0, changed).0);
        assert!(retained.stream_state(0, untouched).0);
    }

    #[test]
    fn inheriting_static_streams_skips_upload_but_keeps_globals_slot_local() {
        let upload = FrameUpload::default();
        let mut retained = resident(&upload);
        for stream in BufferStream::ALL {
            assert!(retained.stream_state(0, stream).0);
            retained.inherit_stream(1, 0, stream);
        }
        let dirty = retained.static_upload_mask(1);
        assert!(dirty.global);
        assert_eq!(dirty.count(), 1);
        assert!(matches!(
            retained.quad_upload_plan(1, 0),
            ChunkUploadPlan::None
        ));
    }

    #[test]
    fn new_quad_version_requires_full_upload_and_does_not_poison_other_streams() {
        let upload = FrameUpload::default();
        let mut retained = resident(&upload);
        retained.inherit_stream(1, 0, BufferStream::Quad);
        retained.invalidate_stream(1, BufferStream::Quad);
        assert!(retained.static_upload_mask(1).quad);
        assert!(!retained.static_upload_mask(0).quad);
        assert!(matches!(
            retained.quad_upload_plan(1, PACKED_QUAD_BYTES),
            ChunkUploadPlan::Full
        ));
    }

    #[test]
    fn cpu_patch_history_is_not_shareable_until_static_contents_are_replaced() {
        let mut retained = resident(&FrameUpload::default());
        let index = BufferStream::BlurPasses.index();
        retained.current_shareable[index] = false;
        retained.mark_uploaded(0);
        assert!(!retained.stream_state(0, BufferStream::BlurPasses).0);
        retained.current_shareable[index] = true;
        retained.mark_uploaded(0);
        assert!(
            !retained.stream_state(0, BufferStream::BlurPasses).0,
            "no patch this frame does not restore base bytes"
        );
        retained.invalidate_stream(0, BufferStream::BlurPasses);
        retained.mark_uploaded(0);
        assert!(retained.stream_state(0, BufferStream::BlurPasses).0);
    }

    #[test]
    fn dense_animation_slot_changes_invalidate_the_animated_gap() {
        fn encoded(animate_underline: bool, child: &Arc<crate::Scene>, chunk_cache: &mut RetainedChunkCache) -> FrameUpload {
            let bounds = crate::bounds(
                crate::point(crate::px(0.0), crate::px(0.0)),
                crate::size(crate::px(16.0), crate::px(16.0)),
            )
            .scale(1.0);
            let mask = crate::ContentMask {
                bounds,
                corner_bounds: bounds,
                ..Default::default()
            };
            let mut scene = crate::scene::Painter::default();
            scene.insert_primitive(crate::PaintBlur {
                order: 0, animation_id: None, layer_id: None, bounds,
                content_mask: mask, radius: crate::ScaledPixels(0.), opacity: 1.,
                content: Arc::clone(child),
            });
            scene.insert_primitive(Quad {
                bounds,
                content_mask: mask,
                background: crate::white().into(),
                animation_id: Some(crate::SceneAnimationId(2)),
                ..Default::default()
            });
            scene.insert_primitive(Underline {
                order: 0,
                pad: 0,
                animation_id: animate_underline.then_some(crate::SceneAnimationId(1)),
                bounds,
                content_mask: mask,
                color: crate::white().into(),
                thickness: crate::ScaledPixels(1.0),
                wavy: 0,
            });
            scene.finish();
            let mut upload = FrameUpload::default();
            let mut summary = upload.encode(
                chunk_cache,
                &scene,
                &crate::window::retained::RetainedPaint::default(),
                &[],
                DrawableSize {
                    width: 16,
                    height: 16,
                },
                DrawableSize {
                    width: 16,
                    height: 16,
                },
                &RenderingParameters::system(),
                false,
                BackdropBlurQuality::Full,
            );
            upload.register_element_blur_animations(&scene, &mut summary);
            let mut sharing = RetainedUpload::default();
            sharing.update_shareability(&upload);
            assert!(
                !sharing.stream_shareable(BufferStream::Quad),
                "CPU-patched records cannot share a stream"
            );
            upload.promote_gpu_indexed_animations();
            sharing.update_shareability(&upload);
            assert!(
                sharing.stream_shareable(BufferStream::Quad),
                "GPU-indexed records remain immutable"
            );
            upload
        }
        let bounds = crate::bounds(
            crate::point(crate::px(0.), crate::px(0.)),
            crate::size(crate::px(16.), crate::px(16.)),
        ).scale(1.);
        let mut child = crate::scene::Painter::default();
        for _ in 0..32 {
            child.insert_primitive(Quad {
                bounds, content_mask: crate::ContentMask::new(bounds),
                background: crate::white().into(), ..Default::default()
            });
        }
        child.finish();
        let child = Arc::new(child.into_scene());
        let mut cache = RetainedChunkCache::default();
        let before = encoded(true, &child, &mut cache);
        let after = encoded(false, &child, &mut cache);
        assert_eq!(before.resident_quad_spans.len(), 1);
        assert_eq!(after.resident_quad_spans.len(), 1);
        assert_eq!(before.resident_quad_spans[0], after.resident_quad_spans[0]);
        let gap = 32 * PACKED_QUAD_BYTES;
        assert_eq!(
            u32::from_ne_bytes(before.quads.slice(gap..gap + 4).try_into().unwrap()),
            2
        );
        assert_eq!(
            u32::from_ne_bytes(after.quads.slice(gap..gap + 4).try_into().unwrap()),
            1
        );
        let mut retained = resident(&before);
        retained.static_signature = Some(StaticUploadSignature::from_frame_upload(&after).0);
        retained.current_chunk_layouts =
            RetainedChunkLayouts::from_upload_reusing(&RetainedChunkLayouts::default(), &after);
        retained.update_shareability(&after);
        assert!(
            !retained.stream_state(0, BufferStream::Quad).0,
            "different GPU slots must not alias"
        );
        assert!(retained.static_upload_mask(0).quad);
        assert_eq!(
            retained.quad_upload_plan(0, after.quads.len()),
            ChunkUploadPlan::Ranges(smallvec::smallvec![gap..after.quads.len()]),
            "only the animated gap needs uploading into an owned resident buffer"
        );
        retained.invalidate_stream(0, BufferStream::Quad);
        assert_eq!(
            retained.quad_upload_plan(0, after.quads.len()),
            ChunkUploadPlan::Full,
            "a new COW version must initialize static gaps too"
        );
    }
}
