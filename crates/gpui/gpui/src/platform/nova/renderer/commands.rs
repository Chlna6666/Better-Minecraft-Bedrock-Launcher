use super::super::blur_damage::{bounds_to_scissor, intersect_scissor_rects};
use super::*;

mod backdrop;
use backdrop::{blur_refresh_configs, config_damage};

pub(super) struct PreparedBackdropBlurGroup {
    /// Scene segment that advances the shared backdrop source from the previous blur barrier to this
    /// group's exact source state. The previous blur batch itself is included in the next segment,
    /// so its filtered result is composited once into the accumulated scene color.
    pub(super) source_steps: Vec<RenderCommand>,
    /// Exact source-capture footprint; empty source geometry still needs
    /// transparent pixels inside the filter sampling halo.
    pub(super) source_clear_region: Option<ScissorRect>,
    pub(super) filter_passes: Vec<BackdropBlurRenderPass>,
    /// Partial refreshes preserve pixels outside every filter-pass scissor. Full invalidations
    /// clear the retained targets before recomputing them.
    pub(super) preserve_filtered_pixels: bool,
}

pub(super) struct PreparedColorLayer {
    pub(super) index: u32,
    pub(super) source_texture_view: TextureViewId,
    pub(super) source_groups: Vec<PreparedBackdropBlurGroup>,
    pub(super) filter_passes: Vec<BackdropBlurRenderPass>,
    /// Gaussian element filters retain ping/final targets across partial refreshes. Zero-filter
    /// compositor layers render source pixels directly into the final retained target and submit
    /// no filter passes at all.
    pub(super) preserve_filtered_pixels: bool,
    /// First source pass loads previously completed root color instead of clearing it.
    pub(super) preserve_retained_source: bool,
}

/// A renderer extension prepares its GPU commands on every presentation tick;
/// it must never reuse the previous frame's flattened native descriptors.
fn command_cache_revision(scene_revision: u64, has_renderer_extensions: bool) -> u64 {
    if has_renderer_extensions {
        0
    } else {
        scene_revision
    }
}

/// Retain each extension's vector allocation while dropping all previous-frame
/// commands, even when the next prepare exits early due to empty visibility.
fn reset_extension_steps<T>(steps: &mut Vec<Vec<T>>, extension_count: usize) {
    steps.resize_with(extension_count, Vec::new);
    steps.truncate(extension_count);
    for extension_steps in steps {
        extension_steps.clear();
    }
}

impl NovaRenderer {
    pub(super) fn prepare_commands(&mut self, scene_revision: u64) {
        let blend_pipelines = self.current_blend_pipelines();
        let frame_resource_index = self.current_frame_resource_index;
        let cache_key = CommandCacheKey {
            // Extensions supply fresh RenderStepDescriptors (and may replace GPU
            // resources) for *every* presentation frame, without re-encoding
            // the producer Scene. Never reuse an old descriptor list for them.
            // The zero-revision lane already builds into uncached scratch.
            scene_revision: command_cache_revision(
                scene_revision,
                !self.frame_upload.renderer_extensions.is_empty(),
            ),
            // Scene revision alone does not identify this compiled batch topology:
            // atlas placement, blur quality and retained-root admission can
            // rebuild the FrameUpload without changing the producer Scene.
            // Pure animation sampling does not advance this encode generation.
            encode_generation: self.frame_upload.encode_generation,
            size: self.active_size,
            frame_resource_index,
            atlas_texture_generation: self.synced_atlas_texture_generation,
            atlas_texture_count: self.gpu_atlas_textures.len(),
            premultiplied_alpha: self.surface_alpha.outputs_premultiplied_alpha(),
        };
        let gpu_atlas_textures = &self.gpu_atlas_textures;
        let backdrop_blur_targets = self.filters.targets.as_ref();
        self.command_scratch
            .prepare_steps(cache_key, self.frame_resources.len(), |steps| {
                encode_draw_commands_into(
                    &self.frame_upload,
                    &self.pipelines,
                    blend_pipelines,
                    self.quad_bind_group,
                    self.shadow_bind_group,
                    self.path_bind_group,
                    |texture_id| {
                        sprite_bind_group(gpu_atlas_textures, texture_id, frame_resource_index)
                    },
                    self.underline_bind_group,
                    |config| {
                        root_color::composite_bind_group(
                            &self.root_color,
                            self.frame_upload.root_color.map(|root| root.index),
                            backdrop_blur_targets,
                            config,
                            frame_resource_index,
                        )
                    },
                    DrawMode::Present,
                    steps,
                );
            });
    }

    pub(super) fn prepare_renderer_extensions(&mut self, frame_time: Instant) -> Result<()> {
        // Do not take a native backend lock on an ordinary static frame.
        if self.frame_upload.renderer_extensions.is_empty() && self.renderer_registry.is_empty() {
            self.renderer_registry.begin_frame();
            self.frame_upload.renderer_extension_steps.clear();
            return Ok(());
        }
        let inputs = std::mem::take(&mut self.frame_upload.renderer_extensions);
        let mut steps = std::mem::take(&mut self.frame_upload.renderer_extension_steps);
        let backend = Arc::clone(&self.backend);
        let result = lock_backend(&backend).with_extension_device(|device| {
            self.prepare_renderer_extensions_on(&inputs, &mut steps, frame_time, device)
        });
        self.frame_upload.renderer_extensions = inputs;
        self.frame_upload.renderer_extension_steps = steps;
        result
    }

    /// One registry, preparation ABI and auxiliary fence registration for
    /// ordinary packed frames and direct mixed scroll roots. The caller
    /// supplies the already-owned device, avoiding recursive backend locks.
    pub(super) fn prepare_renderer_extensions_on(
        &mut self,
        inputs: &[crate::PaintRendererExtension],
        steps: &mut Vec<Vec<RenderCommand>>,
        frame_time: Instant,
        device: &mut dyn crate::ExtensionDevice,
    ) -> Result<()> {
        self.renderer_registry.begin_frame();
        reset_extension_steps(steps, inputs.len());
        let viewport = Extent2d::new(self.active_size.width, self.active_size.height)?;
        let mut active_types = SmallVec::<[std::any::TypeId; 4]>::new();
        for extension in inputs {
            let type_id = extension.extension.renderer_type();
            if !active_types.contains(&type_id) {
                active_types.push(type_id);
            }
        }
        if self.pending_submissions.is_empty() && self.auxiliary_submissions.is_empty()
            && self.renderer_registry.has_inactive(&active_types)
        {
            self.renderer_registry.retain(&active_types, device);
        }
        for (extension, steps) in inputs.iter().zip(steps) {
            let Some(bounds_scissor) = bounds_to_scissor(extension.bounds, self.active_size) else { continue; };
            let Some(mask_scissor) = bounds_to_scissor(extension.content_mask.bounds, self.active_size) else { continue; };
            let scissor = intersect_scissor_rects(bounds_scissor, mask_scissor);
            if scissor.is_empty() { continue; }
            let context = crate::RendererExtensionContext::new(
                self.backend_info.kind()?, self.render_pass, self.surface_config.format,
                viewport, extension.bounds, extension.content_mask, scissor, frame_time,
            );
            let auxiliary = &mut self.auxiliary_submissions;
            self.renderer_registry.prepare(extension.extension.as_ref(), device, context, steps, |id| {
                // Register accepted native work even when preparation fails.
                if !auxiliary.contains(&id) { auxiliary.push(id); }
            })?;
            apply_scissor_to_steps(steps, scissor);
        }
        Ok(())
    }

    pub(super) fn destroy_renderer_extensions(&mut self) {
        if self.renderer_registry.is_empty() {
            return;
        }
        let registry = &mut self.renderer_registry;
        let result = lock_backend(&self.backend).with_extension_device(|device| {
            registry.destroy(device);
            Ok(())
        });
        if let Err(error) = result {
            log::debug!("failed to access nova-gfx device to destroy extensions: {error}");
            self.renderer_registry = extensions::RendererRegistry::default();
        }
    }

