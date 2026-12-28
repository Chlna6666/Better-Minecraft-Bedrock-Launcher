//! Material-aware shadow draws share the scene's resident geometry and draw tables.
use super::*;
use super::super::culling::ShadowOutput;
use crate::{VoxelIllumination, VoxelShading};
use gpui::RendererExtensionContext;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShadowCommandKey {
    geometry: u64,
    runs: Option<u64>,
    pipeline: u64,
}

pub(super) struct LightPass {
    frame: BufferId,
    culling: ShadowCull,
    groups: HashMap<(DrawResourceKey, BufferId, BufferId, BufferId, BufferId, BindGroupLayoutId), (BindGroupId, bool)>,
    cached: Option<(ShadowCommandKey, Option<Aabb>, Arc<[RenderCommand]>)>,
    visible: Option<(Aabb, Arc<[RenderCommand]>)>,
    plan: Option<Arc<gfx_core::DrawRunPlan>>,
}

enum ShadowCull {
    Shared(ShadowOutput),
    // A CPU-culled main view has no resident culling inputs to borrow.
    Standalone(Box<CullResources>),
}

impl ShadowCull {
    fn bindings(&self) -> (BufferId, BufferId, usize) {
        match self {
            Self::Shared(c) => (c.arguments, c.visible_instances, c.instance_capacity),
            Self::Standalone(c) => (c.arguments, c.visible_instances, c.instance_capacity),
        }
    }
}

