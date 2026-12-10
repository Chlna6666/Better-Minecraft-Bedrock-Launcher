use std::{borrow::Cow, ops};

use anyhow::Result;

use crate::{
    Bounds, DevicePixels, ImageId, ImagePixelFormat, RenderGlyphParams, RenderImageParams,
    RenderSvgParams, Rgba, Size,
};

#[derive(PartialEq, Eq, Hash, Clone)]
#[doc(hidden)]
pub enum AtlasKey {
    Glyph(RenderGlyphParams),
    Svg(RenderSvgParams),
    Image(RenderImageParams),
}

impl AtlasKey {
    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub(crate) fn texture_kind(&self) -> AtlasTextureKind {
        match self {
            AtlasKey::Glyph(params) => {
                if params.is_emoji {
                    AtlasTextureKind::Bgra
                } else if cfg!(target_os = "windows") && !params.grayscale_antialiasing {
                    AtlasTextureKind::Subpixel
                } else {
                    AtlasTextureKind::Monochrome
                }
            }
            AtlasKey::Svg(_) => AtlasTextureKind::Monochrome,
            AtlasKey::Image(params) => match params.pixel_format {
                ImagePixelFormat::Bgra8 => AtlasTextureKind::Bgra,
                ImagePixelFormat::Rgba8 => AtlasTextureKind::Rgba,
            },
        }
    }
}

impl From<RenderGlyphParams> for AtlasKey {
    fn from(params: RenderGlyphParams) -> Self {
        Self::Glyph(params)
    }
}

impl From<RenderSvgParams> for AtlasKey {
    fn from(params: RenderSvgParams) -> Self {
        Self::Svg(params)
    }
}

impl From<RenderImageParams> for AtlasKey {
    fn from(params: RenderImageParams) -> Self {
        Self::Image(params)
    }
}

#[doc(hidden)]
pub trait PlatformAtlas: Send + Sync {
    /// Ensures a tile exists for an owned key.
    ///
    /// Taking ownership lets hot miss paths insert the same key into backend maps without
    /// cloning a freshly constructed glyph/SVG/image key.
    fn ensure_tile_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>>;

    fn refresh_tile_with<'a>(
        &self,
        key: &AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        let Some((size, bytes)) = build()? else {
            return Ok(None);
        };
        let bytes = bytes.into_owned();
        self.remove(key);
        self.ensure_tile_with(key.clone(), &mut || {
            Ok(Some((size, Cow::Borrowed(bytes.as_slice()))))
        })
    }

    fn ensure_glyph_with(
        &self,
        params: &RenderGlyphParams,
        build: &mut dyn FnMut() -> Result<GlyphRasterization>,
    ) -> Result<Option<AtlasTile>> {
        self.ensure_tile_with(params.clone().into(), &mut || match build()? {
            GlyphRasterization::Bitmap { size, bytes } => Ok(Some((size, Cow::Owned(bytes)))),
            GlyphRasterization::ColorLayers { fallback, .. } => {
                Ok(Some((fallback.size, Cow::Owned(fallback.bytes))))
            }
        })
    }

    /// Ensures glyphs in input order. Backends may publish several allocations
    /// together, but must preserve their normal invalidation and fallback rules.
    /// The builder receives the index in `params` and may be called out of order.
    fn ensure_glyphs_with(
        &self,
        params: &[RenderGlyphParams],
        build: &mut dyn FnMut(usize, &RenderGlyphParams) -> Result<GlyphRasterization>,
    ) -> Result<Vec<Option<AtlasTile>>> {
        params.iter().enumerate().map(|(index, params)| {
            self.ensure_glyph_with(params, &mut || build(index, params))
        }).collect()
    }

    /// Whether independent glyph requests may be prepared on background workers.
    fn supports_parallel_glyphs(&self) -> bool {
        false
    }

    /// Looks up resident glyphs in request order, without invoking a builder.
    /// A missing input slot must produce a missing output slot.
    fn lookup_glyphs(
        &self,
        params: &[Option<&RenderGlyphParams>],
        output: &mut [Option<AtlasTile>],
    ) {
        assert_eq!(params.len(), output.len());
        output.fill(None);
    }

    fn clear_glyphs(&self);
    fn remove(&self, key: &AtlasKey);

    /// Removes every atlas tile owned by one decoded image.
    ///
    /// Backends that do not retain image tiles may keep the default no-op. Atlas-backed
    /// renderers should queue the tiles for GPU-safe retirement instead of keeping them alive
    /// after the last image owner disappears.
    fn remove_image(&self, _image_id: ImageId) {}
}

