//! Owner-thread memory accounting and scroll tile budget policy.
use super::*;
use crate::{
    BufferMemoryProfile, DeviceMemoryProfile, MemoryBudgetProfile, MemoryUsage,
    RendererMemoryProfile,
};
use gfx_core::{
    DeviceMemoryBudget, DiagnosticsDevice, MemoryAccounting, MemoryBudget, ResourceStats,
};
use std::time::Duration;

pub(super) const MAX_SCROLL_TILE_BYTES: u64 = 64 * 1024 * 1024;
const SCROLL_TILE_BUDGET_STEP: u64 = 4 * 1024 * 1024;
const SCROLL_TILE_BUDGET_INTERVAL: Duration = Duration::from_secs(1);

fn scroll_tile_budget(local: MemoryBudget, tile_bytes: u64, previous: u64) -> u64 {
    // Keep a portion of the driver budget free for ordinary rendering
    // allocations and other windows. Usage already includes resident tiles.
    let headroom_reserve = (local.budget_bytes / 16).min(MAX_SCROLL_TILE_BYTES);
    let other_usage = local.usage_bytes.saturating_sub(tile_bytes);
    let available = local
        .budget_bytes
        .saturating_sub(headroom_reserve)
        .saturating_sub(other_usage);
    let rounded = available / SCROLL_TILE_BUDGET_STEP * SCROLL_TILE_BUDGET_STEP;
    let target = rounded.min(MAX_SCROLL_TILE_BYTES);
    if target < previous || rounded > previous.saturating_add(SCROLL_TILE_BUDGET_STEP) {
        target
    } else {
        previous
    }
}

#[cfg(test)]
#[test]
fn scroll_tile_budget_releases_pressure_and_recovers_with_headroom() {
    let mib = 1024 * 1024;
    let local = |usage| MemoryBudget {
        budget_bytes: 1024 * mib,
        usage_bytes: usage * mib,
    };
    assert_eq!(scroll_tile_budget(local(960), 32 * mib, MAX_SCROLL_TILE_BYTES), 32 * mib);
    assert_eq!(scroll_tile_budget(local(956), 32 * mib, 32 * mib), 32 * mib);
    assert_eq!(scroll_tile_budget(local(952), 32 * mib, 32 * mib), 40 * mib);
    assert_eq!(scroll_tile_budget(local(1040), 32 * mib, 40 * mib), 0);
    assert_eq!(scroll_tile_budget(local(512), 0, 0), MAX_SCROLL_TILE_BYTES);
}

impl NovaBackend {
    pub(super) fn compact_memory(&mut self) -> gfx_core::Result<gfx_core::MemoryCompactReport> {
        #[allow(unreachable_patterns)]
        match self {
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => device.compact_memory(),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => device.compact_memory(),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => device.compact_memory(),
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => device.compact_memory(),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => device.compact_memory(),
            _ => Ok(Default::default()),
        }
    }
    fn memory_diagnostics(&self) -> (ResourceStats, gfx_core::Result<Option<DeviceMemoryBudget>>) {
        #[allow(unreachable_patterns)]
        match self {
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            Self::Dx11(device) => (device.resource_stats(), device.memory_budget()),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            Self::Dx12(device) => (device.resource_stats(), device.memory_budget()),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            Self::Vulkan(device) => (device.resource_stats(), device.memory_budget()),
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            Self::OpenGl(device) => (device.resource_stats(), device.memory_budget()),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            Self::Metal(device) => (device.resource_stats(), device.memory_budget()),
            _ => (ResourceStats::default(), Ok(None)),
        }
    }
}

fn budget_profile(budget: MemoryBudget) -> MemoryBudgetProfile {
    MemoryBudgetProfile {
        usage_bytes: budget.usage_bytes,
        budget_bytes: budget.budget_bytes,
        headroom_bytes: budget.headroom_bytes(),
        over_budget_bytes: budget.over_budget_bytes(),
        utilization_percent: budget.utilization(),
    }
}

impl FrameResourceBuffers {
    fn memory_capacities(self) -> [usize; 12] {
        [
            GLOBAL_UPLOAD_BYTES,
            TEXT_RASTER_UPLOAD_BYTES,
            self.quad_capacity * PACKED_QUAD_BYTES,
            self.shadow_capacity * PACKED_SHADOW_BYTES,
            self.path_rasterization_vertex_capacity * PACKED_PATH_RASTERIZATION_VERTEX_BYTES,
            self.path_sprite_capacity * PACKED_PATH_SPRITE_BYTES,
            self.mono_sprite_capacity * PACKED_MONO_SPRITE_BYTES,
            self.poly_sprite_capacity * PACKED_POLY_SPRITE_BYTES,
            self.underline_capacity * PACKED_UNDERLINE_BYTES,
            self.backdrop_blur_pass_capacity * BACKDROP_BLUR_PASS_BYTES,
            self.backdrop_blur_capacity * PACKED_BACKDROP_BLUR_BYTES,
            self.animation_value_capacity * PACKED_ANIMATION_VALUE_BYTES,
        ]
    }
}

