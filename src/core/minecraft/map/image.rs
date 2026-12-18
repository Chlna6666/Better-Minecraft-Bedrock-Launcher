//! Explicit crop, resize and tiling for Bedrock 128-pixel map records.

use anyhow::{Result, anyhow};
use bedrock_world::map_item::Pixels;
use image::RgbaImage;
use image::imageops::{self, FilterType};

mod lanczos;

const MAP_SIDE: u32 = 128;
const MAX_TILES: u32 = 1024;

/// Rectangle in source-image pixels; its right and bottom edges are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapImageCrop {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width, greater than zero.
    pub width: u32,
    /// Height, greater than zero.
    pub height: u32,
}

/// Image resampling used before splitting a map mosaic into 128×128 records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapResample {
    /// Keep hard pixel edges.
    Nearest,
    /// Smooth photographic input.
    Lanczos3,
}

/// How the image fits the map mosaic without changing tile ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapImageFit {
    /// Keep the whole image and its aspect ratio; unused pixels remain transparent.
    Contain,
    /// Crop equal margins to fill the entire grid without distortion.
    CenterCrop,
    /// Stretch the full image to the grid, changing its aspect ratio.
    Stretch,
}

/// Requested crop and grid resolution for direct Bedrock map pixels.
///
/// The output resolution is exactly `columns × 128` by `rows × 128` pixels. This does not
/// produce blocks, map records, inventory items or any LevelDB writes. The caller chooses crop
/// bounds explicitly and may present the resulting tiles before creating map records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapImageOptions {
    /// Source rectangle to display across all tiles.
    pub crop: MapImageCrop,
    /// Number of map records from west to east.
    pub columns: u32,
    /// Number of map records from north to south.
    pub rows: u32,
    /// Sampling used when the crop is scaled to the map grid.
    pub resample: MapResample,
    /// Source aspect-ratio policy.
    pub fit: MapImageFit,
    /// Alpha below this value becomes transparent; other pixels become fully opaque.
    pub alpha_threshold: u8,
}

/// One map's RGBA pixels and its position in a north-up mosaic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapImageTile {
    /// Zero-based column, increasing eastward.
    pub column: u32,
    /// Zero-based row, increasing southward.
    pub row: u32,
    /// Bedrock `colors` bytes in row-major RGBA order.
    pub pixels: Pixels,
}

/// Crops decoded RGBA input, resamples it to the requested map grid, then returns each tile.
///
/// No map id is allocated and no stored record is modified. Transparent pixels have zero RGB
/// so subsequent export cannot leak invisible source color. The 1024-tile limit bounds both
/// result size (64 MiB) and intermediate image allocations. The callback runs on the caller's
/// thread after each tile is ready, in north-up row-major order.
///
/// # Errors
///
/// Returns validation errors for bad dimensions, RGBA byte counts, crop bounds, arithmetic
/// overflow, or a grid exceeding 1024 maps.
pub fn tile_map_image(
    source_rgba: Vec<u8>,
    source_width: u32,
    source_height: u32,
    options: MapImageOptions,
    mut completed: impl FnMut(u32),
) -> Result<Vec<MapImageTile>> {
    let Some(tile_count) = options.columns.checked_mul(options.rows) else {
        return Err(anyhow!("map grid dimensions overflow"));
    };
    if tile_count == 0 || tile_count > MAX_TILES {
        return Err(anyhow!("map grid must contain 1 to {MAX_TILES} tiles"));
    }
    let Some(output_width) = options.columns.checked_mul(MAP_SIDE) else {
        return Err(anyhow!("map grid width overflows"));
    };
    let Some(output_height) = options.rows.checked_mul(MAP_SIDE) else {
        return Err(anyhow!("map grid height overflows"));
    };
    let crop = options.crop;
    if crop.width == 0
        || crop.height == 0
        || crop
            .x
            .checked_add(crop.width)
            .is_none_or(|right| right > source_width)
        || crop
            .y
            .checked_add(crop.height)
            .is_none_or(|bottom| bottom > source_height)
    {
        return Err(anyhow!("map crop is outside the source image"));
    }
    let source = RgbaImage::from_raw(source_width, source_height, source_rgba)
        .ok_or_else(|| anyhow!("source RGBA byte count does not match dimensions"))?;
    // A full-image crop is the common case. Reuse the decoded buffer instead of
    // allocating and copying a second potentially 256 MiB image.
    let cropped = if crop.x == 0
        && crop.y == 0
        && crop.width == source_width
        && crop.height == source_height
    {
        source
    } else {
        imageops::crop_imm(&source, crop.x, crop.y, crop.width, crop.height).to_image()
    };
    // Contain only scales the actual content, avoiding a second full-sized padded buffer.
    let (scaled_width, scaled_height) = if options.fit == MapImageFit::Contain {
        fit_within_grid(crop.width, crop.height, output_width, output_height)
    } else {
        (output_width, output_height)
    };
    let offset_x = (output_width - scaled_width) / 2;
    let offset_y = (output_height - scaled_height) / 2;
    let mut scaled = resize_rgba(
        cropped,
        scaled_width,
        scaled_height,
        filter_for(options.resample),
        true,
    );
    for pixel in scaled.pixels_mut() {
        if pixel[3] < options.alpha_threshold {
            pixel.0 = [0, 0, 0, 0];
        } else {
            pixel[3] = 255;
        }
    }
    let scaled_rgba = scaled.as_raw();
    let mut tiles = Vec::with_capacity(tile_count as usize);
    for row in 0..options.rows {
        for column in 0..options.columns {
            let mut rgba = vec![0_u8; (MAP_SIDE * MAP_SIDE * 4) as usize];
            let tile_x = column * MAP_SIDE;
            let tile_y = row * MAP_SIDE;
            let first_x = tile_x.max(offset_x);
            let last_x = (tile_x + MAP_SIDE).min(offset_x + scaled_width);
            if first_x < last_x {
                let count = ((last_x - first_x) * 4) as usize;
                for local_y in 0..MAP_SIDE {
                    let absolute_y = tile_y + local_y;
                    if absolute_y < offset_y || absolute_y >= offset_y + scaled_height {
                        continue;
                    }
                    let src = (((absolute_y - offset_y) * scaled_width + first_x - offset_x) * 4) as usize;
                    let dst = ((local_y * MAP_SIDE + first_x - tile_x) * 4) as usize;
                    rgba[dst..dst + count].copy_from_slice(&scaled_rgba[src..src + count]);
                }
            }
            tiles.push(MapImageTile {
                column,
                row,
                pixels: Pixels { width: MAP_SIDE, height: MAP_SIDE, rgba },
            });
            completed(tiles.len() as u32);
        }
    }
    Ok(tiles)
}

