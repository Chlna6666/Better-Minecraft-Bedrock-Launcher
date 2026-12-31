use anyhow::{Context as _, Result};
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView as _, ImageFormat, ImageReader, RgbaImage};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};

const SKIN_PREVIEW_CANVAS_SIZE: u32 = 64;
const SKIN_PREVIEW_HEAD_OFFSET: u32 = 0;
const SKIN_PREVIEW_SCALE: u32 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ArmModel {
    #[default]
    Classic,
    Slim,
}

impl ArmModel {
    pub(super) fn declared(identifier: &str) -> Option<Self> {
        let identifier = identifier.trim();
        if identifier.eq_ignore_ascii_case("geometry.humanoid.custom") {
            Some(Self::Classic)
        } else if identifier.eq_ignore_ascii_case("geometry.humanoid.customSlim") {
            Some(Self::Slim)
        } else {
            // An arbitrary pack rig containing "slim" isn't a stock player.
            None
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Classic => "Steve",
            Self::Slim => "Alex",
        }
    }

    fn infer(image: &DynamicImage) -> Self {
        let (width, height) = image.dimensions();
        // Legacy 2:1 atlases do not have separate left-arm UVs.
        if width != height || width < 64 || width % 64 != 0 {
            return Self::Classic;
        }
        let unit = width / 64;
        let has_ink = |x: u32, y: u32, w: u32, h: u32| {
            (y * unit..(y + h) * unit)
                .any(|v| (x * unit..(x + w) * unit).any(|u| image.get_pixel(u, v)[3] != 0))
        };
        // In a 3px arm unwrap, two columns at the end of both the top/bottom
        // strip and the side strip are unused. Require positive evidence on both
        // arms, not just a single transparent corner.
        let slim_arm = |x, y| {
            !has_ink(x + 10, y, 2, 4)
                && !has_ink(x + 14, y + 4, 2, 12)
                && has_ink(x + 4, y + 4, 3, 12)
                && has_ink(x + 13, y + 4, 1, 12)
        };
        // Some armor-only skins have no base arm. Only then is its sleeve
        // allowed to stand in; clothing must not override a painted base.
        let slim = [(40, 16, 40, 32), (32, 48, 48, 48)]
            .into_iter()
            .all(|(x, y, sx, sy)| slim_arm(x, y) || (!has_ink(x, y, 16, 16) && slim_arm(sx, sy)));
        if slim { Self::Slim } else { Self::Classic }
    }
}

pub(super) fn generate(
    texture_path: &Path,
    declared: Option<ArmModel>,
) -> Result<(PathBuf, ArmModel)> {
    generate_at(
        texture_path,
        declared,
        &crate::utils::file_ops::cache_subdir("skin_previews"),
    )
}

fn generate_at(
    texture_path: &Path,
    declared: Option<ArmModel>,
    cache_dir: &Path,
) -> Result<(PathBuf, ArmModel)> {
    // This path is reached by a pack scan, never an animation frame. Reading
    // encoded bytes rather than decoding on warm cache hits keeps the thumbnail
    // valid even after same-size, timestamp-preserving file replacement.
    let bytes = read_skin_texture(texture_path)?;
    let mut output_path = preview_cache_path(cache_dir, texture_path, &bytes, "head-front-v3");
    if let Some(model) = declared {
        if output_path.is_file() {
            return Ok((output_path, model));
        }
    } else {
        // Save the inferred model with the existing thumbnail cache key. Warm
        // scans of loose PNGs should not decode the whole pack just for UVs.
        for model in [ArmModel::Classic, ArmModel::Slim] {
            let path = output_path.with_extension(format!("{}.png", model.label()));
            if path.is_file() {
                return Ok((path, model));
            }
        }
    }

    let image = decode_skin_texture(texture_path, &bytes)?;
    let model = declared.unwrap_or_else(|| ArmModel::infer(&image));
    if declared.is_none() {
        output_path.set_extension(format!("{}.png", model.label()));
    }
    let preview = build_image(&image)?;
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = output_path
        .parent()
        .context("missing skin preview cache directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    DynamicImage::ImageRgba8(preview).write_to(staged.as_file_mut(), ImageFormat::Png)?;
    match staged.persist_noclobber(&output_path) {
        Ok(_) => {}
        Err(error)
            if error.error.kind() == std::io::ErrorKind::AlreadyExists && output_path.is_file() => {
        }
        Err(error) => return Err(error.error.into()),
    }
    Ok((output_path, model))
}

pub(crate) fn open_skin_texture(texture_path: &Path) -> Result<DynamicImage> {
    ImageReader::open(texture_path)
        .with_context(|| format!("读取皮肤纹理失败: {}", texture_path.display()))?
        .with_guessed_format()
        .with_context(|| format!("识别皮肤纹理格式失败: {}", texture_path.display()))?
        .decode()
        .with_context(|| format!("解码皮肤纹理失败: {}", texture_path.display()))
}

pub(crate) fn skin_texture_dimensions(texture_path: &Path) -> Result<(u32, u32)> {
    ImageReader::open(texture_path)
        .with_context(|| format!("读取皮肤纹理失败: {}", texture_path.display()))?
        .with_guessed_format()
        .with_context(|| format!("识别皮肤纹理格式失败: {}", texture_path.display()))?
        .into_dimensions()
        .with_context(|| format!("读取皮肤纹理尺寸失败: {}", texture_path.display()))
}

/// Read and decode from the same byte revision for content-addressed preview caches.
pub(crate) fn read_skin_texture(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("读取皮肤纹理失败: {}", path.display()))
}

