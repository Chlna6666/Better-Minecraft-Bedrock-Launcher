//! Homogeneous mip chains for GPU-generated geometry. A layer is immutable
//! until the scene's existing GPU-idle retirement point. Bindings reference
//! whole pages, so recycling a layer never invalidates a cached bind group.
use super::*;
use crate::{TextureAsset, TextureColorSpace};
use gfx_core::{
    Extent2d, Format, MemoryLocation, Origin2d, TextureArrayLayerUpload,
    TextureArrayLayerWriteDescriptor, TextureDataLayout, TextureDescriptor, TextureDimension,
    TextureId, TextureUsage, TextureViewDescriptor, TextureViewId,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    size: Extent2d,
    levels: u32,
    format: Format,
}

struct Page {
    shape: Shape,
    texture: TextureId,
    view: TextureViewId,
    free: Vec<u32>,
}

#[derive(Default)]
pub(super) struct TextureLayers {
    pages: Vec<Page>,
    locations: HashMap<TextureAssetId, (usize, u32)>,
    retired: Vec<(usize, u32)>,
}

impl TextureLayers {
    fn allocate(&mut self, device: &mut dyn ExtensionDevice, shape: Shape) -> gpui::Result<usize> {
        let texels = u64::from(shape.size.width()) * u64::from(shape.size.height());
        // Limit unused space for large resource packs. Small tiles can share
        // a page even when the view streams in hundreds of distinct materials.
        let budget = if texels > 1024 { 1024 * 1024 } else { 4 * 1024 * 1024 };
        let layers = (budget / (texels * 6)).clamp(1, 1024) as u32;
        let layers = layers.min(device.texture_array_capabilities().max_array_layers);
        let texture = device.create_texture(&TextureDescriptor {
            label: Some("gpui_3d material layers".into()),
            size: shape.size,
            mip_level_count: shape.levels,
            format: shape.format,
            usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
            memory_location: MemoryLocation::GpuOnly,
            dimension: TextureDimension::D2Array { layers },
            sample_count: 1,
        })?;
        let view = match device.create_texture_view(&TextureViewDescriptor {
            label: None,
            texture,
            base_mip_level: 0,
            mip_level_count: shape.levels,
            format: shape.format,
        }) {
            Ok(view) => view,
            Err(error) => {
                device.destroy_texture(texture)?;
                return Err(error.into());
            }
        };
        let index = self.pages.len();
        self.pages.push(Page {
            shape,
            texture,
            view,
            free: (0..layers).rev().collect(),
        });
        Ok(index)
    }

    pub(super) fn contains(&self, id: TextureAssetId) -> bool {
        self.locations.contains_key(&id)
    }

    pub(super) fn upload(
        &mut self,
        device: &mut dyn ExtensionDevice,
        assets: HashMap<TextureAssetId, &TextureAsset>,
    ) -> gpui::Result<()> {
        if assets.is_empty() {
            return Ok(());
        }
        let mut reserved = Vec::with_capacity(assets.len());
        let result = (|| -> gpui::Result<()> {
            let mut writes = Vec::new();
            for (id, asset) in assets {
                let shape = Shape {
                    size: Extent2d::new(asset.width(), asset.height())?,
                    levels: asset.mip_level_count(),
                    format: match asset.color_space() {
                        TextureColorSpace::Srgb => Format::Rgba8UnormSrgb,
                        TextureColorSpace::Linear => Format::Rgba8Unorm,
                    },
                };
                let index = match self
                    .pages
                    .iter()
                    .position(|p| p.shape == shape && !p.free.is_empty())
                {
                    Some(i) => i,
                    None => self.allocate(device, shape)?,
                };
                let page = &mut self.pages[index];
                let layer = *page.free.last().context("material page is full")?;
                for mip_level in 0..shape.levels {
                    let (w, h) = asset
                        .mip_extent(mip_level)
                        .context("missing material mip level")?;
                    writes.push((
                        TextureArrayLayerWriteDescriptor {
                            texture: page.texture,
                            upload: TextureArrayLayerUpload {
                                layer,
                                mip_level,
                                origin: Origin2d { x: 0, y: 0 },
                                extent: Extent2d::new(w, h)?,
                                layout: TextureDataLayout::new(0, w * 4, h)?,
                            },
                        },
                        asset
                            .mip_pixels(mip_level)
                            .context("missing material mip pixels")?,
                    ));
                }
                page.free.pop();
                reserved.push((id, (index, layer)));
            }
            device.write_texture_array_batch(&writes)?;
            Ok(())
        })();
        // These slots have never been referenced by a draw. On failure
        // ordered retries may safely overwrite any partially staged mips.
        if result.is_ok() {
            self.locations.extend(reserved);
        } else {
            for (_, (index, layer)) in reserved {
                self.pages[index].free.push(layer);
            }
        }
        result
    }

    pub(super) fn ensure_binding(&mut self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        // Untextured generated draws still require a typed array SRV. Their
        // texture flags suppress all samples, including optional PBR channels.
        if self.pages.is_empty() {
            self.allocate(
                device,
                Shape {
                    size: Extent2d::new(1, 1)?,
                    levels: 1,
                    format: Format::Rgba8Unorm,
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn indices(&self, draw: &PreparedDraw) -> [u32; 4] {
        let layer = |id: Option<TextureAssetId>| {
            id.and_then(|id| self.locations.get(&id)).map_or(0, |p| p.1)
        };
        [
            layer(draw.material.albedo_texture),
            layer(draw.material.normal_texture),
            0,
            layer(draw.material.metallic_roughness_texture),
        ]
    }

    pub(super) fn views(&self, draw: &PreparedDraw) -> Option<[TextureViewId; 3]> {
        if self.pages.is_empty() || draw.mesh.gpu_voxels().is_none() {
            return None;
        }
        let view =
            |id: Option<TextureAssetId>| self.pages[id.map_or(0, |id| self.locations[&id].0)].view;
        Some([
            view(draw.material.albedo_texture),
            view(draw.material.normal_texture),
            view(draw.material.metallic_roughness_texture),
        ])
    }

    pub(super) fn retain(&mut self, active: &HashSet<TextureAssetId>) {
        self.locations.retain(|id, &mut location| {
            if active.contains(id) {
                true
            } else {
                self.retired.push(location);
                false
            }
        });
    }

    pub(super) fn retire(&mut self, id: TextureAssetId) {
        if let Some(location) = self.locations.remove(&id) {
            self.retired.push(location);
        }
    }

    pub(super) fn has_retired(&self) -> bool {
        !self.retired.is_empty()
    }

    pub(super) fn idle(&mut self) {
        for (page, layer) in self.retired.drain(..) {
            self.pages[page].free.push(layer);
        }
    }

    pub(super) fn destroy(&mut self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        for page in self.pages.drain(..) {
            device.destroy_texture_view(page.view)?;
            device.destroy_texture(page.texture)?;
        }
        Ok(())
    }
}