impl NovaRenderer {
    pub(super) fn update_scroll_tile_budget<D: gfx_core::ResourceDevice + DiagnosticsDevice>(
        &mut self,
        device: &mut D,
    ) -> gfx_core::Result<()> {
        let previous = self.raster_tiles.budget();
        let resident = self.raster_tiles.bytes();
        let mut target = previous;
        let now = Instant::now();
        if self
            .scroll_tile_budget_sampled_at
            .is_none_or(|sampled| now.duration_since(sampled) >= SCROLL_TILE_BUDGET_INTERVAL)
        {
            self.scroll_tile_budget_sampled_at = Some(now);
            if let Ok(Some(budget)) = device.memory_budget()
                && let Some(local) = budget.local
            {
                target = scroll_tile_budget(local, resident, previous);
            }
        }
        if target != previous || resident > target {
            self.raster_tiles.resize_budget(device, target)?;
        }
        Ok(())
    }

    pub(super) fn sample_memory(&mut self, force: bool, render_error: Option<&anyhow::Error>) {
        if self.destroyed || (!force && !self.memory_profile.due()) {
            return;
        }
        let mut window = self.renderer_memory_profile();
        window.render_error = render_error.map(|error| format!("{error:#}"));
        let device = (force || self.memory_profile.device_due()).then(|| {
            let (stats, budget) = lock_backend(&self.backend).memory_diagnostics();
            let (budget, budget_error) = match budget {
                Ok(budget) => (budget.unwrap_or_default(), None),
                Err(error) => (DeviceMemoryBudget::default(), Some(error.to_string())),
            };
            let available = stats.memory_accounting != MemoryAccounting::Unavailable;
            DeviceMemoryProfile {
                binding_mirror_bytes: stats.binding_mirror_bytes,
                backend: self.backend_info.label().to_string(),
                adapter_name: self.backend_info.adapter_name().to_string(),
                accounting: match stats.memory_accounting {
                    MemoryAccounting::Unavailable => "unavailable",
                    MemoryAccounting::ResourceSizes => "resource-sizes",
                    MemoryAccounting::Allocator => "allocator",
                }
                .to_string(),
                allocated_bytes: available.then_some(stats.allocated_bytes),
                reserved_bytes: available.then_some(stats.reserved_bytes),
                cpu_shadow_bytes: stats.cpu_shadow_bytes,
                upload_ring: MemoryUsage {
                    used_bytes: stats.upload_used_bytes,
                    capacity_bytes: stats.upload_capacity_bytes,
                },
                local_budget: budget.local.map(budget_profile),
                non_local_budget: budget.non_local.map(budget_profile),
                budget_error,
                ..DeviceMemoryProfile::default()
            }
        });
        self.memory_profile.publish(window, device);
    }

    pub(super) fn buffer_memory_profile(&self) -> Vec<BufferMemoryProfile> {
        let upload = &self.frame_upload;
        let streams = [
            ("globals", upload.globals.len(), upload.globals.capacity()),
            (
                "text-raster",
                upload.text_raster_params.len(),
                upload.text_raster_params.capacity(),
            ),
            ("quads", upload.quads.owned_len(), upload.quads.capacity()),
            ("shadows", upload.shadows.len(), upload.shadows.capacity()),
            (
                "path-vertices",
                upload.path_rasterization_vertices.len(),
                upload.path_rasterization_vertices.capacity(),
            ),
            (
                "path-sprites",
                upload.path_sprites.len(),
                upload.path_sprites.capacity(),
            ),
            (
                "mono-sprites",
                upload.mono_sprites.len(),
                upload.mono_sprites.capacity(),
            ),
            (
                "poly-sprites",
                upload.poly_sprites.len(),
                upload.poly_sprites.capacity(),
            ),
            (
                "underlines",
                upload.underlines.len(),
                upload.underlines.capacity(),
            ),
            (
                "blur-passes",
                upload.backdrop_blur_passes.len(),
                upload.backdrop_blur_passes.capacity(),
            ),
            (
                "blur-records",
                upload.backdrop_blurs.len(),
                upload.backdrop_blurs.capacity(),
            ),
            (
                "animation-values",
                upload.gpu_indexed_animation_values.len(),
                upload.gpu_indexed_animation_values.capacity(),
            ),
        ];
        let mut gpu_capacities = [0_u64; 12];
        let mut seen = FxHashSet::default();
        for slot in &self.frame_resources {
            for ((total, bytes), buffer) in gpu_capacities
                .iter_mut()
                .zip(slot.buffers.memory_capacities())
                .zip(slot.buffers.ids())
            {
                if seen.insert(buffer) {
                    *total = total.saturating_add(bytes as u64);
                }
            }
        }
        streams
            .into_iter()
            .zip(gpu_capacities)
            .enumerate()
            .map(
                |(index, ((name, used, capacity), gpu_capacity_bytes))| BufferMemoryProfile {
                    name: name.to_string(),
                    cpu: MemoryUsage {
                        used_bytes: used as u64,
                        capacity_bytes: capacity as u64,
                    },
                    gpu_capacity_bytes,
                    gpu_slot_capacity_bytes: self
                        .frame_resources
                        .iter()
                        .map(|slot| slot.buffers.memory_capacities()[index] as u64)
                        .collect(),
                },
            )
            .collect()
    }