    /// Builds the root backdrop compositor plan while preserving clean filtered targets.
    ///
    /// GPUI owns backdrop caching automatically. A normal partial frame only refreshes blur
    /// configs whose Gaussian sampling footprint intersects this frame's damage. For a dirty
    /// full-window filter, source capture and both separable passes are further clipped to the
    /// convolution footprint affected by the damage, while pixels outside that footprint remain in
    /// the retained ping/final targets. Non-spatial invalidations still rebuild every target.
    pub(super) fn prepare_backdrop_blur_groups(
        &self,
        enabled: bool,
    ) -> Vec<PreparedBackdropBlurGroup> {
        if !enabled {
            return Vec::new();
        }
        let Some(targets) = self.filters.targets.as_ref() else {
            return Vec::new();
        };
        let blend_pipelines = self.current_blend_pipelines();
        let frame_resource_index = self.current_frame_resource_index;
        let gpu_atlas_textures = &self.gpu_atlas_textures;

        let blur_groups: Vec<_> =
            direct_backdrop_barriers(&self.frame_upload, 0, self.frame_upload.batches.len())
                .into_iter()
                .filter_map(|batch_index| {
                    let UploadedBatch::BackdropBlurs { first, count } =
                        self.frame_upload.batches[batch_index]
                    else {
                        return None;
                    };
                    let configs = self.frame_upload.blur_configs_in_range(first, count);
                    (!configs.is_empty()).then_some((batch_index, configs))
                })
                .collect();
        if blur_groups.is_empty() {
            return Vec::new();
        }

        let force_full = self.command_scratch.force_full_backdrop_blur_refresh;
        let group_damage: Vec<_> = blur_groups
            .iter()
            .map(|(_, configs)| config_damage(&self.command_scratch.backdrop_blur_damage, configs))
            .collect();
        let dirty_configs: Vec<Vec<BackdropBlurConfig>> = blur_groups
            .iter()
            .zip(&group_damage)
            .map(|((_, configs), (group_full_refresh, damage))| {
                blur_refresh_configs(
                    configs,
                    self.active_size,
                    damage,
                    force_full || *group_full_refresh,
                )
            })
            .collect();

        let Some(last_dirty_group) = dirty_configs
            .iter()
            .rposition(|configs| !configs.is_empty())
        else {
            // A coarse scene invalidation can still arrive for an animation above or far away from
            // every root filter. Keep all cached Gaussian results and submit no offscreen work.
            return Vec::new();
        };

        // The scene-color source is scratch, not retained. Reconstruct only the dependency halo
        // required by the dirty Gaussian outputs. Every sequential source segment uses the same
        // union so later dirty barriers can safely composite earlier cached filters in draw order.
        let source_scissor = dirty_configs[..=last_dirty_group]
            .iter()
            .zip(&group_damage[..=last_dirty_group])
            .flat_map(|(configs, damage)| {
                configs.iter().copied().map(move |config| (config, damage))
            })
            .filter_map(|(config, (group_full_refresh, damage))| {
                blur_source_scissor_for_refresh(
                    config,
                    self.active_size,
                    damage,
                    force_full || *group_full_refresh,
                    Some(targets),
                )
            })
            .reduce(union_scissor_rects);

        let mut groups = Vec::with_capacity(last_dirty_group.saturating_add(1));
        let mut batch_start = 0usize;
        for (group_index, (batch_end, _configs)) in blur_groups
            .into_iter()
            .enumerate()
            .take(last_dirty_group.saturating_add(1))
        {
            let mut source_steps = Vec::new();
            encode_clipped_draw_commands(
                &self.frame_upload,
                &self.pipelines,
                blend_pipelines,
                self.quad_bind_group,
                self.shadow_bind_group,
                self.path_bind_group,
                |texture_id| {
                    sprite_bind_group(gpu_atlas_textures, texture_id, frame_resource_index)
                },
                self.underline_bind_group,
                |config| {
                    root_color::composite_bind_group(
                        &self.root_color,
                        self.frame_upload.root_color.map(|root| root.index),
                        Some(targets),
                        config,
                        frame_resource_index,
                    )
                },
                DrawMode::BackdropSegment {
                    batch_start,
                    batch_end,
                },
                source_scissor,
                &mut source_steps,
            );
            if let Some(scissor) = source_scissor {
                apply_scissor_to_steps(&mut source_steps, scissor);
            }

            let configs = &dirty_configs[group_index];
            let (group_full_refresh, damage) = &group_damage[group_index];
            let group_force_full = force_full || *group_full_refresh;
            let mut filter_passes = Vec::new();
            if !configs.is_empty() {
                encode_blur_config_passes(
                    &self.pipelines,
                    targets,
                    frame_resource_index,
                    configs,
                    &mut filter_passes,
                );
                apply_filter_refresh_scissors(
                    self.active_size,
                    damage,
                    group_force_full,
                    targets,
                    &mut filter_passes,
                );
            }

            groups.push(PreparedBackdropBlurGroup {
                source_steps,
                source_clear_region: source_scissor,
                filter_passes,
                preserve_filtered_pixels: !group_force_full,
            });
            // Include this group's backdrop batch in the next segment. If this group was clean, the
            // draw samples its retained filtered texture rather than recomputing the Gaussian pass.
            batch_start = batch_end;
        }
        // Cached filter outputs leave gaps with no GPU filtering work.
        // Adjacent source segments always target the same color attachment
        // and can be submitted as one render pass when there is no filter
        // pass between them. Preserve painter order and depth contents.
        coalesce_source_groups(&mut groups);
        groups
    }