pub(crate) fn decode_skin_texture(path: &Path, bytes: &[u8]) -> Result<DynamicImage> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .with_context(|| format!("识别皮肤纹理格式失败: {}", path.display()))?
        .decode()
        .with_context(|| format!("解码皮肤纹理失败: {}", path.display()))
}

fn preview_cache_path(
    cache_dir: &Path,
    texture_path: &Path,
    bytes: &[u8],
    variant: &str,
) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    variant.hash(&mut hasher);
    texture_path.hash(&mut hasher);
    let content = xxhash_rust::xxh3::xxh3_128(bytes);
    cache_dir.join(format!("{:016x}-{content:032x}.png", hasher.finish()))
}

fn build_image(source: &DynamicImage) -> Result<RgbaImage> {
    let (width, height) = source.dimensions();
    if width < 64 || height < 32 {
        anyhow::bail!("skin texture is too small: {width}x{height}");
    }
    let unit = (width / 64).max(1);
    let mut canvas = RgbaImage::new(SKIN_PREVIEW_CANVAS_SIZE, SKIN_PREVIEW_CANVAS_SIZE);

    draw_part(
        &mut canvas,
        source,
        SkinPart::new(
            8,
            8,
            8,
            8,
            SKIN_PREVIEW_HEAD_OFFSET,
            SKIN_PREVIEW_HEAD_OFFSET,
        ),
        unit,
    )?;
    draw_part(
        &mut canvas,
        source,
        SkinPart::new(
            40,
            8,
            8,
            8,
            SKIN_PREVIEW_HEAD_OFFSET,
            SKIN_PREVIEW_HEAD_OFFSET,
        ),
        unit,
    )?;
    Ok(canvas)
}

#[derive(Clone, Copy)]
struct SkinPart {
    source_x: u32,
    source_y: u32,
    source_width: u32,
    source_height: u32,
    dest_x: u32,
    dest_y: u32,
}

impl SkinPart {
    const fn new(
        source_x: u32,
        source_y: u32,
        source_width: u32,
        source_height: u32,
        dest_x: u32,
        dest_y: u32,
    ) -> Self {
        Self {
            source_x,
            source_y,
            source_width,
            source_height,
            dest_x,
            dest_y,
        }
    }
}