#[doc(hidden)]
pub struct GlyphBitmap {
    pub size: Size<DevicePixels>,
    pub bytes: Vec<u8>,
}

#[doc(hidden)]
pub struct ColorGlyphLayer {
    pub bounds: Bounds<DevicePixels>,
    pub color: Rgba,
    pub alpha: Vec<u8>,
}

#[doc(hidden)]
pub enum GlyphRasterization {
    Bitmap {
        size: Size<DevicePixels>,
        bytes: Vec<u8>,
    },
    ColorLayers {
        size: Size<DevicePixels>,
        layers: Vec<ColorGlyphLayer>,
        fallback: GlyphBitmap,
    },
}

pub(crate) struct AtlasTextureList<T> {
    textures: Vec<Option<T>>,
    free_list: Vec<usize>,
}

impl<T> Default for AtlasTextureList<T> {
    fn default() -> Self {
        Self {
            textures: Vec::default(),
            free_list: Vec::default(),
        }
    }
}

impl<T> ops::Index<usize> for AtlasTextureList<T> {
    type Output = Option<T>;

    fn index(&self, index: usize) -> &Self::Output {
        &self.textures[index]
    }
}

impl<T> AtlasTextureList<T> {
    #[cfg(target_os = "macos")]
    pub(crate) fn insert_with(&mut self, create: impl FnOnce(usize) -> T) -> &mut T {
        let index = self.free_list.pop().unwrap_or(self.textures.len());
        let texture = create(index);
        if index == self.textures.len() {
            self.textures.push(Some(texture));
        } else {
            self.textures[index] = Some(texture);
        }
        self.textures[index].as_mut().expect("inserted atlas texture")
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.textures.get_mut(index)?.as_mut()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn remove_at(&mut self, index: usize) -> Option<T> {
        let texture = self.textures.get_mut(index)?.take()?;
        self.free_list.push(index);
        Some(texture)
    }

    #[allow(unused)]
    pub(crate) fn drain(&mut self) -> std::vec::Drain<'_, Option<T>> {
        self.free_list.clear();
        self.textures.drain(..)
    }

    #[allow(dead_code)]
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.textures.iter().flatten()
    }

    #[allow(dead_code)]
    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        self.textures.iter_mut().flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
#[doc(hidden)]
pub struct AtlasTile {
    pub(crate) texture_id: AtlasTextureId,
    pub(crate) tile_id: TileId,
    pub(crate) padding: u32,
    pub(crate) bounds: Bounds<DevicePixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
#[doc(hidden)]
pub struct AtlasTextureId {
    // We use u32 instead of usize for Metal Shader Language compatibility
    pub(crate) index: u32,
    pub(crate) kind: AtlasTextureKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[doc(hidden)]
pub enum AtlasTextureKind {
    Monochrome = 0,
    Bgra = 1,
    Rgba = 2,
    Subpixel = 3,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_atlas_key_uses_image_pixel_format() {
        let bgra_key = AtlasKey::Image(RenderImageParams {
            image_id: crate::ImageId(1),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Bgra8,
        });
        let rgba_key = AtlasKey::Image(RenderImageParams {
            image_id: crate::ImageId(1),
            frame_slot: 0,
            pixel_format: ImagePixelFormat::Rgba8,
        });

        assert!(bgra_key != rgba_key);
        assert_eq!(bgra_key.texture_kind(), AtlasTextureKind::Bgra);
        assert_eq!(rgba_key.texture_kind(), AtlasTextureKind::Rgba);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(C)]
#[doc(hidden)]
pub struct TileId(pub(crate) u32);

impl From<etagere::AllocId> for TileId {
    fn from(id: etagere::AllocId) -> Self {
        Self(id.serialize())
    }
}

impl From<TileId> for etagere::AllocId {
    fn from(id: TileId) -> Self {
        Self::deserialize(id.0)
    }
}