    /// Builds isolated element-filter work. Gaussian layers reconstruct their source scratch and
    /// refresh retained ping/final targets. A zero-radius compositor layer instead renders the
    /// complete dirty subtree directly into its retained final target, so it has no H/V passes and
    /// no texture-copy stage. Composite-only animation is skipped above this path entirely.
    pub(super) fn prepare_color_layers(
        &self,
        dirty_indices: &[u32],
        root_force_full: bool,
    ) -> Vec<PreparedColorLayer> {
        if dirty_indices.is_empty() {
            return Vec::new();
        }
        let targets = self.filters.targets.as_ref();
        let blend_pipelines = self.current_blend_pipelines();
        let frame_resource_index = self.current_frame_resource_index;
        let gpu_atlas_textures = &self.gpu_atlas_textures;
        let filter_force_full = self.command_scratch.force_full_backdrop_blur_refresh;
        let window_damage = &self.command_scratch.backdrop_blur_damage_region;
        let composite_only = if filter_force_full {
            FxHashSet::default()
        } else {
            self.frame_upload.composite_only_element_blur_indices()
        };
        let mut layers = Vec::new();

        let root_range = self
            .frame_upload
            .root_color
            .map(RootColorPass::content_range);
        for range in self
            .frame_upload
            .blur_content_ranges()
            .iter()
            .chain(root_range.as_ref())
        {
            // The input-dependency check already selected exactly which filter
            // outputs need rebuilding. Skip clean layers BEFORE creating their
            // source draw steps, bind-group bindings and Gaussian pass lists.
            // This matters with nested filters and high-Hz animation frames.
            if !dirty_indices.contains(&range.index) {
                continue;
            }
            let is_retained_root =
                self.frame_upload.root_color.map(|root| root.index) == Some(range.index);
            // Filter quality/residency has no authority over a Root-only source.
            // With real Filters, rebuilding their output still requires Root recomposition.
            let force_full = if is_retained_root {
                root_force_full
                    || (filter_force_full && !self.frame_upload.backdrop_blur_configs().is_empty())
            } else {
                filter_force_full
            };
            // A retained child scene whose only changing state is the promoted final composite has
            // identical source pixels and Gaussian output. Keep the cached target and submit no
            // offscreen work. Non-spatial cache/atlas/quality invalidation sets `force_full`, which
            // deliberately disables this fast path.
            if composite_only.contains(&range.index) {
                continue;
            }
            let Some(config) = self.frame_upload.blur_config_at(range.index) else {
                continue;
            };

            let direct_composite_target = if is_retained_root {
                self.root_color.source_target(frame_resource_index)
            } else {
                targets.and_then(|targets| {
                    targets.direct_composite_target(config, frame_resource_index)
                })
            };
            let direct_composite = direct_composite_target.is_some();
            // Root color and resident identity compositors can preserve source pixels.
            // Filters and changed source geometry keep the full-layer refresh path.
            let local_source_damage = if direct_composite
                && !is_retained_root
                && !force_full
                && self.frame_upload.root_color.is_some()
            {
                self.frame_upload
                    .element_blur_source(range.index)
                    .and_then(|source| {
                        self.filters.local_source_damage(
                            range.index,
                            source,
                            &self.frame_upload.sampled_animation_values,
                        )
                    })
            } else {
                None
            };
            let damage = local_source_damage.as_ref().unwrap_or(window_damage);
            // A changed isolated subtree is independently dirty even when the
            // window DirtyRegion is empty or covers a different element.
            // Its source must be captured rather than clipping to unrelated pixels.
            // A newly encoded static background is not a partial animation
            // update. When its packed source fingerprint changes, recapture
            // the whole retained target even if window damage is a tiny rect
            // or empty (the old texture version belongs to different bytes).
            let auto_static_rebuild = matches!(
                self.frame_upload.element_blur_source(range.index),
                Some(FilterSource::AutoStatic { .. })
            );
            // A layer whose resident source snapshot no longer matches the current
            // source must be rebuilt as a whole. Refreshing only this frame's damage
            // footprint would keep the previous page's pixels in the retained target,
            // where translucent surfaces expose them as ghosting after a route change.
            let source_changed = !is_retained_root
                && self
                    .frame_upload
                    .element_blur_source(range.index)
                    .is_some_and(|source| {
                        !self.filters.source_unchanged(
                            range.index,
                            source,
                            &self.frame_upload.sampled_animation_values,
                        )
                    });
            // A remapped or newly allocated capture has no proven GPU
            // contents. Never use a tiny window damage rect to initialize
            // only a fraction of an uninitialized offscreen texture.
            let capture_uninitialized =
                !is_retained_root && self.filters.layer_content_version(range.index).is_none();
            let layer_force_full = requires_full_isolated_layer_refresh(
                is_retained_root,
                force_full
                    || auto_static_rebuild
                    || (source_changed && local_source_damage.is_none())
                    || capture_uninitialized
                    || (is_retained_root && self.root_color.content_version().is_none()),
                config,
                self.active_size,
                damage,
            );
            if source_changed && layer_force_full {
                log::trace!(
                    target: "gpui::diagnostics",
                    "GPUI element layer full refresh: index={} reason=source_changed",
                    range.index,
                );
            }
            let barriers = self.color_barrier_refreshes(*range, damage, layer_force_full);
            // Chromium-style paint invalidation: keep spatially disconnected
            // damage disconnected all the way to the retained GPU color target.
            // Combining a left-hand label and a right-hand cursor into one
            // bounding scissor can turn two tiny changes into a full-window
            // redraw. Multiple rects need separate Load/clear/repaint passes.
            //
            // A normal element filter or a root with nested painter barriers
            // still follows the established one-pass path; its captured source
            // is not a single independently preserved scene-color layer.
            let can_split_source = can_split_retained_source_damage(
                is_retained_root,
                local_source_damage.is_some(),
                force_full || layer_force_full,
                dirty_indices.iter().any(|index| *index != range.index),
                barriers
                    .iter()
                    .all(|barrier| barrier.configs_known && barrier.configs.is_empty()),
                damage,
            );
            // Unchanged nested element filters are safe: their retained GPU
            // outputs are sampled by the root just like cached images, with
            // no Gaussian pass or source recapture for either dirty patch.
            let damage_patches = retained_source_damage_patches(damage, can_split_source);
            for damage in &damage_patches {
                let preserve_source = (is_retained_root || local_source_damage.is_some())
                    && !layer_force_full
                    && !damage.is_full();
                let outer_source_scissor =
                    if direct_composite && !preserve_source && !is_retained_root {
                        blur_full_source_scissor(config, self.active_size)
                    } else {
                        blur_source_scissor_for_refresh(
                            config,
                            self.active_size,
                            damage,
                            layer_force_full,
                            targets,
                        )
                    };
                let Some(outer_source_scissor) = outer_source_scissor else {
                    // The caller can conservatively select a layer whose effect bounds intersect a
                    // coarse dirty region. If the actual dependency footprint itself is clean, the
                    // retained result is already valid and no offscreen work is needed.
                    continue;
                };

                let (source_texture_view, source_bind_group) =
                    if let Some(ref target) = direct_composite_target {
                        (target.texture_view, target.source_bind_group)
                    } else {
                        let Some(targets) = targets else { continue };
                        let Some(source_texture_view) =
                            targets.isolated_source_texture_view(range.index)
                        else {
                            continue;
                        };
                        let Some(source_bind_group) =
                            targets.isolated_source_bind_group(range.index, frame_resource_index)
                        else {
                            continue;
                        };
                        (source_texture_view, source_bind_group)
                    };

                // Every segment contributes to one accumulated scene-color source. For a normal
                // element filter this is isolated scratch storage; for a zero-filter compositor it is
                // the retained final target itself. Zero-filter refreshes use the full tight layer
                // scissor, while nested dirty filters can expand the source halo further if required.
                let source_scissor = barriers
                    .iter()
                    .flat_map(|barrier| {
                        barrier.configs.iter().map(move |config| (barrier, *config))
                    })
                    .filter_map(|(barrier, nested_config)| {
                        blur_source_scissor_for_refresh(
                            nested_config,
                            self.active_size,
                            &barrier.damage,
                            barrier.force_full,
                            targets,
                        )
                    })
                    .fold(outer_source_scissor, union_scissor_rects);

                let mut source_groups = Vec::with_capacity(barriers.len().saturating_add(1));
                let mut segment_start = range.content_start;
                for barrier in barriers.iter().filter(|barrier| barrier.configs_known) {
                    source_groups.push(self.prepare_element_blur_group(
                        segment_start,
                        barrier.batch_index,
                        &barrier.configs,
                        source_bind_group,
                        targets.expect("backdrop barriers require allocated Filter targets"),
                        source_scissor,
                        &barrier.damage,
                        barrier.force_full,
                    ));
                    segment_start = barrier.batch_index;
                }

                let mut final_source_steps = Vec::new();
                encode_clipped_draw_commands(
                    &self.frame_upload,
                    &self.pipelines,
                    blend_pipelines,
                    self.quad_bind_group,
                    self.shadow_bind_group,
                    self.path_bind_group,
                    |texture_id| {
                        sprite_bind_group(gpu_atlas_textures, texture_id, frame_resource_index)
                    },
                    self.underline_bind_group,
                    |blur_config| {
                        root_color::composite_bind_group(
                            &self.root_color,
                            self.frame_upload.root_color.map(|root| root.index),
                            targets,
                            blur_config,
                            frame_resource_index,
                        )
                    },
                    DrawMode::BlurContent {
                        batch_start: segment_start,
                        batch_end: range.content_end,
                    },
                    Some(source_scissor),
                    &mut final_source_steps,
                );
                apply_scissor_to_steps(&mut final_source_steps, source_scissor);

                let mut filter_passes = Vec::new();
                if !direct_composite {
                    encode_blur_source_passes(
                        &self.pipelines,
                        targets.expect("isolated source lookup proved Filter target allocation"),
                        frame_resource_index,
                        std::slice::from_ref(&config),
                        source_bind_group,
                        &mut filter_passes,
                    );
                    apply_filter_refresh_scissors(
                        self.active_size,
                        damage,
                        layer_force_full,
                        targets.expect("isolated filter has targets"),
                        &mut filter_passes,
                    );
                }
                source_groups.push(PreparedBackdropBlurGroup {
                    source_steps: final_source_steps,
                    source_clear_region: Some(source_scissor),
                    filter_passes: Vec::new(),
                    preserve_filtered_pixels: !layer_force_full,
                });
                if preserve_source {
                    if let Some(clear_index) =
                        self.frame_upload.root_color.map(|root| root.clear_quad)
                    {
                        // Replace (not alpha blend) with transparent black before
                        // replaying ALL intersecting primitives in painter order.
                        // This prevents transparent shadows from accumulating.
                        source_groups[0].source_steps.insert(
                            0,
                            RenderCommand::Draw(DrawCommand {
                                pipeline: self.pipelines.retained_clear,
                                bind_groups: bind_group_list([self.quad_bind_group]),
                                vertex_count: 4,
                                first_vertex: 0,
                                instance_count: 1,
                                first_instance: clear_index,
                                scissor: Some(source_scissor),
                            }),
                        );
                    }
                }
                // Multiple nested backdrop barriers may all sample already
                // retained Gaussian results. Splitting each barrier into a
                // separate Load/Store render pass is unnecessary (and particularly
                // expensive on Vulkan). Merge contiguous source-only segments
                // without crossing a real filter execution barrier.
                coalesce_source_groups(&mut source_groups);
                layers.push(PreparedColorLayer {
                    index: range.index,
                    source_texture_view,
                    source_groups,
                    filter_passes,
                    preserve_filtered_pixels: !layer_force_full,
                    preserve_retained_source: preserve_source,
                });
            } // independent GPU dirty rectangles for this retained color layer
        }
        layers
    }