fn fit_within_grid(source_w: u32, source_h: u32, target_w: u32, target_h: u32) -> (u32, u32) {
    if u64::from(source_w) * u64::from(target_h) >= u64::from(source_h) * u64::from(target_w) {
        (target_w, (u64::from(source_h) * u64::from(target_w) / u64::from(source_w))
            .clamp(1, u64::from(target_h)) as u32)
    } else {
        ((u64::from(source_w) * u64::from(target_h) / u64::from(source_h))
            .clamp(1, u64::from(target_w)) as u32, target_h)
    }
}

/// Resample RGBA without reading hidden RGB through translucent edges.
pub(super) fn resize_rgba(
    mut source: RgbaImage,
    width: u32,
    height: u32,
    filter: FilterType,
    preserve_identity: bool,
) -> RgbaImage {
    let same = source.dimensions() == (width, height);
    if same && preserve_identity {
        return source;
    }
    // Exact identity/nearest only need the sampled texel. Retain the old u8
    // premultiply/unpremultiply rounding; no full-source or f32 image needed.
    if same || filter == FilterType::Nearest {
        let (sw, sh) = (source.width(), source.height());
        let xs: Vec<_> = (0..width).map(|x| nearest_index(x, sw, width)).collect();
        return RgbaImage::from_fn(width, height, |x, y| {
            let mut p = *source.get_pixel(xs[x as usize], nearest_index(y, sh, height));
            premultiply(&mut p.0);
            unpremultiply(&mut p.0);
            p
        });
    }
    // No alpha work is needed on ordinary photographs.
    let alpha = source.pixels().any(|pixel| pixel[3] != 255);
    if alpha {
        for pixel in source.pixels_mut() {
            premultiply(&mut pixel.0);
        }
    }
    let mut scaled = if filter == FilterType::Lanczos3 {
        lanczos::resize(&source, width, height)
    } else {
        imageops::resize(&source, width, height, filter)
    };
    if alpha {
        for pixel in scaled.pixels_mut() {
            unpremultiply(&mut pixel.0);
        }
    }
    scaled
}

pub(super) fn filter_for(mode: MapResample) -> FilterType {
    match mode {
        MapResample::Nearest => FilterType::Nearest,
        MapResample::Lanczos3 => FilterType::Lanczos3,
    }
}

pub(super) fn nearest_index(index: u32, source: u32, target: u32) -> u32 {
    (((index as f32 + 0.5) * (source as f32 / target as f32)).floor() as u32).min(source - 1)
}

fn premultiply(pixel: &mut [u8; 4]) {
    let a = u16::from(pixel[3]);
    for c in &mut pixel[..3] {
        *c = ((u16::from(*c) * a + 127) / 255) as u8;
    }
}