fn draw_part(
    canvas: &mut RgbaImage,
    source: &DynamicImage,
    part: SkinPart,
    unit: u32,
) -> Result<()> {
    let crop_x = part.source_x.saturating_mul(unit);
    let crop_y = part.source_y.saturating_mul(unit);
    let crop_width = part.source_width.saturating_mul(unit);
    let crop_height = part.source_height.saturating_mul(unit);
    let (source_width, source_height) = source.dimensions();
    if crop_x.saturating_add(crop_width) > source_width
        || crop_y.saturating_add(crop_height) > source_height
    {
        anyhow::bail!("skin atlas region is out of bounds");
    }

    let crop = imageops::crop_imm(source, crop_x, crop_y, crop_width, crop_height).to_image();
    let resized = imageops::resize(
        &crop,
        part.source_width.saturating_mul(SKIN_PREVIEW_SCALE),
        part.source_height.saturating_mul(SKIN_PREVIEW_SCALE),
        FilterType::Nearest,
    );
    imageops::overlay(
        canvas,
        &resized,
        i64::from(part.dest_x),
        i64::from(part.dest_y),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, Rgba};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn slim_atlas(unit: u32) -> RgbaImage {
        let mut image = RgbaImage::new(64 * unit, 64 * unit);
        for (x, y) in [(40, 16), (32, 48)] {
            for u in x * unit..(x + 14) * unit {
                for v in (y + 4) * unit..(y + 16) * unit {
                    image.put_pixel(u, v, Rgba([17, 32, 14, 255]));
                }
            }
        }
        image
    }

    #[test]
    fn infers_both_arm_layouts_at_native_and_hd_resolution() {
        for unit in [1, 2, 4] {
            let slim = slim_atlas(unit);
            assert_eq!(ArmModel::infer(&slim.clone().into()), ArmModel::Slim);
            for (x, y) in [(51, 19), (55, 31), (43, 51), (47, 63)] {
                let mut classic = slim.clone();
                // A visible texel at the far edge of any reserved strip
                // invalidates the slim hypothesis, even on an HD atlas.
                classic.put_pixel((x + 1) * unit - 1, (y + 1) * unit - 1, Rgba([0, 0, 0, 255]));
                assert_eq!(ArmModel::infer(&classic.into()), ArmModel::Classic);
            }
        }
    }

    #[test]
    fn sleeves_can_resolve_missing_but_not_conflicting_base_arms() {
        let mut armor = RgbaImage::new(64, 64);
        for (x, y) in [(40, 36), (48, 52)] {
            for u in x..(x + 14) {
                armor.put_pixel(u, y, Rgba([1, 2, 3, 255]));
            }
        }
        assert_eq!(ArmModel::infer(&armor.clone().into()), ArmModel::Slim);
        armor.put_pixel(55, 31, Rgba([1, 2, 3, 255]));
        assert_eq!(ArmModel::infer(&armor.into()), ArmModel::Classic);
    }

    #[test]
    fn transparent_incomplete_and_legacy_atlases_do_not_assume_slim() {
        for (w, h) in [(64, 64), (64, 32), (128, 64), (63, 63), (0, 0)] {
            assert_eq!(
                ArmModel::infer(&RgbaImage::new(w, h).into()),
                ArmModel::Classic
            );
        }
        let mut one_arm = slim_atlas(1);
        for y in 52..64 {
            for x in 32..46 {
                one_arm.put_pixel(x, y, Rgba([0; 4]));
            }
        }
        assert_eq!(ArmModel::infer(&one_arm.into()), ArmModel::Classic);
    }

    #[test]
    fn build_skin_preview_accepts_classic_skin_size() {
        let source =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(64, 32, Rgba([128, 64, 32, 255])));

        let preview =
            build_image(&source).unwrap_or_else(|error| panic!("preview should render: {error}"));

        assert_eq!(
            preview.dimensions(),
            (SKIN_PREVIEW_CANVAS_SIZE, SKIN_PREVIEW_CANVAS_SIZE)
        );
    }

    #[test]
    fn skin_thumbnail_detects_replaced_content_even_at_preserved_mtime() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("skin.png");
        let cache = dir.path().join("cache");
        let image = |color| DynamicImage::ImageRgba8(RgbaImage::from_pixel(64, 64, Rgba(color)));
        // Uncompressed PNGs guarantee equal encoded lengths for these fixtures.
        let write = |path: &Path, color| -> Result<()> {
            use image::ImageEncoder as _;
            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
            let file = fs::File::create(path)?;
            PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter)
                .write_image(
                    image(color).as_bytes(),
                    64,
                    64,
                    image::ExtendedColorType::Rgba8,
                )?;
            Ok(())
        };
        write(&source, [255, 0, 0, 255])?;
        let metadata = fs::metadata(&source)?;
        let first = generate_at(&source, None, &cache)?.0;
        assert_eq!(
            image::open(&first)?.to_rgba8().get_pixel(32, 32).0,
            [255, 0, 0, 255]
        );
        let replacement = dir.path().join("replacement");
        write(&replacement, [0, 0, 255, 255])?;
        fs::File::options()
            .write(true)
            .open(&replacement)?
            .set_times(fs::FileTimes::new().set_modified(metadata.modified()?))?;
        fs::rename(&replacement, &source)?;
        assert_eq!(fs::metadata(&source)?.len(), metadata.len());
        assert_eq!(fs::metadata(&source)?.modified()?, metadata.modified()?);
        let second = generate_at(&source, None, &cache)?.0;
        assert_ne!(first, second);
        assert_eq!(
            image::open(&second)?.to_rgba8().get_pixel(32, 32).0,
            [0, 0, 255, 255]
        );
        assert_eq!(second, generate_at(&source, None, &cache)?.0);
        Ok(())
    }

    #[test]
    fn open_skin_texture_uses_file_signature_before_extension() {
        let source = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(64, 32, Rgb([128, 64, 32])));
        let path = std::env::temp_dir().join(format!(
            "bmcbl-skin-texture-{}-{}.png",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let mut file = fs::File::create(&path)
            .unwrap_or_else(|error| panic!("test texture should be created: {error}"));
        source
            .write_to(&mut file, ImageFormat::Jpeg)
            .unwrap_or_else(|error| panic!("jpeg test texture should be written: {error}"));
        drop(file);

        let decoded = open_skin_texture(&path).unwrap_or_else(|error| {
            panic!("jpeg content with png extension should decode: {error}")
        });

        assert_eq!(decoded.dimensions(), (64, 32));
        fs::remove_file(&path)
            .unwrap_or_else(|error| panic!("test texture should be removed: {error}"));
    }
}