    fn prepare_element_blur_group(
        &self,
        batch_start: usize,
        batch_end: usize,
        configs: &[BackdropBlurConfig],
        source_bind_group: BindGroupId,
        targets: &BackdropBlurTargets,
        source_scissor: ScissorRect,
        dirty_region: &DirtyRegion,
        force_full: bool,
    ) -> PreparedBackdropBlurGroup {
        let blend_pipelines = self.current_blend_pipelines();
        let frame_resource_index = self.current_frame_resource_index;
        let gpu_atlas_textures = &self.gpu_atlas_textures;
        let mut source_steps = Vec::new();
        encode_clipped_draw_commands(
            &self.frame_upload,
            &self.pipelines,
            blend_pipelines,
            self.quad_bind_group,
            self.shadow_bind_group,
            self.path_bind_group,
            |texture_id| sprite_bind_group(gpu_atlas_textures, texture_id, frame_resource_index),
            self.underline_bind_group,
            |blur_config| {
                root_color::composite_bind_group(
                    &self.root_color,
                    self.frame_upload.root_color.map(|root| root.index),
                    Some(targets),
                    blur_config,
                    frame_resource_index,
                )
            },
            DrawMode::BlurContent {
                batch_start,
                batch_end,
            },
            Some(source_scissor),
            &mut source_steps,
        );
        apply_scissor_to_steps(&mut source_steps, source_scissor);

        let mut filter_passes = Vec::new();
        if !configs.is_empty() {
            encode_blur_source_passes(
                &self.pipelines,
                targets,
                frame_resource_index,
                configs,
                source_bind_group,
                &mut filter_passes,
            );
            apply_filter_refresh_scissors(
                self.active_size,
                dirty_region,
                force_full,
                targets,
                &mut filter_passes,
            );
        }
        PreparedBackdropBlurGroup {
            source_steps,
            source_clear_region: Some(source_scissor),
            filter_passes,
            preserve_filtered_pixels: !force_full,
        }
    }

    pub(super) fn has_compositor_descriptors(&self) -> bool {
        !self.frame_upload.backdrop_blurs.is_empty()
    }

    fn current_blend_pipelines(&self) -> BlendPipelines {
        if self.surface_alpha.outputs_premultiplied_alpha() {
            self.pipelines.transparent
        } else {
            self.pipelines.opaque
        }
    }

    pub(super) fn prepare_path_mask_draw_steps(&mut self, scene_revision: u64) {
        let cache_key = PathMaskCacheKey {
            scene_revision,
            encode_generation: self.frame_upload.encode_generation,
            path_rasterization_bind_group: self.path_rasterization_bind_group,
        };
        self.command_scratch.prepare_path_steps(
            cache_key,
            self.current_frame_resource_index,
            self.frame_resources.len(),
            |steps| {
                encode_path_commands(
                    &self.frame_upload,
                    &self.pipelines,
                    self.path_rasterization_bind_group,
                    steps,
                );
            },
        );
    }

    pub(super) fn invalidate_command_cache(&mut self) {
        self.command_scratch.invalidate_draw_steps();
    }
}

fn sprite_bind_group(
    gpu_atlas_textures: &FxHashMap<AtlasTextureId, NovaGpuAtlasTexture>,
    texture_id: AtlasTextureId,
    frame_resource_index: usize,
) -> Option<BindGroupId> {
    gpu_atlas_textures.get(&texture_id).and_then(|texture| {
        let bind_groups = match texture_id.kind {
            AtlasTextureKind::Monochrome | AtlasTextureKind::Subpixel => &texture.mono_bind_groups,
            AtlasTextureKind::Bgra | AtlasTextureKind::Rgba => &texture.poly_bind_groups,
        };
        bind_groups.get(frame_resource_index).copied()
    })
}

/// Fuse source-only segments between real filter executions. The source
/// texture, render pass and depth attachment are identical for all groups of
/// one layer. No Gaussian output is read or written at an empty boundary, so
/// preserving draw order is sufficient. The final group's filter passes stay
/// AFTER all accumulated source steps.
fn coalesce_source_groups(groups: &mut Vec<PreparedBackdropBlurGroup>) {
    if groups.len() < 2 {
        if let Some(group) = groups.first_mut() {
            coalesce_adjacent_instanced_draws(&mut group.source_steps);
        }
        return;
    }
    let original = std::mem::take(groups);
    groups.reserve(original.len());
    for mut next in original {
        if let Some(last) = groups.last_mut()
            && last.filter_passes.is_empty()
        {
            last.source_steps.append(&mut next.source_steps);
            last.filter_passes.append(&mut next.filter_passes);
            last.preserve_filtered_pixels = next.preserve_filtered_pixels;
        } else {
            groups.push(next);
        }
    }
    for group in groups {
        coalesce_adjacent_instanced_draws(&mut group.source_steps);
    }
}

/// Collapse consecutive instance draws with the same pipeline, resources
/// and scissor into a single GPU command without changing painter order.
/// The GPU instance index still refers to the same contiguous packed record.
fn coalesce_adjacent_instanced_draws(steps: &mut Vec<RenderCommand>) {
    let mut written = 0usize;
    for read in 0..steps.len() {
        if written != 0 {
            let (prefix, suffix) = steps.split_at_mut(read);
            if let (RenderCommand::Draw(previous), RenderCommand::Draw(next)) =
                (&mut prefix[written - 1], &suffix[0])
            {
                if previous.pipeline == next.pipeline
                    && previous.bind_groups == next.bind_groups
                    && previous.scissor == next.scissor
                    && previous.vertex_count == next.vertex_count
                    && previous.first_vertex == next.first_vertex
                    && previous.first_instance.checked_add(previous.instance_count)
                        == Some(next.first_instance)
                    && let Some(merged_count) =
                        previous.instance_count.checked_add(next.instance_count)
                {
                    previous.instance_count = merged_count;
                    continue;
                }
            }
        }
        if written != read {
            steps.swap(written, read);
        }
        written += 1;
    }
    steps.truncate(written);
}

