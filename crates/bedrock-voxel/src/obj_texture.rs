//! Bounded source texture decoding and UV sampling for OBJ conversion.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use rayon::prelude::*;

#[cfg(test)]
use image::RgbaImage;
use image::{ImageReader, Limits};

use crate::{
    Result,
    block_image::{linear_srgb, srgb_linear},
    obj::ObjModel,
    validation,
};

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

/// CPU-side RGBA source that can be borrowed by both GPUI-3D and the voxelizer.
/// Decoded pixels are held in a single Arc allocation and are never decoded on
/// an animation frame or individually for each material slot.
#[derive(Clone, Debug)]
pub struct SourceTexture {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
    pub has_alpha: bool,
}

/// Alpha semantics for color textures, independent of material-level opacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextureAlphaKind {
    /// All texels are opaque, allowing small 8-bit rounding deviations.
    Opaque,
    /// Transparent cutout artwork; surviving pixels must write depth.
    Cutout,
    /// Truly translucent artwork; surviving pixels require blending.
    Translucent,
}

/// Classifies a decoded RGBA8 texture once per source asset.
///
/// Anti-aliased cutout edges contain a minority of intermediate alpha values.
/// Treating them as physical translucency makes hair and capes dependent on
/// triangle draw ordering and causes low-alpha texels to become glass voxels.
#[must_use]
pub fn classify_texture_alpha(pixels: &[u8]) -> TextureAlphaKind {
    let mut clear = 0usize;
    let mut partial = 0usize;
    for pixel in pixels.chunks_exact(4) {
        match pixel[3] {
            0..=16 => clear += 1,
            239..=255 => {}
            _ => partial += 1,
        }
    }
    if clear == 0 && partial == 0 {
        TextureAlphaKind::Opaque
    } else if clear > 0 && partial.saturating_mul(4) <= pixels.len() / 4 {
        TextureAlphaKind::Cutout
    } else {
        TextureAlphaKind::Translucent
    }
}

/// Loads each distinct local OBJ texture only once, with bounded memory.
///
/// # Errors
/// Returns an error when files cannot be read, decoded images are too large,
/// or the combined decoded texture budget is exceeded.
pub fn load_obj_textures(model: &ObjModel) -> Result<Vec<Option<Arc<SourceTexture>>>> {
    // Unique paths in first-appearance order; reuse the first error/order even when
    // independent texture decodes finish in a different order.
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&PathBuf> = model
        .materials
        .iter()
        .filter_map(|material| {
            material
                .diffuse_texture
                .as_ref()
                .filter(|path| seen.insert(*path))
        })
        .collect();
    let mut decoded_map = HashMap::<PathBuf, Arc<SourceTexture>>::with_capacity(unique.len());
    let mut total_bytes = 0_u64;
    // Never enqueue a whole directory of 8k textures at once. No Rayon dispatch is
    // needed for the most common zero/one texture case.
    for paths in unique.chunks(2) {
        let decoded = if paths.len() == 1 {
            vec![decode_texture(paths[0])]
        } else {
            paths
                .par_iter()
                .map(|path| decode_texture(path))
                .collect::<Vec<_>>()
        };
        for (path, result) in paths.iter().zip(decoded) {
            let texture = result.map_err(validation)?;
            total_bytes = total_bytes
                .checked_add(texture.pixels.len() as u64)
                .ok_or_else(|| validation("OBJ texture budget overflows"))?;
            if total_bytes > MAX_DECODED_BYTES {
                return Err(validation("OBJ textures exceed 256 MiB decoded budget"));
            }
            decoded_map.insert((*path).clone(), Arc::new(texture));
        }
    }
    model
        .materials
        .iter()
        .map(|material| {
            Ok(material.diffuse_texture.as_ref().map(|path| {
                decoded_map
                    .get(path)
                    .cloned()
                    .expect("unique texture paths were all decoded")
            }))
        })
        .collect()
}

