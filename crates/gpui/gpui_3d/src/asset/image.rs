//! Image decoding, optional downscaling, and mip-chain generation for imported textures.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Image extents are bounded by the configured texture limit before any float ratio is applied, so the narrowing back to u32 is safe and cannot lose a sign."
)]

use crate::{TextureAsset, TextureError};
use std::sync::Arc;

/// Errors decoding an embedded or external image.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImageError {
    #[error("image decoding failed: {0}")]
    Decode(String),
    #[error("image is {width}x{height}, exceeding the configured {limit}x{limit} limit")]
    TooLarge { width: u32, height: u32, limit: u32 },
    #[error("texture asset creation failed: {0}")]
    Texture(#[from] TextureError),
}

/// Decodes PNG/JPEG bytes into an RGBA8 texture with a complete box-filtered mip chain.
///
/// Returns the texture and the original extent when the image was downscaled to fit the
/// configured maximum dimension.
pub(crate) fn decode_texture(
    bytes: &[u8],
    srgb: bool,
    max_dimension: u32,
    generate_mipmaps: bool,
    downscale: bool,
) -> Result<(TextureAsset, Option<(u32, u32)>), ImageError> {
    let decoded =
        image::load_from_memory(bytes).map_err(|error| ImageError::Decode(error.to_string()))?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(ImageError::Decode("image has no pixels".into()));
    }
    if width > max_dimension || height > max_dimension {
        if !downscale {
            return Err(ImageError::TooLarge {
                width,
                height,
                limit: max_dimension,
            });
        }
        let scale = (max_dimension as f32 / width as f32).min(max_dimension as f32 / height as f32);
        let next_width = ((width as f32 * scale) as u32).max(1);
        let next_height = ((height as f32 * scale) as u32).max(1);
        let resized = image::imageops::resize(
            &rgba,
            next_width,
            next_height,
            image::imageops::FilterType::Triangle,
        );
        return Ok((
            texture_from_rgba(
                resized.into_raw(),
                next_width,
                next_height,
                srgb,
                generate_mipmaps,
            )?,
            Some((width, height)),
        ));
    }
    let base = rgba.into_raw();
    Ok((
        texture_from_rgba(base, width, height, srgb, generate_mipmaps)?,
        None,
    ))
}

fn texture_from_rgba(
    base: Vec<u8>,
    width: u32,
    height: u32,
    srgb: bool,
    generate_mipmaps: bool,
) -> Result<TextureAsset, ImageError> {
    if !generate_mipmaps {
        return Ok(if srgb {
            TextureAsset::rgba8(width, height, base)?
        } else {
            TextureAsset::linear_rgba8(width, height, base)?
        });
    }
    let mut levels: Vec<Arc<[u8]>> = vec![Arc::from(base)];
    let (mut level_width, mut level_height) = (width, height);
    while level_width > 1 || level_height > 1 {
        let next_width = (level_width / 2).max(1);
        let next_height = (level_height / 2).max(1);
        let downsampled = downsample(
            &levels[levels.len() - 1],
            level_width,
            level_height,
            next_width,
            next_height,
        );
        levels.push(Arc::from(downsampled));
        level_width = next_width;
        level_height = next_height;
    }
    Ok(if srgb {
        TextureAsset::rgba8_mip_chain(width, height, levels)?
    } else {
        TextureAsset::linear_rgba8_mip_chain(width, height, levels)?
    })
}

fn downsample(
    source: &[u8],
    width: u32,
    height: u32,
    next_width: u32,
    next_height: u32,
) -> Vec<u8> {
    let row_bytes = width as usize * 4;
    let mut output = vec![0; next_width as usize * next_height as usize * 4];
    for (y, row) in output.chunks_exact_mut(next_width as usize * 4).enumerate() {
        let top = y * 2;
        let bottom = (top + 1).min(height as usize - 1);
        let a = &source[top * row_bytes..(top + 1) * row_bytes];
        let b = &source[bottom * row_bytes..(bottom + 1) * row_bytes];
        // A single column samples each edge texel twice. Wider levels consume
        // complete pairs, dropping the last column for an odd width.
        if width == 1 {
            for channel in 0..4 {
                row[channel] = ((u16::from(a[channel]) + u16::from(b[channel])) / 2) as u8;
            }
            continue;
        }
        for ((dst, a), b) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(a.as_chunks::<8>().0)
            .zip(b.as_chunks::<8>().0)
        {
            *dst = std::array::from_fn(|c| {
                ((u16::from(a[c]) + u16::from(a[c + 4]) + u16::from(b[c]) + u16::from(b[c + 4]))
                    / 4) as u8
            });
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::decode_texture;

    #[test]
    fn mip_texels_match_box_filter_at_odd_and_single_axis_extents() {
        for (width, height) in [(1, 1), (1, 7), (9, 1), (3, 5), (8, 6), (17, 17)] {
            let bytes: Vec<u8> = (0..width * height * 4)
                .map(|i| ((i * 73 + 19) % 256) as u8)
                .collect();
            let (w, h) = ((width / 2).max(1), (height / 2).max(1));
            let mip = super::downsample(&bytes, width, height, w, h);
            assert_eq!(mip.len(), (w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    for c in 0..4 {
                        let sample = |dx: u32, dy: u32| {
                            let sx = (2 * x + dx).min(width - 1);
                            let sy = (2 * y + dy).min(height - 1);
                            u16::from(bytes[((sy * width + sx) * 4 + c) as usize])
                        };
                        let expected =
                            (sample(0u32, 0u32) + sample(1, 0) + sample(0, 1) + sample(1, 1)) / 4;
                        assert_eq!(u16::from(mip[((y * w + x) * 4 + c) as usize]), expected);
                    }
                }
            }
        }
    }

    fn encode_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255])
        });
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode png");
        bytes
    }

    #[test]
    fn oversized_images_downscale_to_the_configured_limit() {
        let png = encode_png(64, 16);
        let (texture, resized_from) =
            decode_texture(&png, true, 32, true, true).expect("downscale");
        assert_eq!(resized_from, Some((64, 16)));
        assert_eq!((texture.width(), texture.height()), (32, 8));
        assert!(texture.mip_level_count() > 1);
    }

    #[test]
    fn oversized_images_fail_without_downscaling() {
        let png = encode_png(64, 16);
        let error = decode_texture(&png, true, 32, true, false).expect_err("too large");
        assert!(matches!(error, super::ImageError::TooLarge { .. }));
    }

    #[test]
    fn invalid_image_bytes_are_reported_without_panicking() {
        let error = decode_texture(b"not an image", true, 64, true, true)
            .expect_err("garbage bytes must not decode");
        assert!(matches!(error, super::ImageError::Decode(_)));
    }

    #[test]
    fn mip_generation_can_be_disabled() {
        let png = encode_png(8, 8);
        let (texture, resized_from) = decode_texture(&png, false, 32, false, true).expect("decode");
        assert_eq!(resized_from, None);
        assert_eq!(texture.mip_level_count(), 1);
    }
}