/// A resident zero-radius child composite may update disjoint patches even when its
/// parent/root is also dirty: its own immutable source and local animation damage
/// establish that the pixels between patches remain valid. A synthetic window root
/// still requires exclusive damage ownership. Any dirty backdrop barrier prevents
/// split source capture so filter sampling stays painter-order correct.
fn can_split_retained_source_damage(
    is_retained_root: bool,
    has_local_source_damage: bool,
    requires_full_refresh: bool,
    has_other_dirty_layers: bool,
    backdrop_barriers_clean: bool,
    damage: &DirtyRegion,
) -> bool {
    !requires_full_refresh
        && !damage.is_full()
        && backdrop_barriers_clean
        && (if is_retained_root {
            !has_other_dirty_layers
        } else {
            has_local_source_damage
        })
}

/// Preserve disconnected damage through native offscreen Load/clear/repaint
/// passes. Split by the largest actual bounding-area saving, not by equal
/// counts along the viewport's longest axis (which misses uneven clusters).
fn retained_source_damage_patches(damage: &DirtyRegion, can_split: bool) -> Vec<DirtyRegion> {
    const MAX_SOURCE_PASSES: usize = 8;
    if !can_split || damage.is_full() || damage.rect_count() < 2 {
        return vec![damage.clone()];
    }
    let Some(union) = damage.union_bounds() else {
        return vec![damage.clone()];
    };
    let union_area = patch_area(union);
    if !union_area.is_finite() || union_area <= 0.0 {
        return vec![damage.clone()];
    }
    // Preserve the existing coarse half-area profitability gate. The smaller
    // per-pass penalty prevents splitting a large cluster for a negligible gap.
    // These are spatial heuristics, not a claim of measured GPU execution cost.
    let pass_penalty = union_area / (2.0 * MAX_SOURCE_PASSES as f32);
    let rects: Vec<_> = damage.rects().iter().map(|rect| rect.bounds).collect();
    let mut clusters = vec![DamageCluster::new(rects)];
    while clusters.len() < MAX_SOURCE_PASSES {
        let Some((index, split)) = clusters.iter().enumerate()
            .filter_map(|(index, cluster)| cluster.split.map(|split| (index, split)))
            .max_by(|(_, a), (_, b)| a.saving.total_cmp(&b.saving))
        else {
            break;
        };
        if split.saving <= pass_penalty {
            break;
        }
        let mut rects = clusters.swap_remove(index).rects;
        sort_patch_rects(&mut rects, split.horizontal);
        let right = rects.split_off(split.at);
        clusters.push(DamageCluster::new(rects));
        clusters.push(DamageCluster::new(right));
    }
    let source_pixels: f32 = clusters.iter().map(|cluster| patch_area(cluster.bounds)).sum();
    if clusters.len() == 1 || !source_pixels.is_finite() || source_pixels * 2.0 >= union_area {
        return vec![damage.clone()];
    }
    clusters.into_iter().map(|cluster| {
        let mut patch = DirtyRegion::empty();
        patch.push(cluster.bounds);
        patch
    }).collect()
}

type DamageBounds = crate::Bounds<crate::ScaledPixels>;

fn patch_area(bounds: DamageBounds) -> f32 {
    bounds.size.width.0 * bounds.size.height.0
}

#[derive(Clone, Copy)]
struct DamageSplit {
    horizontal: bool,
    at: usize,
    saving: f32,
}

struct DamageCluster {
    rects: Vec<DamageBounds>,
    bounds: DamageBounds,
    split: Option<DamageSplit>,
}

impl DamageCluster {
    fn new(mut rects: Vec<DamageBounds>) -> Self {
        let bounds = rects.iter().copied().reduce(|a, b| a.union(&b))
            .expect("nonempty damage cluster");
        let mut split: Option<DamageSplit> = None;
        if rects.len() > 1 {
            // One prefix/suffix scan on each axis. Reuse the suffix allocation
            // for both scans and bound work by the DirtyRegion rectangle limit.
            let mut suffix = vec![bounds; rects.len()];
            for horizontal in [true, false] {
                sort_patch_rects(&mut rects, horizontal);
                let last = rects.len() - 1;
                suffix[last] = rects[last];
                for i in (0..last).rev() {
                    suffix[i] = rects[i].union(&suffix[i + 1]);
                }
                let mut prefix = rects[0];
                for at in 1..rects.len() {
                    let saving = patch_area(bounds) - patch_area(prefix) - patch_area(suffix[at]);
                    if saving.is_finite() && saving > 0.0
                        && split.is_none_or(|best| saving > best.saving)
                    {
                        split = Some(DamageSplit { horizontal, at, saving });
                    }
                    prefix = prefix.union(&rects[at]);
                }
            }
        }
        Self { rects, bounds, split }
    }
}

fn sort_patch_rects(rects: &mut [DamageBounds], horizontal: bool) {
    rects.sort_unstable_by(|a, b| {
        let (a0, a1, b0, b1) = if horizontal {
            (a.origin.x.0, a.origin.y.0, b.origin.x.0, b.origin.y.0)
        } else {
            (a.origin.y.0, a.origin.x.0, b.origin.y.0, b.origin.x.0)
        };
        a0.total_cmp(&b0).then_with(|| a1.total_cmp(&b1))
            .then_with(|| a.size.width.0.total_cmp(&b.size.width.0))
            .then_with(|| a.size.height.0.total_cmp(&b.size.height.0))
    });
}

/// Independent source changes can be invisible to the *window's* dirty-region
/// bookkeeping. Fall back to the full isolated input without invalidating
/// unrelated retained targets. Synthetic root capture remains damage-driven.
fn requires_full_isolated_layer_refresh(
    is_retained_root: bool,
    global_force_full: bool,
    config: BackdropBlurConfig,
    drawable_size: DrawableSize,
    window_damage: &DirtyRegion,
) -> bool {
    global_force_full
        || (!is_retained_root && scissors(config, drawable_size, window_damage).is_none())
}

fn blur_source_scissor_for_refresh(
    config: BackdropBlurConfig,
    drawable_size: DrawableSize,
    dirty_region: &DirtyRegion,
    force_full: bool,
    targets: Option<&BackdropBlurTargets>,
) -> Option<ScissorRect> {
    if force_full {
        return blur_full_source_scissor(config, drawable_size);
    }
    let damage = scissors(config, drawable_size, dirty_region)?;
    if let Some(targets) = targets.filter(|targets| targets.shares_horizontal(config)) {
        return match shared_horizontal_refresh(config, drawable_size, targets.size, damage) {
            Some(refresh) => Some(refresh.source),
            None => blur_full_source_scissor(config, drawable_size),
        };
    }
    Some(damage.source_capture)
}

/// An H texture used by another filter contains no reusable pixels. The V
/// sub-rectangle first tells us which physical H rows and columns it can sample.
/// Then we reconstruct the necessary scene color for those H writes. If that
/// cannot be proved inside the ordinary full capture, rebuild only this filter
/// with its original full capture/H/V plan instead of sampling foreign pixels.
struct SharedHorizontalRefresh {
    source: ScissorRect,
    horizontal: ScissorRect,
    vertical: ScissorRect,
}

fn shared_horizontal_refresh(
    config: BackdropBlurConfig,
    drawable: DrawableSize,
    allocation: Extent2d,
    damage: BlurDamageScissors,
) -> Option<SharedHorizontalRefresh> {
    if allocation.width() != drawable.width || allocation.height() != drawable.height
        || config.animation_slot_plus_one() != 0
    {
        // Pending geometry and GPU-owned kernel samples use the conservative
        // path. The physical texture must not be inferred from logical damage.
        return None;
    }
    let factor = config.downsample();
    let width = drawable.width.div_ceil(u32::from(factor)).max(1);
    let h_size = DrawableSize { width, height: drawable.height };
    let v_size = DrawableSize { width, height: drawable.height.div_ceil(u32::from(factor)).max(1) };
    let complete_source = blur_full_source_scissor(config, drawable)?;
    let complete_h = downsample_x_scissor(complete_source, factor, drawable);
    let v = downsample_scissor(damage.final_output, factor, drawable);
    // The kernel has 3 sigma support. Pad the projected range for bilinear
    // neighbors and rounding at the actual (possibly odd) texture sizes.
    let support = (config.radius() * 3.0).ceil() as u32;
    let support = support.saturating_add(1);
    let v_input = dilate_scissor(project_filter_rect(v, v_size, h_size), 1, support, h_size);
    let h = intersect_scissor_rects(complete_h, v_input);
    if h.is_empty() {
        return None;
    }
    // Clear establishes transparent texels outside complete_h, just like
    // its dedicated full pass. All potentially sampled texels *inside*
    // complete_h must be written by this H pass, not taken from another layer.
    let h_input = dilate_scissor(project_filter_rect(h, h_size, drawable), support, 1, drawable);
    if intersect_scissor_rects(complete_source, h_input) != h_input {
        return None;
    }
    Some(SharedHorizontalRefresh {
        source: union_scissor_rects(damage.source_capture, h_input),
        horizontal: h,
        vertical: v,
    })
}