fn unpremultiply(pixel: &mut [u8; 4]) {
    let a = u32::from(pixel[3]);
    if a == 0 {
        *pixel = [0; 4];
    } else if a < 255 {
        for c in &mut pixel[..3] {
            *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

pub(super) fn center_crop(sw: u32, sh: u32, tw: u32, th: u32) -> MapImageCrop {
    let (source, target) = (u64::from(sw) * u64::from(th), u64::from(sh) * u64::from(tw));
    let (width, height) = if source > target {
        ((target / u64::from(th)) as u32, sh)
    } else {
        (sw, (source / u64::from(tw)) as u32)
    };
    MapImageCrop {
        x: (sw - width) / 2,
        y: (sh - height) / 2,
        width: width.max(1),
        height: height.max(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_grid_preserve_north_up_tile_order() {
        let mut source = Vec::new();
        for color in [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]] {
            source.extend_from_slice(&color);
        }
        let mut completed = Vec::new();
        let tiles = tile_map_image(
            source,
            3,
            1,
            MapImageOptions {
                crop: MapImageCrop {
                    x: 1,
                    y: 0,
                    width: 2,
                    height: 1,
                },
                columns: 2,
                rows: 1,
                resample: MapResample::Nearest,
                fit: MapImageFit::Stretch,
                alpha_threshold: 1,
            },
            |done| completed.push(done),
        )
        .expect("tiles");
        assert_eq!(completed, [1, 2]);
        assert_eq!(tiles.len(), 2);
        assert_eq!((tiles[0].column, tiles[0].row), (0, 0));
        assert_eq!(&tiles[0].pixels.rgba[..4], &[0, 255, 0, 255]);
        assert_eq!(&tiles[1].pixels.rgba[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn invalid_crop_and_oversized_grid_are_rejected() {
        let options = MapImageOptions {
            crop: MapImageCrop {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            },
            columns: 1,
            rows: 1,
            resample: MapResample::Nearest,
            fit: MapImageFit::Stretch,
            alpha_threshold: 1,
        };
        assert!(tile_map_image(vec![0; 4], 1, 1, options, |_| {}).is_err());
        assert!(
            tile_map_image(
                vec![0; 4],
                1,
                1,
                MapImageOptions {
                    crop: MapImageCrop {
                        x: 0,
                        ..options.crop
                    },
                    columns: 1025,
                    ..options
                },
                |_| {},
            )
            .is_err()
        );
    }

    #[test]
    fn contain_preserves_source_edges_without_stretching() {
        let tiles = tile_map_image(
            vec![255, 0, 0, 255, 0, 0, 255, 255], 2, 1,
            MapImageOptions {
                crop: MapImageCrop { x: 0, y: 0, width: 2, height: 1 },
                columns: 1, rows: 1, resample: MapResample::Nearest,
                fit: MapImageFit::Contain, alpha_threshold: 1,
            },
            |_| {},
        ).expect("fit complete image");
        let pixel = |x: usize, y: usize| {
            let start = (y * 128 + x) * 4;
            tiles[0].pixels.rgba[start..start + 4].to_vec()
        };
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(0, 32), [255, 0, 0, 255]);
        assert_eq!(pixel(127, 32), [0, 0, 255, 255]);
        assert_eq!(pixel(127, 127), [0, 0, 0, 0]);
    }

    #[test]
    fn matching_dimensions_do_not_mutate_source_pixels() {
        let source =
            RgbaImage::from_raw(2, 1, vec![77, 88, 99, 140, 11, 22, 33, 44]).expect("source");
        let result = resize_rgba(source, 2, 1, FilterType::Lanczos3, true);
        assert_eq!(result.as_raw(), &[77, 88, 99, 140, 11, 22, 33, 44]);
    }

    #[test]
    fn image_resize_preserves_reference_premultiplied_bytes() {
        for sw in 1..=8 {
            for sh in 1..=7 {
                let source = RgbaImage::from_fn(sw, sh, |x, y| {
                    image::Rgba([
                        ((x * 81 + y * 127) % 256) as u8,
                        ((x * 199 + y * 31) % 256) as u8,
                        ((x * 57 + y * 97) % 256) as u8,
                        ((x * 23 + y * 61) % 256) as u8,
                    ])
                });
                for (w, h) in [(1, 1), (14, 11), (3, 2), (sw, sh), (sh, sw)] {
                    for filter in [FilterType::Nearest, FilterType::Lanczos3] {
                        let mut input = source.clone();
                        for p in input.pixels_mut() {
                            premultiply(&mut p.0);
                        }
                        let mut expected = imageops::resize(&input, w, h, filter);
                        for p in expected.pixels_mut() {
                            unpremultiply(&mut p.0);
                        }
                        assert_eq!(resize_rgba(source.clone(), w, h, filter, false), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn lanczos_keeps_transparent_edge_color_premultiplied() {
        let source = RgbaImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([120, 220, 80, 255])
            }
        });
        let image = resize_rgba(source, 16, 1, FilterType::Lanczos3, true);
        for pixel in image.pixels() {
            if (16..=239).contains(&pixel[3]) {
                assert!(pixel[0] >= 118);
                assert!(pixel[1] >= 218);
                assert!(pixel[2] >= 78);
            }
        }
    }
}