    fn renderer_memory_profile(&self) -> RendererMemoryProfile {
        let upload = &self.frame_upload;
        let cpu_retained_chunks =
            upload.retained_chunk_memory(&self.retained_upload.retained_chunks);
        let (cpu_atlas_upload, atlas_live_keys, atlas_tile_bytes) = self.atlas.memory_profile();
        let mut profile = RendererMemoryProfile {
            frame_slots: self.frame_resources.len(),
            submitted_frames: self.submitted_frames,
            buffers: self.buffer_memory_profile(),
            cpu_retained_chunks,
            cpu_path_cache_bytes: upload.path_rasterization_cache.payload_bytes(),
            cpu_frame_capacity_bytes: upload
                .retained_byte_capacity(&self.retained_upload.retained_chunks)
                as u64,
            cpu_atlas_upload,
            atlas_live_keys,
            atlas_pages: self.gpu_atlas_textures.len(),
            atlas_tile_bytes,
            depth_bytes: u64::from(self.current_size.width)
                * u64::from(self.current_size.height)
                * 4,
            path_target_bytes: u64::from(self.path_texture_size.width())
                * u64::from(self.path_texture_size.height())
                * 4,
            blur_target_bytes: self
                .filters
                .targets
                .as_ref()
                .map_or(0, BackdropBlurTargets::byte_size),
            root_color_bytes: self.root_color.target.as_ref().map_or(0, |root| root.target.byte_size),
            scroll_tile_bytes: self.raster_tiles.bytes(),
            scroll_cpu_root_capacity_bytes: self.scroll_outside_root.as_ref()
                .map_or(0, |root| root.cpu_capacity_bytes()),
            scroll_cpu_slot_capacity_bytes: self.scroll_composite_slots.iter()
                .map(|slot| slot.cpu_capacity_bytes()).fold(0u64, u64::saturating_add)
                .saturating_add((self.scroll_composite_slots.capacity() as u64)
                    .saturating_mul(std::mem::size_of::<scroll_raster::CompositeSlot>() as u64)),
            scroll_cpu_inflight_capacity_bytes: self.scroll_raster_resources.iter()
                .map(|(_, resources)| resources.cpu_capacity_bytes()).fold(0u64, u64::saturating_add)
                .saturating_add((self.scroll_raster_resources.capacity() as u64)
                    .saturating_mul(std::mem::size_of::<(SubmissionId, scroll_raster::Resources)>() as u64)),
            scroll_resident_buffer_bytes: self.scroll_composite_slots.iter()
                .map(|slot| slot.gpu_bytes()).fold(0u64, u64::saturating_add),
            scroll_inflight_bytes: self.scroll_raster_resources.iter()
                .map(|(_, resources)| resources.gpu_bytes()).fold(0u64, u64::saturating_add),
            pending_offscreen_bytes: self.pending_offscreen_targets.as_ref()
                .map_or(0, |targets| targets.byte_size())
                .saturating_add(self.retired_offscreen_targets.iter()
                    .map(|entry| entry.targets.byte_size()).sum::<u64>()),
            ..RendererMemoryProfile::default()
        };
        for (id, texture) in &self.gpu_atlas_textures {
            let bytes = texture.size.width.0.max(0) as u64
                * texture.size.height.0.max(0) as u64
                * atlas_bytes_per_pixel(id.kind) as u64;
            let category = match id.kind {
                AtlasTextureKind::Monochrome => &mut profile.atlas_monochrome_bytes,
                AtlasTextureKind::Subpixel => &mut profile.atlas_subpixel_bytes,
                AtlasTextureKind::Bgra | AtlasTextureKind::Rgba => &mut profile.atlas_color_bytes,
            };
            *category = category.saturating_add(bytes);
        }
        profile
    }
}