/// Decodes one texture file with the bounded reader limits and alpha scan.
fn decode_texture(path: &PathBuf) -> Result<SourceTexture> {
    let file_size = path
        .metadata()
        .map_err(|error| validation(error.to_string()))?
        .len();
    if file_size > MAX_FILE_BYTES {
        return Err(validation("OBJ texture exceeds 64 MiB input limit"));
    }
    let mut reader = ImageReader::open(path).map_err(|error| validation(error.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|error| validation(error.to_string()))?;
    let rgba = image.to_rgba8();
    let has_alpha = rgba.pixels().any(|pixel| pixel.0[3] != 255);
    Ok(SourceTexture {
        width: rgba.width(),
        height: rgba.height(),
        pixels: Arc::from(rgba.into_raw()),
        has_alpha,
    })
}

/// Bilinear sample with repeating U/V and OBJ's bottom-up V coordinates.
pub(super) fn sample(texture: &SourceTexture, uv: [f32; 2]) -> [u8; 4] {
    let width = texture.width;
    let height = texture.height;
    let texel = |x: u32, y: u32| -> [u8; 4] {
        let offset = ((y * width + x) * 4) as usize;
        let data = &texture.pixels[offset..offset + 4];
        [data[0], data[1], data[2], data[3]]
    };
    let u = uv[0].rem_euclid(1.0) * width as f32 - 0.5;
    let v = (1.0 - uv[1]).rem_euclid(1.0) * height as f32 - 0.5;
    let x0 = u.floor();
    let y0 = v.floor();
    let tx = u - x0;
    let ty = v - y0;
    let wrap = |value: f32, size: u32| value.rem_euclid(size as f32) as u32;
    let x0 = wrap(x0, width);
    let x1 = (x0 + 1) % width;
    let y0 = wrap(y0, height);
    let y1 = (y0 + 1) % height;
    let corners = [texel(x0, y0), texel(x1, y0), texel(x0, y1), texel(x1, y1)];
    let sample_channel = |channel: usize| {
        let top = f32::from(corners[0][channel]) * (1.0 - tx) + f32::from(corners[1][channel]) * tx;
        let bottom =
            f32::from(corners[2][channel]) * (1.0 - tx) + f32::from(corners[3][channel]) * tx;
        top * (1.0 - ty) + bottom * ty
    };
    let sampled_alpha = sample_channel(3) / 255.0;
    if sampled_alpha <= f32::EPSILON {
        return [0; 4];
    }
    let rgb = [0, 1, 2].map(|channel| {
        let premultiplied =
            corners.map(|pixel| srgb_linear(pixel[channel]) * f32::from(pixel[3]) / 255.0);
        let top = premultiplied[0] * (1.0 - tx) + premultiplied[1] * tx;
        let bottom = premultiplied[2] * (1.0 - tx) + premultiplied[3] * tx;
        let linear = (top * (1.0 - ty) + bottom * ty) / sampled_alpha;
        linear_srgb(linear)
    });
    [
        rgb[0],
        rgb[1],
        rgb[2],
        (sampled_alpha * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::ObjMaterial;

    fn shared_texture(texture: RgbaImage) -> SourceTexture {
        SourceTexture {
            width: texture.width(),
            height: texture.height(),
            has_alpha: texture.pixels().any(|p| p.0[3] != 255),
            pixels: Arc::from(texture.into_raw()),
        }
    }

    #[test]
    fn alpha_classifier_handles_cutouts_and_real_transmission() {
        assert_eq!(
            classify_texture_alpha(&[255, 255, 255, 255, 0, 0, 0, 249]),
            TextureAlphaKind::Opaque
        );
        assert_eq!(
            classify_texture_alpha(&[
                0, 0, 0, 0, 255, 255, 255, 255,
                255, 255, 255, 255, 255, 255, 255, 128,
            ]),
            TextureAlphaKind::Cutout
        );
        assert_eq!(
            classify_texture_alpha(&[
                0, 0, 0, 0, 255, 255, 255, 128,
                255, 255, 255, 128, 255, 255, 255, 255,
            ]),
            TextureAlphaKind::Translucent
        );
    }

    #[test]
    fn uv_sampler_repeats_and_flips_v() {
        let texture = RgbaImage::from_raw(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, // top row
                0, 0, 255, 255, 255, 255, 0, 255, // bottom row
            ],
        )
        .unwrap();
        let texture = shared_texture(texture);
        assert_eq!(sample(&texture, [0.25, 0.75]), [255, 0, 0, 255]);
        assert_eq!(sample(&texture, [1.25, 0.75]), [255, 0, 0, 255]);
        assert_eq!(sample(&texture, [0.25, 0.25]), [0, 0, 255, 255]);
    }

    #[test]
    fn uv_sampler_filters_srgb_in_linear_light() {
        let texture =
            RgbaImage::from_raw(2, 1, vec![0, 0, 0, 255, 255, 255, 255, 255]).expect("texture");

        assert_eq!(
            sample(&shared_texture(texture), [0.5, 0.5]),
            [188, 188, 188, 255]
        );
    }

    #[test]
    fn uv_sampler_premultiplies_transparent_texels_before_filtering() {
        let texture = RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 0, 0]).expect("texture");

        assert_eq!(
            sample(&shared_texture(texture), [0.5, 0.5]),
            [255, 0, 0, 128]
        );
    }

    #[test]
    fn repeated_material_texture_is_decoded_once() {
        let path = std::env::temp_dir().join(format!(
            "bmcbl-shared-obj-texture-{}.png",
            std::process::id()
        ));
        RgbaImage::from_raw(1, 1, vec![42, 84, 126, 255])
            .expect("pixel")
            .save(&path)
            .expect("fixture");
        let material = ObjMaterial {
            diffuse: None,
            opacity: 1.0,
            diffuse_texture: Some(path.clone()),
        };
        let model = ObjModel {
            triangles: Vec::new(),
            materials: vec![material.clone(), material],
        };
        let textures = load_obj_textures(&model).expect("textures");
        assert!(Arc::ptr_eq(
            textures[0].as_ref().expect("first"),
            textures[1].as_ref().expect("second")
        ));
        std::fs::remove_file(path).expect("remove fixture");
    }
}