impl LightPass {
    pub(super) fn destroy(self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        for (group, _) in self.groups.into_values() {
            device.destroy_bind_group(group)?;
        }
        match self.culling {
            ShadowCull::Shared(output) => output.destroy(device)?,
            ShadowCull::Standalone(culling) => culling.destroy(device)?,
        }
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
    ) -> gpui::Result<(Arc<[RenderCommand]>, Option<Arc<gfx_core::DrawRunPlan>>)> {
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
        let replace = self.light_pass[cascade].as_ref().is_some_and(|pass| {
            match (&pass.culling, &self.culling) {
                (ShadowCull::Shared(output), Some(scene)) => !output.fits(scene),
                (ShadowCull::Standalone(_), None) => false,
                _ => true,
            }
        });
        if replace && let Some(old) = self.light_pass[cascade].take() {
            old.destroy(device)?;
        }
        if self.light_pass[cascade].is_none() {
            let frame = device.create_buffer(&BufferDescriptor {
                label: Some("gpui_3d shadow frame".into()),
                size: FRAME_PARAMS_STRIDE as u64,
                usage: BufferUsage::UNIFORM | BufferUsage::COPY_DST,
                memory_location: gfx_core::MemoryLocation::GpuOnly,
            })?;
            let culling = match &self.culling {
                Some(scene) => ShadowOutput::create(device, scene).map(ShadowCull::Shared),
                None => CullResources::create(
                    device, &self.prepared.draws, &self.batches, self.backend, Some(&self.meshes),
                ).map(|culling| ShadowCull::Standalone(Box::new(culling))),
            };
            let culling = match culling {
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
                plan: None,
            });
        }
        let mut pass = self.light_pass[cascade]
            .take().ok_or_else(|| anyhow!("shadow cascade pass missing"))?;
        let result = (|| {
            device.write_buffer(pass.frame, 0, &bytes)?;
            // Only the group membership is shared. Cascades still test all
            // casters, even those entirely outside the camera frustum.
            let packed = self.culling.as_ref().and_then(|culling| {
                let shader = renderer.generated_runs_shader?;
                let rows = self.generated_runs.shadow_rows(self.command_revision, culling.arguments)?;
                Some((shader, rows))
            });
            let key = ShadowCommandKey {
                runs: packed.map(|_| self.generated_runs.opaque_revision),
                geometry: self.shadow_geometry_revision,
                pipeline: renderer.pipeline_revision,
            };
            let prune = packed.is_none() && self.backend == BackendKind::Dx11
                && self.prepared.draws.len() >= 4096
                && self.generated_singleton_command_count().is_some();
            let unchanged = pass.cached.as_ref().is_some_and(|(previous, coverage, _)| {
                *previous == key && coverage.is_none_or(|bounds| {
                    prune && bounds.min.min(caster_bounds.min) == bounds.min
                        && bounds.max.max(caster_bounds.max) == bounds.max
                })
            });
            if !unchanged {
                // Only refresh the per-cascade cull input and geometry
                // bindings when their source revision actually changes.
                pass.cached = None;
                pass.plan = None;
                pass.visible = None;
                if let ShadowCull::Standalone(culling) = &mut pass.culling {
                    culling.update(
                        device, &self.prepared.draws, &self.batches, Some(&self.meshes),
                    )?;
                }
            }
            // Generated face counts and the vertex shader both address the
            // main physical slots. A separately planned slot map can diverge
            // after a streamed insertion, removal or delayed retirement.
            let (culling, output) = match &mut pass.culling {
                ShadowCull::Shared(output) => (
                    self.culling.as_mut().expect("shared scene inputs"), Some(&*output),
                ),
                ShadowCull::Standalone(own) => (own.as_mut(), None),
            };
            culling.dispatch_shadow_optimized(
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
                output,
            )?;
            if let Some((shader, (bytes, opaque_bytes))) = packed
                && opaque_bytes > 16
            {
                culling.pack_runs(device, shader, bytes, opaque_bytes, output)?;
            }
            if let Some((_, _, commands)) = &pass.cached {
                if packed.is_some() {
                    return Ok((commands.clone(), pass.plan.clone()));
                }
                return Ok((self.filter_shadow_commands(&mut pass.visible, caster_bounds, Arc::clone(commands)), None));
            }
            // Cull before resolving native resources. Keep a small margin for
            // camera translation and recheck exact bounds on every reuse.
            let coverage = prune.then(|| {
                let margin = crate::Vec3::new(16., 16., 16.);
                Aabb { min: caster_bounds.min - margin, max: caster_bounds.max + margin }
            });
            let mut commands = Vec::new();
            if let Some(groups) = self.shadow_bindings(device, renderer, &mut pass, coverage, packed.is_some(), &mut commands)? {
                self.append_pass_steps(
                    renderer,
                    true,
                    &mut commands,
                    Some((&groups, pass.culling.bindings().0)),
                    true,
                    crate::ScreenTransparency::Transmission,
                )?;
            }
            // Shadow casters are opaque or alpha-tested. Group identical
            // geometry pages/PSOs without touching any transparent order.
            if (self.backend == BackendKind::Vulkan || prune)
                && let Some(grouped) = super::super::renderer::group_indirect_commands(&commands, None, None)
            {
                commands = grouped;
            }
            let commands: Arc<[RenderCommand]> = commands.into();
            if packed.is_some() {
                pass.plan = self.generated_runs.shadow_plan(
                    &commands, super::super::command_runs::compact_limit(device),
                )?;
            }
            pass.cached = Some((key, coverage, Arc::clone(&commands)));
            if packed.is_some() {
                Ok((commands, pass.plan.clone()))
            } else {
                Ok((self.filter_shadow_commands(&mut pass.visible, caster_bounds, commands), None))
            }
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
        let count = commands.len();
        let filtered: Arc<[RenderCommand]> = commands.iter().filter(|command| {
            let RenderCommand::DrawIndirect(draw) = command else { return true };
            let index = (draw.offset / ARGUMENT_STRIDE) as usize;
            shadow_volume_overlaps(self.prepared.draws[index].bounds, caster_bounds)
        }).cloned().collect();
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
        coverage: Option<Aabb>,
        packed: bool,
        commands: &mut Vec<RenderCommand>,
    ) -> gpui::Result<Option<Vec<Option<BindGroupId>>>> {
        let fallback = renderer.fallback_texture_view()?;
        let sampled = self.sampled_snapshot(renderer).is_some()
            || self.sampled_textures.as_ref().is_some_and(|table| table.banked());
        let layout = renderer.draw_bind_group_layout(sampled)?;
        // Pruned captures have a verified generated singleton layout. Emit
        // each caster as soon as its binding is known instead of scanning
        // all batches and probing the mesh table a second time per cascade.
        let mut groups = (!packed && (coverage.is_none() || sampled))
            .then(|| vec![None; self.batches.len()]);
        let (arguments, visible_instances, capacity) = pass.culling.bindings();
        for (_, active) in pass.groups.values_mut() {
            *active = false;
        }
        let count = if packed { self.generated_runs.casters.len() } else { self.batches.len() };
        let visible_bytes = if packed {
            self.culling.as_ref().expect("shared culling").visible_bytes()
        } else {
            capacity as u64 * 4
        };
        for i in 0..count {
            let index = if packed { self.generated_runs.casters[i] } else { i };
            let batch = &self.batches[index];
            let draw = &self.prepared.draws[batch.first_instance];
            if draw.material.alpha_mode == AlphaMode::Blend
                || coverage.is_some_and(|bounds| !shadow_volume_overlaps(draw.bounds, bounds))
            {
                continue;
            }
            let mut key = self.draw_resource_keys[index];
            key.visible_instances = Some(visible_instances);
            key.shadow = None;
            let array = key.layers.map(|views| views[0]);
            key.layers = array.map(|view| [view; 3]);
            // The shadow fragment only reads a texture for masked albedo.
            // Share caster bindings across opaque materials on the same
            // geometry page; color-pass PBR resources cannot affect depth.
            key.albedo_id = if !sampled && array.is_none() && draw.material.alpha_mode == AlphaMode::Mask {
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
            let group = if let Some((group, active)) = pass.groups.get_mut(&key) {
                *active = true;
                *group
            } else {
                let mesh = &self.meshes[&mesh_key(draw, true)];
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
                        albedo_view: array.unwrap_or_else(|| view(texture_ids[0])),
                        normal_texture_view: view(texture_ids[1]),
                        occlusion_view: view(texture_ids[2]),
                        metallic_roughness_view: view(texture_ids[3]),
                        material_sampler: self
                            .sampler
                            .ok_or_else(|| anyhow!("scene sampler missing"))?,
                        frame_buffer: pass.frame,
                        visible_instances: Some((visible_instances, visible_bytes)),
                        draw_slots: self.draw_slot_binding().0,
                        draw_slot_capacity: self.draw_slot_binding().1,
                    },
                )?;
                pass.groups.insert(key, (group, true));
                group
            };
            if let Some(groups) = &mut groups {
                groups[index] = Some(group);
            } else if packed {
                commands.push(self.generated_runs.shadow_command(
                    i, renderer.generated_pipeline(draw.material.alpha_mode, draw.raster_front_face())?,
                    group, arguments,
                ));
            } else {
                commands.push(RenderCommand::DrawIndirect(DrawIndirectCommand {
                    pipeline: renderer.generated_pipeline(draw.material.alpha_mode, draw.raster_front_face())?,
                    bind_groups: bind_group_list(std::iter::once(group)),
                    arguments,
                    offset: self.draw_addresses[index].arguments_offset,
                    scissor: None,
                }));
            }
        }
        let stale = pass
            .groups
            .iter()
            .filter_map(|(key, (_, active))| (!active).then_some(*key))
            .collect::<Vec<_>>();
        for key in stale {
            if let Some((group, _)) = pass.groups.remove(&key) {
                device.destroy_bind_group(group)?;
            }
        }
        Ok(groups)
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