#[cfg(test)]
std::thread_local! {
    static FILTER_REFERENCE_FULL_OUTPUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(in crate::platform::nova) fn with_filter_reference_full_output<T>(reference: impl FnOnce() -> T) -> T {
    FILTER_REFERENCE_FULL_OUTPUT.with(|mode| {
        struct Restore<'a>(&'a std::cell::Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) { self.0.set(self.1); }
        }
        let _restore = Restore(mode, mode.replace(true));
        reference()
    })
}

/// Map packed source bounds to the actual texture extent used by the compositor.
/// Ceil-divided textures (odd sizes and scale changes) are not exactly 1/factor
/// of the drawable. Pad the normalized footprint by one *target* texel for
/// bilinear neighbors. Packed lens bounds already include optical displacement.
fn project_filter_rect(rect: ScissorRect, from: DrawableSize, to: DrawableSize) -> ScissorRect {
    let axis = |origin: u32, extent: u32, src_size: u32, dst_size: u32| {
        let size = u64::from(src_size.max(1));
        let target = u64::from(dst_size);
        let first = (u64::from(origin) * target / size).min(target);
        let last = (u64::from(origin.saturating_add(extent)) * target)
            .div_ceil(size)
            .min(target);
        (first as u32, last.saturating_sub(first) as u32)
    };
    let (x, width) = axis(rect.x, rect.width, from.width, to.width);
    let (y, height) = axis(rect.y, rect.height, from.height, to.height);
    ScissorRect { x, y, width, height }
}

fn sampled_filter_output(rect: ScissorRect, factor: u8, drawable: DrawableSize) -> ScissorRect {
    let factor = u32::from(factor.max(1));
    let target = DrawableSize {
        width: drawable.width.max(1).div_ceil(factor),
        height: drawable.height.max(1).div_ceil(factor),
    };
    dilate_scissor(project_filter_rect(rect, drawable, target), 1, 1, target)
}

fn full_refresh_vertical_output(
    config: BackdropBlurConfig,
    drawable_size: DrawableSize,
    reference_scissor: ScissorRect,
) -> ScissorRect {
    #[cfg(test)]
    if FILTER_REFERENCE_FULL_OUTPUT.get() {
        return reference_scissor;
    }
    let Some(output) = blur_output_scissor(config, drawable_size) else {
        return reference_scissor;
    };
    // The upstream capture and horizontal halo are still unchanged. Keep
    // the legacy extent as an upper bound even for unusual sampling metadata.
    intersect_scissor_rects(
        reference_scissor,
        sampled_filter_output(output, config.downsample(), drawable_size),
    )
}

fn apply_filter_refresh_scissors(
    drawable_size: DrawableSize,
    dirty_region: &DirtyRegion,
    force_full: bool,
    targets: &BackdropBlurTargets,
    passes: &mut [BackdropBlurRenderPass],
) {
    for pass in passes {
        let config = pass.config;
        let mut full = force_full;
        let rect = if full {
            blur_full_source_scissor(config, drawable_size)
        } else {
            let Some(damage) = scissors(config, drawable_size, dirty_region) else { continue };
            if targets.shares_horizontal(config) {
                if let Some(refresh) = shared_horizontal_refresh(config, drawable_size, targets.size, damage) {
                    let rect = if pass.horizontal { refresh.horizontal } else { refresh.vertical };
                    pass.step.set_scissor(Some(clip_scissor(pass.step.scissor(), rect)));
                    continue;
                }
                // H and V both use their old full plan for this filter only.
                // This also prevents any old V pixels being loaded outside it.
                full = true;
                pass.clear_before_draw = true;
                blur_full_source_scissor(config, drawable_size)
            } else {
                Some(if pass.horizontal { damage.horizontal_output } else { damage.final_output })
            }
        };
        let Some(rect) = rect else { continue };
        let downsample = if config.radius() == 0.0 {
            1
        } else {
            config.downsample()
        };
        let rect = if pass.horizontal {
            downsample_x_scissor(rect, downsample, drawable_size)
        } else {
            downsample_scissor(rect, downsample, drawable_size)
        };
        let rect = if full && !pass.horizontal && config.radius() > 0.0 {
            full_refresh_vertical_output(config, drawable_size, rect)
        } else {
            rect
        };
        pass.step
            .set_scissor(Some(clip_scissor(pass.step.scissor(), rect)));
    }
}
fn direct_backdrop_barriers(upload: &FrameUpload, start: usize, end: usize) -> Vec<usize> {
    let mut barriers = Vec::new();
    let mut depth = 0usize;
    let end = end.min(upload.batches.len());
    for batch_index in start.min(end)..end {
        match upload.batches[batch_index] {
            UploadedBatch::BeginBlur { .. } => {
                depth = depth.saturating_add(1);
            }
            UploadedBatch::EndBlur { .. } => {
                depth = depth.saturating_sub(1);
            }
            UploadedBatch::BackdropBlurs { .. } if depth == 0 => {
                barriers.push(batch_index);
            }
            UploadedBatch::SolidQuads { .. }
            | UploadedBatch::Quads { .. }
            | UploadedBatch::Shadows { .. }
            | UploadedBatch::PathRasterization { .. }
            | UploadedBatch::Paths { .. }
            | UploadedBatch::MonoSprites { .. }
            | UploadedBatch::PolySprites { .. }
            | UploadedBatch::Underlines { .. }
            | UploadedBatch::BackdropBlurs { .. }
            | UploadedBatch::CompositeBlur { .. }
            | UploadedBatch::RendererExtensions { .. } => {}
        }
    }
    barriers
}

fn apply_scissor_to_steps(steps: &mut Vec<RenderCommand>, scissor: ScissorRect) {
    for step in steps.iter_mut() {
        step.set_scissor(Some(clip_scissor(step.scissor(), scissor)));
    }
    // Vulkan and D3D may still incur descriptor/pipeline bookkeeping for
    // a submitted zero-area draw even though the rasterizer produces no
    // fragments. A retained layer with tiny damage should not replay those
    // entirely clipped commands at 240 Hz.
    steps.retain(|step| step.scissor().is_none_or(|scissor| !scissor.is_empty()));
}

fn clip_scissor(previous: Option<ScissorRect>, scissor: ScissorRect) -> ScissorRect {
    previous.map_or(scissor, |previous| {
        intersect_scissor_rects(previous, scissor)
    })
}

#[cfg(test)]
fn scissor_intersects_dirty_region(scissor: ScissorRect, dirty_region: &DirtyRegion) -> bool {
    if dirty_region.is_full() {
        return true;
    }
    if dirty_region.is_empty() || scissor.is_empty() {
        return false;
    }
    let source_bounds = crate::Bounds::new(
        crate::Point {
            x: crate::ScaledPixels(scissor.x as f32),
            y: crate::ScaledPixels(scissor.y as f32),
        },
        crate::Size {
            width: crate::ScaledPixels(scissor.width as f32),
            height: crate::ScaledPixels(scissor.height as f32),
        },
    );
    dirty_region
        .rects()
        .iter()
        .any(|rect| rect.bounds.intersects(&source_bounds))
}

