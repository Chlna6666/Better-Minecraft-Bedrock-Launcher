//! Compile-time Linux desktop assets. All outputs stay under Cargo's OUT_DIR.
use image::{
    ExtendedColorType, ImageEncoder, RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder},
    imageops::{self, FilterType},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

pub const APP_ID: &str = "io.github.chlna6666.BMCBL";
pub const GAME_ID: &str = "io.github.chlna6666.BMCBL.Game";
const MAX_EDGE: u32 = 512;
const LOGICAL_SIZES: &[u32] = &[16, 22, 24, 32, 36, 48, 64, 72, 96, 128, 192, 256, 512];

/// The hicolor installation layout records logical size and scale separately.
pub fn targets() -> Vec<(String, u32)> {
    let mut targets = Vec::new();
    for &size in LOGICAL_SIZES {
        targets.push((format!("{size}x{size}"), size));
        if size * 2 <= MAX_EDGE {
            targets.push((format!("{size}x{size}@2"), size * 2));
        }
    }
    targets
}

fn write_asset(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().expect("generated asset has a parent"))?;
    fs::write(path, bytes)
}

fn read_master(path: &Path) -> io::Result<RgbaImage> {
    let image = image::open(path).map_err(io::Error::other)?.into_rgba8();
    if image.width() != image.height() || image.width() < MAX_EDGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "desktop source would require distortion or upscaling: {}",
                path.display()
            ),
        ));
    }
    Ok(image)
}

fn png(image: &RgbaImage) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Best, PngFilter::Adaptive)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    Ok(bytes)
}

/// Downsample the high-resolution launcher artwork with alpha-correct filtering.
fn launcher_sizes(
    mut master: RgbaImage,
    sizes: &BTreeSet<u32>,
) -> io::Result<BTreeMap<u32, Vec<u8>>> {
    for pixel in master.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let mut icons = BTreeMap::new();
    for &size in sizes.iter().rev() {
        let mut icon = if size.is_power_of_two() {
            if master.width() != size {
                master = imageops::resize(&master, size, size, FilterType::Lanczos3);
            }
            master.clone()
        } else {
            imageops::resize(&master, size, size, FilterType::Lanczos3)
        };
        for pixel in icon.pixels_mut() {
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel.0[..3] {
                *channel = if alpha == 0 {
                    0
                } else {
                    ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8
                };
            }
        }
        icons.insert(size, png(&icon)?);
    }
    Ok(icons)
}

/// Minecraft's grass icon is pixel art; never introduce interpolated colors.
fn game_sizes(master: &RgbaImage, sizes: &BTreeSet<u32>) -> io::Result<BTreeMap<u32, Vec<u8>>> {
    sizes
        .iter()
        .map(|&size| {
            let icon = imageops::resize(master, size, size, FilterType::Nearest);
            Ok((size, png(&icon)?))
        })
        .collect()
}

/// Installable files and embedded X11 icons are generated together from the
/// same high-resolution sources. This function never writes to user/system XDG
/// directories; the native package installer handles desktop registration.
pub fn generate(manifest_dir: &Path, out_dir: &Path) -> io::Result<()> {
    let output = out_dir.join("linux-desktop");
    let launcher_source = manifest_dir.join("assets/images/logo.png");
    let game_source = manifest_dir.join("assets/images/minecraft/Release.png");
    println!("cargo:rerun-if-changed={}", launcher_source.display());
    println!("cargo:rerun-if-changed={}", game_source.display());

    let targets = targets();
    let sizes: BTreeSet<_> = targets.iter().map(|(_, size)| *size).collect();
    let launcher = launcher_sizes(read_master(&launcher_source)?, &sizes)?;
    let game = game_sizes(&read_master(&game_source)?, &sizes)?;

    let mut unique = BTreeMap::new();
    let mut package_files = String::new();
    for (folder, size) in targets {
        let path = format!("hicolor/{folder}/apps/{APP_ID}.png");
        let game_path = format!("hicolor/{folder}/apps/{GAME_ID}.png");
        write_asset(&output.join(&path), &launcher[&size])?;
        write_asset(&output.join(&game_path), &game[&size])?;
        package_files.push_str(&path);
        package_files.push('\n');
        package_files.push_str(&game_path);
        package_files.push('\n');
        // A physical resolution may be represented by both 1x and 2x
        // entries. Embed it only once for EWMH's multi-size icon property.
        unique.entry(size).or_insert(path);
    }

    let mut generated = String::from("const LAUNCHER_ICON_PNGS: &[(u32, &[u8])] = &[\n");
    for (size, path) in unique {
        generated.push_str(&format!("    ({size}, include_bytes!({path:?})),\n"));
    }
    generated.push_str("];\n");
    write_asset(&output.join("window_icons.rs"), generated.as_bytes())?;
    // Explicitly list this build's files so packaging never picks up stale
    // artifacts left in OUT_DIR by an incremental build.
    write_asset(&output.join("icon-files.txt"), package_files.as_bytes())
}
