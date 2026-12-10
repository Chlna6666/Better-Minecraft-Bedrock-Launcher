//! Material-aware shadow draws share the scene's resident geometry and draw tables.
use super::*;
use crate::{VoxelIllumination, VoxelShading};
use gpui::RendererExtensionContext;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShadowCommandKey {
    geometry: u64,
    pipeline: u64,
}

pub(super) struct LightPass {
    frame: BufferId,
    culling: CullResources,
    groups: HashMap<(DrawResourceKey, BufferId, BufferId, BufferId, BufferId, BindGroupLayoutId), BindGroupId>,
    cached: Option<(ShadowCommandKey, Arc<[RenderCommand]>)>,
    visible: Option<(Aabb, Arc<[RenderCommand]>)>,
}
impl LightPass {
    pub(super) fn destroy(self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        for group in self.groups.into_values() {
            device.destroy_bind_group(group)?;
        }
        self.culling.destroy(device)?;
        device.destroy_buffer(self.frame)?;
        Ok(())
    }
}
impl SceneResources {
    pub(in crate::scene_view) fn light_revision(&self) -> u64 {
        self.light_revision
    }

    pub(in crate::scene_view) fn light_resources(&self) -> (BufferId, u64, u32) {
        (
            self.light_buffer,
            self.light_capacity as u64 * LIGHT_STRIDE as u64,
            self.prepared.lights.len() as u32,
        )
    }
    pub(in crate::scene_view) fn shadow_steps(
        &mut self,
        device: &mut dyn ExtensionDevice,
        renderer: &RendererResources,
        camera: Camera,
        cascade: usize,
        caster_bounds: Aabb,
        context: &RendererExtensionContext,
    ) -> gpui::Result<Arc<[RenderCommand]>> {
        let matrix = camera.projection_matrix(1.)? * camera.view()?;
        let mut bytes =
            encode_frame_params(matrix, camera, context.bounds(), context.viewport(), 0., 0);
        for (dst, value) in bytes[144..192].chunks_exact_mut(4).zip(
            VoxelShading {
                illumination: VoxelIllumination::Unlit,
                ..VoxelShading::default()
            }
            .encoded(),
        ) {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        bytes[268..272].copy_from_slice(&2f32.to_le_bytes());
        if self.light_pass[cascade].is_none() {
            let frame = device.create_buffer(&BufferDescriptor {
                label: Some("gpui_3d shadow frame".into()),
                size: FRAME_PARAMS_STRIDE as u64,
                usage: BufferUsage::UNIFORM | BufferUsage::COPY_DST,
                memory_location: gfx_core::MemoryLocation::GpuOnly,
            })?;
            let culling = match CullResources::create(
                device,
                &self.prepared.draws,
                &self.batches,
                self.backend,
                Some(&self.meshes),
            ) {
                Ok(culling) => culling,
                Err(error) => {
                    let _ = device.destroy_buffer(frame);
                    return Err(error);
                }
            };
            self.light_pass[cascade] = Some(LightPass {
                frame,
                culling,
                groups: HashMap::new(),
                cached: None,
                visible: None,
            });
        }
        let mut pass = self.light_pass[cascade]
            .take().ok_or_else(|| anyhow!("shadow cascade pass missing"))?;
        let result = (|| {
            device.write_buffer(pass.frame, 0, &bytes)?;
            let key = ShadowCommandKey {
                geometry: self.shadow_geometry_revision,
                pipeline: renderer.pipeline_revision,
            };
            let unchanged = pass.cached.as_ref().is_some_and(|(previous, _)| *previous == key);
            if !unchanged {
                // Only refresh the per-cascade cull input and geometry
                // bindings when their source revision actually changes.
                pass.cached = None;
                pass.visible = None;
                pass.culling.update(
                    device,
                    &self.prepared.draws,
                    &self.batches,
                    Some(&self.meshes),
                )?;
            }
            pass.culling.dispatch_shadow_optimized(
                device,
                renderer
                    .cull_shader
                    .ok_or_else(|| anyhow!("shadow culling requires compute"))?,
                renderer.singleton_cull_shader,
                pass.frame,
                // Full AABB versus receiver volume extruded along the sun:
                // preserves offscreen casters and rejects work that cannot
                // influence this cascade. Light frustum is then tested on GPU.
                caster_bounds,
                self.generated_arguments,
            )?;
            if let Some((_, commands)) = &pass.cached {
                return Ok(self.filter_shadow_commands(&mut pass.visible, caster_bounds, Arc::clone(commands)));
            }
            let groups = self.shadow_bindings(device, renderer, &mut pass)?;
            let mut commands = Vec::new();
            self.append_pass_steps(
                renderer,
                true,
                &mut commands,
                Some((&groups, pass.culling.arguments)),
                true,
                crate::ScreenTransparency::Transmission,
            )?;
            // Shadow casters are opaque or alpha-tested. Group identical
            // geometry pages/PSOs without touching any transparent order.
            if self.backend == BackendKind::Vulkan
                && let Some(grouped) = super::super::renderer::group_indirect_commands(&commands, None, None)
            {
                commands = grouped;
            }
            let commands: Arc<[RenderCommand]> = commands.into();
            pass.cached = Some((key, Arc::clone(&commands)));
            Ok(self.filter_shadow_commands(&mut pass.visible, caster_bounds, commands))
        })();
        self.light_pass[cascade] = Some(pass);
        result
    }
    /// DX11 pays for the native call even when an indirect draw's instance
    /// count is zero. Mirror only the shadow shader's caster-volume check;
    /// the GPU still owns the light frustum, and the main-camera mask is
    /// deliberately not used. Shared batches keep their existing path.
    fn filter_shadow_commands(
        &self,
        cache: &mut Option<(Aabb, Arc<[RenderCommand]>)>,
        caster_bounds: Aabb,
        commands: Arc<[RenderCommand]>,
    ) -> Arc<[RenderCommand]> {
        if self.backend != BackendKind::Dx11
            || self.prepared.draws.len() < 4096
            || self.generated_singleton_command_count().is_none()
        {
            *cache = None;
            return commands;
        }
        if let Some((bounds, cached)) = cache
            && *bounds == caster_bounds
        {
            return Arc::clone(cached);
        }
        let mask = self.prepared.draws.iter()
            .map(|draw| shadow_volume_overlaps(draw.bounds, caster_bounds))
            .collect::<Vec<_>>();
        let count = commands.len();
        let filtered = super::super::renderer::filter_generated_commands(commands, &mask);
        if super::super::renderer::trace_timings() && cache.is_none() {
            eprintln!("gpui3d shadow_command_visibility candidates={count} recorded={}", filtered.len());
        }
        *cache = Some((caster_bounds, Arc::clone(&filtered)));
        filtered
    }

    fn shadow_bindings(
        &self,
        device: &mut dyn ExtensionDevice,
        renderer: &RendererResources,
        pass: &mut LightPass,
    ) -> gpui::Result<Vec<BindGroupId>> {
        // Shadow DrawIndirect explicitly excludes alpha-blended materials.
        // Build and cache BindGroups only for actual depth casters; transparent
        // water/glass batches can never use their binding in append_pass_steps.
        // Retain a positional slot so the existing stable batch indexing stays
        // unchanged, without an additional CPU remapping layer.
        let mut groups = Vec::<Option<BindGroupId>>::with_capacity(self.batches.len());
        let mut active = HashSet::new();
        let fallback = renderer.fallback_texture_view()?;
        let sampled = self.sampled_snapshot(renderer).is_some()
            || self.sampled_textures.as_ref().is_some_and(|table| table.banked());
        let layout = renderer.draw_bind_group_layout(sampled)?;
        for (index, batch) in self.batches.iter().enumerate() {
            let draw = &self.prepared.draws[batch.first_instance];
            if draw.material.alpha_mode == AlphaMode::Blend {
                groups.push(None);
                continue;
            }
            let mesh = &self.meshes[&mesh_key(draw, true)];
            let mut key = self.draw_resource_keys[index];
            key.visible_instances = Some(pass.culling.visible_instances);
            key.shadow = None;
            // The shadow fragment only reads a texture for masked albedo.
            // Share caster bindings across opaque materials on the same
            // geometry page; color-pass PBR resources cannot affect depth.
            key.albedo_id = if !sampled && draw.material.alpha_mode == AlphaMode::Mask {
                draw.material.albedo_texture
            } else {
                None
            };
            key.normal_id = None;
            key.occlusion_id = None;
            key.metallic_roughness_id = None;
            let texture_ids = [key.albedo_id, key.normal_id, key.occlusion_id, key.metallic_roughness_id];
            let key = (
                key,
                self.draw_buffer,
                self.instance_buffer,
                self.draw_slot_binding().0,
                self.light_buffer,
                layout,
            );
            active.insert(key);
            let group = if let Some(group) = pass.groups.get(&key) {
                *group
            } else {
                let view = |id: Option<TextureAssetId>| {
                    id.and_then(|id| self.textures.get(&id))
                        .map_or(fallback, |texture| texture.view)
                };
                let group = create_draw_resource_set(
                    device,
                    DrawBindingResources {
                        sampled,
                        shadow: None,
                        bind_group_layout: layout,
                        mesh,
                        draw_buffer: self.draw_buffer,
                        draw_capacity: self.draw_capacity,
                        instance_buffer: self.instance_buffer,
                        instance_count: self.instance_capacity,
                        light_buffer: self.light_buffer,
                        light_capacity: self.light_capacity,
                        albedo_view: view(texture_ids[0]),
                        normal_texture_view: view(texture_ids[1]),
                        occlusion_view: view(texture_ids[2]),
                        metallic_roughness_view: view(texture_ids[3]),
                        material_sampler: self
                            .sampler
                            .ok_or_else(|| anyhow!("scene sampler missing"))?,
                        frame_buffer: pass.frame,
                        visible_instances: Some((
                            pass.culling.visible_instances,
                            pass.culling.instance_capacity as u64 * 4,
                        )),
                        draw_slots: self.draw_slot_binding().0,
                        draw_slot_capacity: self.draw_slot_binding().1,
                    },
                )?;
                pass.groups.insert(key, group);
                group
            };
            groups.push(Some(group));
        }
        let stale = pass
            .groups
            .keys()
            .filter(|key| !active.contains(key))
            .copied()
            .collect::<Vec<_>>();
        for key in stale {
            if let Some(group) = pass.groups.remove(&key) {
                device.destroy_bind_group(group)?;
            }
        }
        // The skipped blend positions are never read: shadow draw encoding
        // excludes them before indexing this vector. Fill with a caster group
        // if available to preserve the fixed RenderCommand batch indexing.
        // All-blended scenes correctly return an empty binding list because
        // no shadow draw can dereference it.
        let Some(first_caster) = groups.iter().flatten().copied().next() else {
            return Ok(Vec::new());
        };
        Ok(groups.into_iter().map(|group| group.unwrap_or(first_caster)).collect())
    }
}

/// Keep touching and invalid bounds, exactly as the GPU's disjoint test.
fn shadow_volume_overlaps(draw: Aabb, caster: Aabb) -> bool {
    !(draw.max.x < caster.min.x || draw.min.x > caster.max.x
        || draw.max.y < caster.min.y || draw.min.y > caster.max.y
        || draw.max.z < caster.min.z || draw.min.z > caster.max.z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vec3;

    #[test]
    fn shadow_volume_keeps_upstream_and_touching_casters() {
        let region = Aabb::new(Vec3::ZERO, Vec3::new(12., 8., 8.)).unwrap();
        let touching = Aabb::new(Vec3::new(12., 1., 1.), Vec3::new(15., 3., 3.)).unwrap();
        let outside = Aabb::new(Vec3::new(12.01, 1., 1.), Vec3::new(15., 3., 3.)).unwrap();
        let crossing = Aabb::new(Vec3::new(-8., 1., 1.), Vec3::new(1., 3., 3.)).unwrap();
        assert!(shadow_volume_overlaps(touching, region));
        assert!(shadow_volume_overlaps(crossing, region));
        assert!(!shadow_volume_overlaps(outside, region));
    }
}
