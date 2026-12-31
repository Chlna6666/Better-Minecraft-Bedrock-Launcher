//! Resolve inventory-specific pack art and rasterize bounded thumbnails without a window.
use ::image::{
    Rgba, RgbaImage,
    imageops::{self, FilterType},
};
use bedrock_block_model::{ObjResolvedTexture as Texture, ObjTextureResolver as Resolver};
use std::path::Path;

pub(super) fn open(instance: &Path) -> Resolver {
    let mut roots = bedrock_block_model::resource_pack::vanilla_roots(instance);
    roots.retain(|p| p != instance && p.is_dir());
    // Education Edition also has chemistry resources. They fill gaps rather than superseding vanilla.
    for base in ["resource_packs", "resourcepacks"] {
        let root = instance.join("data").join(base);
        if let Ok(entries) = std::fs::read_dir(root) {
            let mut chemistry = entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let name = name.to_str()?;
                    (name == "chemistry" || name.starts_with("chemistry_")).then(|| entry.path())
                })
                .filter(|p| p.is_dir())
                .collect::<Vec<_>>();
            chemistry.sort();
            roots.splice(..0, chemistry);
        }
    }
    Resolver::for_item_icons(roots)
}
pub(super) enum Art {
    Sprite(Texture),
    Shield(Texture),
    Shulker(Texture),
    Cube([Texture; 3]),
}
fn entity_sheet(t: &Texture) -> bool {
    t.source_path
        .path()
        .strip_prefix(&t.pack_root)
        .is_ok_and(|p| p.starts_with("textures/entity"))
}
pub(super) fn plan(r: &Resolver, id: &str, variant: u8) -> Option<Art> {
    use bedrock_block_model::model_family::{ModelFamily, classify};
    let name = id.strip_prefix("minecraft:")?;
    if name == "bucket" {
        let bucket_types = [
            "empty",
            "milk",
            "water",
            "lava",
            "cod",
            "salmon",
            "tropical",
            "pufferfish",
        ];
        if let Some(kind) = bucket_types.get(usize::from(variant))
            && let Some(t) = r.item_texture(&format!("bucket_{kind}"))
        {
            return Some(Art::Sprite(t));
        }
    }
    if let Some(t) = r.item_texture(name) {
        if !entity_sheet(&t) {
            return Some(Art::Sprite(t));
        }
        if name == "shield" {
            return Some(Art::Shield(t));
        }
        // A skin/atlas for a 3D entity is not an inventory sprite.
    }
    let alias = match name {
        "bow" => "bow_standby",
        "crossbow" => "crossbow_standby",
        "firework_rocket" => "fireworks",
        "water_bucket" => "bucket_water",
        "lava_bucket" => "bucket_lava",
        "cod_bucket" => "bucket_cod",
        "salmon_bucket" => "bucket_salmon",
        "tropical_fish_bucket" => "bucket_tropical",
        "pufferfish_bucket" => "bucket_pufferfish",
        "redstone" => "redstone_dust",
        "compass" => "compass_item",
        "clock" => "clock_item",
        "milk_bucket" => "bucket_milk",
        "powder_snow_bucket" => "bucket_powder_snow",
        "totem_of_undying" => "totem",
        "enchanted_golden_apple" | "appleEnchanted" => "apple_golden",
        "shulker_box" => "undyed_shulker_box",
        _ => "",
    };
    if !alias.is_empty()
        && let Some(t) = r.item_texture(alias)
        && !entity_sheet(&t)
    {
        return Some(Art::Sprite(t));
    }
    // The shulker entity skin is an atlas, not the inventory image. Compose its
    // closed lid and visible base using vanilla geometry.shulker.v1.8.
    let shulker = if name == "shulker_box" {
        [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "silver",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
            "undyed",
        ]
        .get(usize::from(variant))
        .copied()
    } else {
        name.strip_suffix("_shulker_box").map(|color| {
            if color == "light_gray" {
                "silver"
            } else {
                color
            }
        })
    };
    if let Some(color) = shulker
        && let Some(t) = r.entity_texture(&format!("textures/entity/shulker/shulker_{color}"))
    {
        return Some(Art::Shulker(t));
    }
    let material = format!("minecraft_{name}");
    let face = |normal: [i32; 3]| {
        let tex = r
            .carried_texture(name, normal)
            .or_else(|| r.texture_for(&material, normal))?;
        // In the vanilla grass_side TGA alpha is a tint mask, NOT opacity:
        // dirt pixels carry RGB with alpha zero. Prefer the game's baked inventory
        // sprite for this exact source. Custom carried faces remain untouched.
        if matches!(name, "grass" | "grass_block")
            && normal[1] == 0
            && tex
                .source_path
                .path()
                .file_name()
                .is_some_and(|v| v.eq_ignore_ascii_case("grass_side.tga"))
            && let Some(baked) = r.texture("textures/blocks/grass_side_carried")
        {
            return Some(baked);
        }
        Some(tex)
    };
    let side = face([0, 0, -1])?;
    if entity_sheet(&side) {
        return None;
    }
    // Item-facing special shapes must not be inflated to a full cube.
    if name == "barrier"
        || !matches!(
            classify(name),
            ModelFamily::FullBlock | ModelFamily::OrientedFullBlock
        )
    {
        return Some(Art::Sprite(side));
    }
    Some(Art::Cube([
        face([0, 1, 0]).unwrap_or_else(|| side.clone()),
        side.clone(),
        face([1, 0, 0]).unwrap_or(side),
    ]))
}