fn downsample_x_scissor(
    source: ScissorRect,
    downsample: u8,
    drawable_size: DrawableSize,
) -> ScissorRect {
    let factor = u32::from(downsample.max(1));
    let target_width = drawable_size.width.div_ceil(factor).max(1);
    let right = source.x.saturating_add(source.width);
    let x = (source.x / factor).min(target_width);
    let scaled_right = right.div_ceil(factor).min(target_width);
    ScissorRect {
        x,
        y: source.y.min(drawable_size.height),
        width: scaled_right.saturating_sub(x),
        height: source.height.min(
            drawable_size
                .height
                .saturating_sub(source.y.min(drawable_size.height)),
        ),
    }
}

fn downsample_scissor(
    source: ScissorRect,
    downsample: u8,
    drawable_size: DrawableSize,
) -> ScissorRect {
    let factor = u32::from(downsample.max(1));
    let target_width = drawable_size.width.div_ceil(factor).max(1);
    let target_height = drawable_size.height.div_ceil(factor).max(1);
    let right = source.x.saturating_add(source.width);
    let bottom = source.y.saturating_add(source.height);
    let x = (source.x / factor).min(target_width);
    let y = (source.y / factor).min(target_height);
    let scaled_right = right.div_ceil(factor).min(target_width);
    let scaled_bottom = bottom.div_ceil(factor).min(target_height);
    ScissorRect {
        x,
        y,
        width: scaled_right.saturating_sub(x),
        height: scaled_bottom.saturating_sub(y),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn vertical_output_includes_normalized_neighbors_on_odd_textures() {
        use super::{sampled_filter_output, DrawableSize, ScissorRect};
        // 19 / 3 allocates a seven-texel target, not a 6.33-texel target.
        // A composite reaching screen x=15 samples texel 6; dividing by
        // the nominal factor and simply expanding by 3 would omit it.
        let r = sampled_filter_output(
            ScissorRect { x: 8, y: 3, width: 7, height: 9 },
            3,
            DrawableSize { width: 19, height: 17 },
        );
        assert_eq!(r, ScissorRect { x: 1, y: 0, width: 6, height: 6 });
        let r = sampled_filter_output(
            ScissorRect { x: 0, y: 15, width: 2, height: 2 },
            1,
            DrawableSize { width: 19, height: 17 },
        );
        assert_eq!(r, ScissorRect { x: 0, y: 14, width: 3, height: 3 });
    }

    #[test]
    fn cached_filter_barriers_do_not_force_empty_source_render_passes() {
        let mut groups = (0..4)
            .map(|_| PreparedBackdropBlurGroup {
                source_steps: Vec::new(),
                source_clear_region: None,
                filter_passes: Vec::new(),
                preserve_filtered_pixels: true,
            })
            .collect::<Vec<_>>();
        coalesce_source_groups(&mut groups);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].filter_passes.is_empty());
    }

    #[test]
    fn disconnected_damage_remains_independent_when_nested_effect_is_cached() {
        let mut damage = DirtyRegion::empty();
        damage.push(crate::bounds(
            crate::point(crate::ScaledPixels(20.0), crate::ScaledPixels(30.0)),
            crate::size(crate::ScaledPixels(12.0), crate::ScaledPixels(14.0)),
        ));
        damage.push(crate::bounds(
            crate::point(crate::ScaledPixels(680.0), crate::ScaledPixels(440.0)),
            crate::size(crate::ScaledPixels(18.0), crate::ScaledPixels(12.0)),
        ));
        // Eligibility is checked separately using the actual source barrier
        // and dirty filter lists; the patcher itself preserves exact regions.
        let parts = retained_source_damage_patches(&damage, true);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].rect_count(), 1);
        assert_eq!(parts[1].rect_count(), 1);
        assert_eq!(retained_source_damage_patches(&damage, false).len(), 1);
    }

    #[test]
    fn adjacent_instance_draws_merge_without_reordering_primitives() {
        fn draw(first: u32, count: u32) -> RenderCommand {
            RenderCommand::Draw(DrawCommand {
                pipeline: RenderPipelineId::new(1),
                bind_groups: gfx_core::bind_group_list_empty(),
                vertex_count: 4,
                first_vertex: 0,
                instance_count: count,
                first_instance: first,
                scissor: Some(ScissorRect {
                    x: 8,
                    y: 6,
                    width: 24,
                    height: 20,
                }),
            })
        }
        let mut steps = vec![draw(0, 2), draw(2, 3), draw(5, 1)];
        coalesce_adjacent_instanced_draws(&mut steps);
        assert_eq!(steps.len(), 1);
        let RenderCommand::Draw(merged) = &steps[0] else {
            panic!("non-indexed draw expected");
        };
        assert_eq!(merged.first_instance, 0);
        assert_eq!(merged.instance_count, 6);

        let mut gap = vec![draw(0, 1), draw(3, 1)];
        coalesce_adjacent_instanced_draws(&mut gap);
        assert_eq!(gap.len(), 2);
    }

    #[test]
    fn nested_identity_layer_splits_local_child_damage_without_widening_to_parent() {
        let mut damage = DirtyRegion::empty();
        for x in [10.0, 900.0] {
            damage.push(crate::bounds(
                crate::point(crate::ScaledPixels(x), crate::ScaledPixels(20.0)),
                crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
            ));
        }

        let nested = can_split_retained_source_damage(false, true, false, true, true, &damage);
        assert_eq!(retained_source_damage_patches(&damage, nested).len(), 2);
        assert!(!can_split_retained_source_damage(
            false, false, false, true, true, &damage,
        ));
        assert!(!can_split_retained_source_damage(
            false, true, true, true, true, &damage,
        ));
        assert!(!can_split_retained_source_damage(
            false, true, false, true, false, &damage,
        ));
        // The root cannot ignore a concurrently dirty child layer.
        assert!(!can_split_retained_source_damage(
            true, false, false, true, true, &damage,
        ));
        assert!(can_split_retained_source_damage(
            true, false, false, false, true, &damage,
        ));
    }

    #[test]
    fn adjacent_dirty_rectangles_do_not_multiply_retained_gpu_passes() {
        let mut damage = DirtyRegion::empty();
        damage.push(crate::bounds(
            crate::point(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        ));
        damage.push(crate::bounds(
            crate::point(crate::ScaledPixels(22.0), crate::ScaledPixels(10.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        ));
        assert_eq!(retained_source_damage_patches(&damage, true).len(), 1);
    }

    #[test]
    fn many_separated_damage_rectangles_remain_locally_rasterized() {
        let mut damage = DirtyRegion::empty();
        for x in 0..4 {
            for y in 0..4 {
                damage.push(crate::bounds(
                    crate::point(
                        crate::ScaledPixels((x * 200) as f32),
                        crate::ScaledPixels((y * 200) as f32),
                    ),
                    crate::size(crate::ScaledPixels(10.), crate::ScaledPixels(10.)),
                ));
            }
        }
        assert_eq!(damage.rect_count(), 16);
        let patches = retained_source_damage_patches(&damage, true);
        assert!(patches.len() <= 8);
        assert!(patches.len() > 1);
        let full = damage.union_bounds().expect("full damage extent");
        let full_area = full.size.width.0 * full.size.height.0;
        let patched_area: f32 = patches.iter().map(DirtyRegion::area).sum();
        assert!(patched_area * 2.0 < full_area);
        assert_eq!(retained_source_damage_patches(&damage, false).len(), 1);
    }

    #[test]
    fn uneven_damage_clusters_split_at_spatial_gap_not_equal_counts() {
        let mut damage = DirtyRegion::empty();
        for x in 0..15 {
            damage.push(crate::bounds(
                crate::point(crate::ScaledPixels(x as f32 * 3.), crate::ScaledPixels(0.)),
                crate::size(crate::ScaledPixels(2.), crate::ScaledPixels(10.)),
            ));
        }
        let distant = crate::bounds(
            crate::point(crate::ScaledPixels(900.), crate::ScaledPixels(0.)),
            crate::size(crate::ScaledPixels(2.), crate::ScaledPixels(10.)),
        );
        damage.push(distant);
        let patches = retained_source_damage_patches(&damage, true);
        assert_eq!(patches.len(), 2);
        assert!(patches.iter().any(|patch| patch.union_bounds() == Some(distant)));
        for rect in damage.rects() {
            assert!(patches.iter().any(|patch|
                patch.union_bounds().is_some_and(|bounds| bounds.intersect(&rect.bounds) == rect.bounds)));
        }
        assert!(patches.iter().map(DirtyRegion::area).sum::<f32>() < 500.);
    }

    #[test]
    fn retained_gpu_color_patches_keep_disconnected_damage_independent() {
        let mut damage = DirtyRegion::empty();
        let a = crate::bounds(
            crate::point(crate::ScaledPixels(10.0), crate::ScaledPixels(20.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        );
        let b = crate::bounds(
            crate::point(crate::ScaledPixels(900.0), crate::ScaledPixels(20.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        );
        damage.push(a);
        damage.push(b);
        let patches = retained_source_damage_patches(&damage, true);
        assert_eq!(patches.len(), 2);
        assert_eq!(patches.iter().map(DirtyRegion::area).sum::<f32>(), 200.0);
        assert_eq!(retained_source_damage_patches(&damage, false).len(), 1);
    }

    use super::*;

    fn dirty_region(x: f32, y: f32, width: f32, height: f32) -> DirtyRegion {
        let mut region = DirtyRegion::empty();
        region.push(crate::Bounds::new(
            crate::Point {
                x: crate::ScaledPixels(x),
                y: crate::ScaledPixels(y),
            },
            crate::Size {
                width: crate::ScaledPixels(width),
                height: crate::ScaledPixels(height),
            },
        ));
        region
    }

    #[test]
    fn backdrop_damage_rejects_disjoint_sampling_region() {
        let damage = dirty_region(20.0, 20.0, 30.0, 30.0);
        assert!(!scissor_intersects_dirty_region(
            ScissorRect {
                x: 400,
                y: 300,
                width: 120,
                height: 80,
            },
            &damage,
        ));
    }

    #[test]
    fn backdrop_damage_accepts_sampling_overlap() {
        let damage = dirty_region(430.0, 330.0, 20.0, 20.0);
        assert!(scissor_intersects_dirty_region(
            ScissorRect {
                x: 400,
                y: 300,
                width: 120,
                height: 80,
            },
            &damage,
        ));
    }

    #[test]
    fn shared_ping_reconstructs_odd_texel_footprint_and_rejects_stale_extent() {
        let config = test_backdrop_blur_config(3, 2);
        let drawable = DrawableSize { width: 97, height: 75 };
        let allocation = Extent2d::new(97, 75).unwrap();
        let boundary = scissors(config, drawable, &dirty_region(23., 9., 2., 2.))
            .expect("local filter damage");
        assert!(shared_horizontal_refresh(config, drawable, allocation, boundary).is_none());
        let damage = BlurDamageScissors {
            final_output: ScissorRect { x: 10, y: 4, width: 8, height: 6 },
            ..boundary
        };
        let refresh = shared_horizontal_refresh(config, drawable, allocation, damage)
            .expect("covered shared H footprint");
        let full = blur_full_source_scissor(config, drawable).unwrap();
        assert_eq!(intersect_scissor_rects(refresh.source, full), refresh.source);
        assert!(!refresh.horizontal.is_empty());
        assert_eq!(refresh.vertical, downsample_scissor(damage.final_output, 3, drawable));
        let stale = Extent2d::new(96, 74).unwrap();
        assert!(shared_horizontal_refresh(config, drawable, stale, damage).is_none());
    }

    #[test]
    fn partial_blur_source_scissor_is_smaller_than_full_refresh() {
        let config = test_backdrop_blur_config(2, 1);
        let drawable_size = DrawableSize {
            width: 800,
            height: 600,
        };
        let damage = dirty_region(24.0, 12.0, 2.0, 2.0);
        let full = blur_source_scissor_for_refresh(config, drawable_size, &damage, true, None)
            .expect("full blur source scissor");
        let partial = blur_source_scissor_for_refresh(config, drawable_size, &damage, false, None)
            .expect("partial blur source scissor");
        assert!(partial.width <= full.width);
        assert!(partial.height <= full.height);
        assert!(partial.width < full.width || partial.height < full.height);
    }
}

#[cfg(test)]
mod renderer_extension_cache_tests {
    use super::*;

    #[test]
    fn live_extension_disables_retained_draw_step_cache() {
        let mut scratch = CommandScratch::default();
        let mut key = CommandCacheKey {
            scene_revision: command_cache_revision(7, true),
            encode_generation: 3,
            size: DrawableSize {
                width: 64,
                height: 64,
            },
            frame_resource_index: 0,
            atlas_texture_generation: None,
            atlas_texture_count: 0,
            premultiplied_alpha: false,
        };
        assert_eq!(key.scene_revision, 0);
        scratch.prepare_steps(key, 2, |steps| steps.clear());
        assert!(!scratch.command_cache_hit);
        scratch.prepare_steps(key, 2, |_| {});
        assert!(!scratch.command_cache_hit);

        // Once the extension is gone, ordinary retained scenes can reuse
        // their static commands in the same GPU frame-resource slot.
        key.scene_revision = command_cache_revision(7, false);
        scratch.prepare_steps(key, 2, |steps| steps.clear());
        assert!(!scratch.command_cache_hit);
        scratch.prepare_steps(key, 2, |_| panic!("static cache was not reused"));
        assert!(scratch.command_cache_hit);
    }

    #[test]
    fn clipped_extension_discards_old_steps_before_scissor_check() {
        let mut steps = vec![vec![4u8, 5, 6], vec![7, 8]];
        let first_capacity = steps[0].capacity();
        reset_extension_steps(&mut steps, 2);
        assert_eq!(steps.len(), 2);
        assert!(steps.iter().all(Vec::is_empty));
        assert_eq!(steps[0].capacity(), first_capacity);

        steps[0].push(9);
        reset_extension_steps(&mut steps, 1);
        assert_eq!(steps.len(), 1);
        assert!(steps[0].is_empty());

        reset_extension_steps(&mut steps, 0);
        assert!(steps.is_empty());
    }
}

#[cfg(test)]
mod independent_layer_source_damage_tests {
    use super::*;

    #[test]
    fn unrelated_window_damage_does_not_clip_changed_isolated_source() {
        let config = test_backdrop_blur_config(1, 2);
        let size = DrawableSize {
            width: 640,
            height: 480,
        };
        let mut dirty = DirtyRegion::empty();
        assert!(requires_full_isolated_layer_refresh(
            false, false, config, size, &dirty
        ));
        assert!(!requires_full_isolated_layer_refresh(
            true, false, config, size, &dirty
        ));

        dirty.push(crate::bounds(
            crate::point(crate::ScaledPixels(400.0), crate::ScaledPixels(300.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        ));
        assert!(requires_full_isolated_layer_refresh(
            false, false, config, size, &dirty
        ));

        dirty.push(crate::bounds(
            crate::point(crate::ScaledPixels(5.0), crate::ScaledPixels(5.0)),
            crate::size(crate::ScaledPixels(10.0), crate::ScaledPixels(10.0)),
        ));
        assert!(!requires_full_isolated_layer_refresh(
            false, false, config, size, &dirty
        ));
        assert!(
            requires_full_isolated_layer_refresh(false, true, config, size, &dirty),
            "a newly allocated or remapped Capture must initialize the entire target"
        );
        assert!(requires_full_isolated_layer_refresh(
            true, true, config, size, &dirty
        ));
    }
}