pub(super) fn pixels(r: &Resolver, id: &str, variant: u8) -> anyhow::Result<RgbaImage> {
    let read = |t: &Texture| -> anyhow::Result<RgbaImage> {
        let data = t.source_path.read_limited(8 << 20)?;
        let tga = t
            .source_path
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tga"));
        let format = if tga {
            ::image::ImageFormat::Tga
        } else {
            ::image::guess_format(&data)?
        };
        let reader = ::image::ImageReader::with_format(std::io::Cursor::new(&data), format);
        let (w, h) = reader.into_dimensions()?;
        anyhow::ensure!(
            w > 0 && h > 0 && w <= 4096 && h <= 16384 && u64::from(w) * u64::from(h) <= 4_194_304,
            "oversized inventory icon"
        );
        let image = bedrock_block_model::obj::decode_texture_image(&data, tga)?.into_rgba8();
        if h > w && h % w == 0 && r.is_flipbook_texture(&t.relative_path) {
            return Ok(imageops::crop_imm(&image, 0, 0, w, w).to_image());
        }
        Ok(image)
    };
    match plan(r, id, variant).ok_or_else(|| anyhow::anyhow!("no inventory art for {}", id))? {
        Art::Sprite(t) => Ok(fit(&read(&t)?)),
        Art::Shield(t) => {
            let src = read(&t)?;
            let (w, h) = src.dimensions();
            anyhow::ensure!(w >= 64 && h >= 64, "undersized shield atlas");
            // Vanilla shield.geo.json: board origin UV(0,0), size [12,22,1], atlas 64×64.
            let front =
                imageops::crop_imm(&src, w / 64, h / 64, 12 * w / 64, 22 * h / 64).to_image();
            Ok(fit(&front))
        }
        Art::Shulker(t) => {
            let atlas = read(&t)?;
            let (w, h) = atlas.dimensions();
            anyhow::ensure!(w >= 64 && h >= 64, "undersized shulker atlas");
            let rect = |x, y, width, height| {
                imageops::crop_imm(
                    &atlas,
                    x * w / 64,
                    y * h / 64,
                    width * w / 64,
                    height * h / 64,
                )
                .to_image()
            };
            let top = rect(16, 0, 16, 16);
            let side = |x| {
                // The lid (y 4..16) overhangs the base (y 0..8). Its cut-outs
                // reveal four rows of base art; they are not holes in the box.
                let mut face = RgbaImage::new(16 * w / 64, 16 * h / 64);
                let base = rect(x, 44, 16, 8);
                imageops::replace(&mut face, &base, 0, i64::from(8 * h / 64));
                let lid = rect(x, 16, 16, 12);
                imageops::overlay(&mut face, &lid, 0, 0);
                face
            };
            Ok(cube(&top, &side(16), &side(32)))
        }
        Art::Cube([top, left, right]) => {
            let t = read(&top)?;
            let l = (left.source_path != top.source_path)
                .then(|| read(&left))
                .transpose()?;
            let r = (right.source_path != top.source_path && right.source_path != left.source_path)
                .then(|| read(&right))
                .transpose()?;
            let l = l.as_ref().unwrap_or(&t);
            let r = if right.source_path == left.source_path {
                l
            } else {
                r.as_ref().unwrap_or(&t)
            };
            Ok(cube(&t, l, r))
        }
    }
}
pub(super) const SIZE: u32 = 48;
fn fit(src: &RgbaImage) -> RgbaImage {
    let max = src.width().max(src.height());
    let resized = imageops::resize(
        src,
        (src.width() * SIZE / max).max(1),
        (src.height() * SIZE / max).max(1),
        FilterType::Nearest,
    );
    let mut out = RgbaImage::new(SIZE, SIZE);
    imageops::replace(
        &mut out,
        &resized,
        i64::from((SIZE - resized.width()) / 2),
        i64::from((SIZE - resized.height()) / 2),
    );
    out
}
pub(super) fn cube(top: &RgbaImage, left: &RgbaImage, right: &RgbaImage) -> RgbaImage {
    RgbaImage::from_fn(SIZE, SIZE, |x, y| {
        let x = (x as f32 + 0.5) / SIZE as f32;
        let y = (y as f32 + 0.5) / SIZE as f32;
        let (src, u, v, shade) = if y < 0.5 - (x - 0.5).abs() / 2. {
            (top, x + 2. * y - 0.5, 2. * y - x + 0.5, 1.)
        } else if x < 0.5 {
            (left, 2. * x, 2. * y - x - 0.5, 0.82)
        } else {
            (right, 2. * x - 1., 2. * y + x - 1.5, 0.67)
        };
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return Rgba([0; 4]);
        }
        let mut p = *src.get_pixel(
            (u * src.width() as f32) as u32,
            (v * src.height() as f32) as u32,
        );
        for c in &mut p.0[..3] {
            *c = (f32::from(*c) * shade).round() as u8;
        }
        p
    })
}
