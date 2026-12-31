use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use image::DynamicImage;
use serde_json::Value;

use crate::json::read_json_file;
use crate::resource::{PackResources, ResourceFile};
use crate::{
    BlockFace, BlockModelError, BlockModelRepository, BlockStateQuery, ModelWarning, Result,
};

pub const MATERIAL_SLOT_SEPARATOR: &str = "__mat_";
pub const FALLBACK_MATERIAL_NAME: &str = "minecraft_unknown";

#[cfg(test)]
mod flipbook_tests;
mod lighting;
mod pbr;
pub use lighting::LocalLightDefinition;
mod material_index;
mod resource_pack;
use material_index::MaterialIndexFile;
pub use pbr::{ObjResolvedPbrTextureSet, PbrTextureLayer};
use resource_pack::ObjResourcePack;

#[derive(Clone, Debug, PartialEq)]
pub struct ObjMaterial {
    pub diffuse_color: [f32; 3],
    pub dissolve: f32,
    pub relative_texture_path: Option<String>,
    pub alpha_texture_path: Option<String>,
    pub texture_tint: Option<[f32; 3]>,
    pub use_texture_alpha: bool,
}

impl ObjMaterial {
    #[must_use]
    pub fn from_preview_color(
        material_name: &str,
        color: [f32; 4],
        relative_texture_path: Option<String>,
    ) -> Self {
        let has_texture = relative_texture_path.is_some();
        let texture_tint = has_texture
            .then(|| material_texture_tint(material_name, color))
            .flatten();
        let use_preview_color =
            texture_tint.is_none() && (!has_texture || uses_preview_tint(material_name));
        let diffuse_color = if use_preview_color {
            [
                color[0].clamp(0.0, 1.0),
                color[1].clamp(0.0, 1.0),
                color[2].clamp(0.0, 1.0),
            ]
        } else {
            [1.0, 1.0, 1.0]
        };
        let dissolve = material_preview_dissolve(material_name, color, use_preview_color);
        let use_texture_alpha = has_texture && material_uses_texture_alpha(material_name);
        let alpha_texture_path = if use_texture_alpha {
            relative_texture_path.as_deref().map(alpha_texture_path)
        } else {
            None
        };
        Self {
            diffuse_color,
            dissolve,
            relative_texture_path,
            alpha_texture_path,
            texture_tint,
            use_texture_alpha,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjExportMaterial {
    /// Loose file or indexed `BRArchive` payload, retained until export completes.
    pub source_texture_path: Option<ResourceFile>,
    pub material: ObjMaterial,
}

impl ObjExportMaterial {
    /// Associates a read-only resource source with an OBJ material. The source
    /// may be a loose file or archived payload; it is read only during export.
    /// Cloning a source retains its archive without copying texture bytes.
    #[must_use]
    pub fn from_preview_color(
        material_name: &str,
        color: [f32; 4],
        source_texture_path: Option<ResourceFile>,
        relative_texture_path: Option<String>,
    ) -> Self {
        Self {
            source_texture_path,
            material: ObjMaterial::from_preview_color(material_name, color, relative_texture_path),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjMaterialSample<'a> {
    pub name: Cow<'a, str>,
    pub color: [f32; 4],
    pub normal: [i32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjTextureCopy {
    /// Read-only source; its logical path need not exist on disk.
    pub source_path: ResourceFile,
    pub relative_path: String,
    pub tint: Option<[f32; 3]>,
    pub alpha_mask: bool,
}

impl ObjTextureCopy {
    #[must_use]
    pub fn png_conversion_required(&self) -> bool {
        true
    }
}

pub fn write_texture_copy(texture_copy: &ObjTextureCopy, target_path: &Path) -> Result<()> {
    let image = read_texture_copy_image(texture_copy)?;
    let image = if texture_copy.alpha_mask {
        alpha_mask_texture_image(image)
    } else if let Some(tint) = texture_copy.tint {
        let tinted = tint_texture_image(image, tint);
        upscale_and_clean_texture_image(tinted)
    } else {
        upscale_and_clean_texture_image(image)
    };
    let mut encoded = Cursor::new(Vec::new());
    image
        .write_to(&mut encoded, image::ImageFormat::Png)
        .map_err(|error| {
            BlockModelError::Message(format!(
                "failed to encode OBJ texture {} as PNG: {error}",
                texture_copy.source_path.path().display()
            ))
        })?;
    std::fs::write(target_path, encoded.into_inner()).map_err(|source| BlockModelError::Write {
        path: target_path.to_path_buf(),
        source,
    })?;
    Ok(())
}

pub fn write_export_files(
    export: &ObjExport,
    obj_path: &Path,
    material_library_path: &Path,
    export_root: &Path,
) -> Result<ObjExportWriteSummary> {
    create_export_directory(export_root)?;
    create_export_parent_directory(obj_path)?;
    create_export_parent_directory(material_library_path)?;

    std::fs::write(obj_path, &export.obj_text).map_err(|source| BlockModelError::Write {
        path: obj_path.to_path_buf(),
        source,
    })?;
    std::fs::write(material_library_path, &export.material_library_text).map_err(|source| {
        BlockModelError::Write {
            path: material_library_path.to_path_buf(),
            source,
        }
    })?;

    for texture_copy in &export.texture_copies {
        let target_path = export_texture_target_path(export_root, &texture_copy.relative_path)?;
        create_export_parent_directory(&target_path)?;
        write_texture_copy(texture_copy, &target_path)?;
    }

    Ok(ObjExportWriteSummary {
        obj_path: obj_path.to_path_buf(),
        material_library_path: material_library_path.to_path_buf(),
        texture_copy_count: export.texture_copies.len(),
    })
}

fn create_export_parent_directory(path: &Path) -> Result<()> {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    create_export_directory(parent)
}

fn create_export_directory(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(path).map_err(|source| BlockModelError::Write {
        path: path.to_path_buf(),
        source,
    })
}

fn export_texture_target_path(export_root: &Path, relative_path: &str) -> Result<PathBuf> {
    let relative_path = Path::new(relative_path);
    let leaves_export_root = relative_path.components().any(|component| {
        matches!(
            component,
            Component::Prefix(_) | Component::RootDir | Component::ParentDir
        )
    });
    if leaves_export_root {
        return Err(BlockModelError::Message(format!(
            "OBJ texture target path must stay inside export root: {}",
            relative_path.display()
        )));
    }
    Ok(export_root.join(relative_path))
}

pub fn read_texture_copy_image(texture_copy: &ObjTextureCopy) -> Result<DynamicImage> {
    let bytes = texture_copy.source_path.read()?;
    let tga = path_extension_eq(texture_copy.source_path.path(), "tga");
    decode_texture_image(&bytes, tga).map_err(|error| {
        BlockModelError::Message(format!(
            "failed to decode OBJ texture {}: {error}",
            texture_copy.source_path.path().display()
        ))
    })
}

/// Decodes a pack texture image from its bytes; `tga` selects the TGA decoder.
///
/// Color-mapped TGA headers may declare alpha bits that their palette cannot
/// carry (the vanilla water normal maps ship a 24-bit palette with an 8-alpha
/// descriptor), which the TGA decoder rejects. The palette entries carry no
/// alpha, so the declaration is bogus: when the direct decode fails, retry a
/// header copy with the alpha bits cleared.
///
/// # Errors
/// Returns the decoder error when both the direct and the retried decode fail.
pub fn decode_texture_image(bytes: &[u8], tga: bool) -> Result<DynamicImage> {
    if !tga {
        return image::load_from_memory(bytes)
            .map_err(|error| BlockModelError::Message(error.to_string()));
    }
    if let Ok(image) = image::load_from_memory_with_format(bytes, image::ImageFormat::Tga) {
        return Ok(image);
    }
    let Some(retried) = tga_without_unreachable_palette_alpha(bytes) else {
        return image::load_from_memory_with_format(bytes, image::ImageFormat::Tga)
            .map_err(|error| BlockModelError::Message(error.to_string()));
    };
    image::load_from_memory_with_format(&retried, image::ImageFormat::Tga)
        .map_err(|error| BlockModelError::Message(error.to_string()))
}

/// Returns a header copy of `bytes` with bogus color-map alpha bits cleared.
///
/// Only color-mapped TGAs (uncompressed or run-length encoded) whose palette
/// entries are 24-bit and whose descriptor claims alpha bits qualify: a 24-bit
/// palette entry cannot carry alpha, so the claimed bits cannot be honored.
fn tga_without_unreachable_palette_alpha(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 18 {
        return None;
    }
    let image_type = bytes[2];
    if !matches!(image_type, 1 | 9) {
        return None;
    }
    if bytes[7] != 24 || bytes[17] & 0x0F == 0 {
        return None;
    }
    let mut retried = bytes.to_vec();
    retried[17] &= 0xF0;
    Some(retried)
}

#[must_use]
pub fn tint_texture_image(image: DynamicImage, tint: [f32; 3]) -> DynamicImage {
    let mut image = image.to_rgba8();
    for pixel in image.pixels_mut() {
        pixel[0] = ((f32::from(pixel[0]) * tint[0]).round()).clamp(0.0, 255.0) as u8;
        pixel[1] = ((f32::from(pixel[1]) * tint[1]).round()).clamp(0.0, 255.0) as u8;
        pixel[2] = ((f32::from(pixel[2]) * tint[2]).round()).clamp(0.0, 255.0) as u8;
    }
    DynamicImage::ImageRgba8(image)
}

#[must_use]
pub fn upscale_and_clean_texture_image(image: DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    if width <= 64 && height <= 64 && width > 0 && height > 0 {
        let scale = (128 / width.max(1)).max(1);
        if scale > 1 {
            return image.resize_exact(
                width * scale,
                height * scale,
                image::imageops::FilterType::Nearest,
            );
        }
    }
    image
}

#[must_use]
pub fn alpha_mask_texture_image(image: DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    let rgba = image.to_rgba8();
    let mut mask = image::RgbaImage::new(width, height);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = if pixel[3] > 10 { 255 } else { 0 };
        // Both luminance and the actual alpha channel carry the cutout mask.
        // OBJ importers may use either interpretation for map_d.
        mask.put_pixel(x, y, image::Rgba([alpha, alpha, alpha, alpha]));
    }
    let mask_image = DynamicImage::ImageRgba8(mask);
    if width <= 64 && height <= 64 && width > 0 && height > 0 {
        let scale = (128 / width.max(1)).max(1);
        if scale > 1 {
            return mask_image.resize_exact(
                width * scale,
                height * scale,
                image::imageops::FilterType::Nearest,
            );
        }
    }
    mask_image
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjExport {
    pub obj_text: String,
    pub material_library_text: String,
    pub texture_copies: Vec<ObjTextureCopy>,
    pub material_count: usize,
    pub textured_material_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjExportTarget {
    pub export_root: PathBuf,
    pub obj_path: PathBuf,
    pub material_library_path: PathBuf,
    pub material_library_name: String,
}

impl ObjExportTarget {
    pub fn from_path(path: &Path) -> Result<Self> {
        let output_stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| {
                BlockModelError::Message(format!(
                    "failed to derive OBJ export directory name from {}",
                    path.display()
                ))
            })?;
        let export_root = path.with_file_name(output_stem);
        let obj_path = export_root.join(format!("{output_stem}.obj"));
        let material_library_path = export_root.join(format!("{output_stem}.mtl"));
        let material_library_name = material_library_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                BlockModelError::Message(format!(
                    "failed to derive OBJ material library name from {}",
                    material_library_path.display()
                ))
            })?
            .to_owned();
        Ok(Self {
            export_root,
            obj_path,
            material_library_path,
            material_library_name,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjExportWriteSummary {
    pub obj_path: PathBuf,
    pub material_library_path: PathBuf,
    pub texture_copy_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedObjMaterial<'a> {
    pub name: Cow<'a, str>,
    pub material: ObjMaterial,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjResolvedTexture {
    /// Read-only source; archive bytes are read on demand by the export writer.
    pub source_path: ResourceFile,
    pub relative_path: String,
    /// Pack root that owns the texture file, for provenance reports and fallback policy.
    pub pack_root: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjFace<'a> {
    pub material: Cow<'a, str>,
    pub positions: [[f32; 3]; 4],
    pub uv: [[f32; 2]; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjMeshFace<'a> {
    pub material: Cow<'a, str>,
    pub color: [f32; 4],
    pub triangle_positions: [[f32; 3]; 6],
    pub uv: [[f32; 2]; 4],
}

pub trait ObjMeshFaceSource {
    fn face_count(&self) -> usize;

    fn face_material(&self, face_index: usize) -> Option<&str>;

    fn face_color(&self, face_index: usize) -> Option<[f32; 4]>;

    fn face_triangle_positions(&self, face_index: usize) -> Option<[[f32; 3]; 6]>;

    fn face_uv(&self, face_index: usize) -> Option<[[f32; 2]; 4]>;
}

#[derive(Clone, Debug)]
pub struct ObjTextureResolver {
    packs: Vec<ObjResourcePack>,
    /// Pack indices in texture lookup priority: the base `vanilla` pack first,
    /// then versioned overlays newest-first.
    pack_lookup_order: Vec<usize>,
    models: BlockModelRepository,
    texture_directory_name: String,
    model_errors: Vec<String>,
    /// Shared versioned material-index cache; `None` until
    /// [`Self::open_material_index`] attaches one. Clones share one cache.
    material_index: Arc<std::sync::Mutex<Option<MaterialIndexFile>>>,
}

impl PartialEq for ObjTextureResolver {
    fn eq(&self, other: &Self) -> bool {
        // The attached cache is runtime state, not resolver identity.
        self.packs == other.packs
            && self.pack_lookup_order == other.pack_lookup_order
            && self.models == other.models
            && self.texture_directory_name == other.texture_directory_name
            && self.model_errors == other.model_errors
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ObjTextureSlot {
    Up,
    Down,
    Side,
}

impl ObjTextureResolver {
    #[must_use]
    pub fn with_pack_roots<I, P>(pack_roots: I, texture_directory_name: &str) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        Self::open_pack_roots(pack_roots, texture_directory_name, true)
    }

    /// Opens the texture indexes without parsing block geometries or generating meshes.
    /// For inventory grids, atlas lookups and simple block-face lookups are sufficient.
    #[must_use]
    pub fn for_item_icons<I, P>(pack_roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        Self::open_pack_roots(pack_roots, "textures", false)
    }

    fn open_pack_roots<I, P>(pack_roots: I, texture_directory_name: &str, load_geometry: bool) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut unique_pack_roots = Vec::new();
        for pack_root in pack_roots {
            let pack_root = pack_root.as_ref().to_path_buf();
            if !unique_pack_roots
                .iter()
                .any(|existing| existing == &pack_root)
            {
                unique_pack_roots.push(pack_root);
            }
        }

        let mut packs = Vec::new();
        let mut models = BlockModelRepository::new();
        let mut model_errors = Vec::new();
        // Texture and definition priority: the unversioned base `vanilla` pack
        // wins over versioned `vanilla_*` overlays, and among overlays newer
        // versions win (roots arrive oldest-first). Merge overlays first so the
        // base pack's definitions are inserted last into the last-wins model
        // repository.
        for base_pass in [false, true] {
            for root in &unique_pack_roots {
                if is_base_vanilla_root(root) != base_pass {
                    continue;
                }
                let indexed = if load_geometry { PackResources::open(root) }
                    else { PackResources::open_for_icons(root) };
                match indexed {
                    Ok(resources) => {
                        if load_geometry && let Err(error) = models.merge_resources(&resources) {
                            model_errors.push(error.to_string());
                        }
                        match ObjResourcePack::load(root.clone(), resources) {
                            Ok(Some(pack)) => {
                                if let Some(error) = &pack.local_light_error {
                                    model_errors.push(error.clone());
                                }
                                packs.push(pack);
                            }
                            Ok(None) => {}
                            Err(error) => model_errors.push(error.to_string()),
                        }
                    }
                    Err(error) => model_errors.push(error.to_string()),
                }
            }
        }

        // Texture file lookup order: base vanilla first, then overlays
        // newest-first (input order is oldest-first, so walk it backwards).
        let pack_lookup_order = {
            let mut order = Vec::with_capacity(packs.len());
            for (index, pack) in packs.iter().enumerate() {
                if pack.is_base_vanilla() {
                    order.push(index);
                }
            }
            for index in (0..packs.len()).rev() {
                if !packs[index].is_base_vanilla() {
                    order.push(index);
                }
            }
            order
        };

        Self {
            packs,
            pack_lookup_order,
            models,
            texture_directory_name: texture_directory_name.to_owned(),
            model_errors,
            material_index: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn with_package_roots<I, P>(package_roots: I, texture_directory_name: &str) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        Self::with_pack_roots(
            crate::resource_pack::vanilla_roots_for_packages(package_roots),
            texture_directory_name,
        )
    }

    pub fn try_with_pack_roots<I, P>(pack_roots: I, texture_directory_name: &str) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut resolver = Self::with_pack_roots(pack_roots, texture_directory_name);
        if let Some(error) = resolver.model_errors.pop() {
            return Err(BlockModelError::Message(error));
        }
        Ok(resolver)
    }

    pub fn try_with_package_roots<I, P>(
        package_roots: I,
        texture_directory_name: &str,
    ) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut resolver = Self::with_package_roots(package_roots, texture_directory_name);
        if let Some(error) = resolver.model_errors.pop() {
            return Err(BlockModelError::Message(error));
        }
        Ok(resolver)
    }

    /// Resolves the engine's red/black "missing texture" placeholder so
    /// renderers can bind it instead of an invisible solid-color fallback.
    #[must_use]
    pub fn missing_texture(&self) -> Option<ObjResolvedTexture> {
        self.texture_path("textures/misc/missing_texture")
            .map(|(pack, path)| pack.resolved_texture(&self.texture_directory_name, path))
    }

    fn resolve_uncached_texture(
        &self,
        material: &str,
        normal: [i32; 3],
    ) -> Option<ObjResolvedTexture> {
        let block = block_texture_name(material);
        let lookup_block = canonical_block_lookup_name(&block);
        let material_texture = material_texture_name(material);
        let material_slot = material_instance_slot(material);
        // The capture catalog stores engine texture aliases only. Resolve
        // them against local resource packs (never a version-indexed path).
        if let Some(alias) = material_slot
            .as_deref()
            .and_then(crate::runtime_capture::decode_texture_slot)
        {
            // Some capture aliases name shared art that a sibling entry owns and
            // that varies by state — the anvil's damage top is a per-block frame
            // of `anvil_top_damaged_x`. The shared table needs the block context,
            // so it resolves first; every other alias keeps the direct path.
            if let Some(texture_key) = shared_slot_texture(&lookup_block, &alias)
                && let Some((pack, path)) = self.texture_path(&texture_key)
            {
                return Some(pack.resolved_texture(&self.texture_directory_name, path));
            }
            // An explicit capture alias must never silently fall back to the
            // block's generic north/top texture on a missing asset.
            return self
                .texture_path(&alias)
                .map(|(pack, path)| pack.resolved_texture(&self.texture_directory_name, path));
        }
        let slot_face = material_slot
            .as_deref()
            .map(BlockFace::parse)
            .filter(|face| !matches!(face, BlockFace::Default | BlockFace::All));
        let requested_face = slot_face
            .or_else(|| material_block_face(material))
            .unwrap_or_else(|| block_face_from_normal(normal));
        // A material named `_side` covers four faces. Blocks such as the lectern and the bell
        // give north/south/east/west different art (front, sides, base, wooden support), so an
        // aggregate material must not overwrite the face the caller asked for. Per-face lookups
        // still fall back to `side`/`*` through `texture_faces`.
        let block_face = if matches!(requested_face, BlockFace::Side) {
            block_face_from_normal(normal)
        } else {
            requested_face
        };
        let lookup_normal = normal_from_block_face(block_face);

        // The 3D map's chest uses the independent 16x16 inventory tiles with the metal
        // rim/latch baked in. Resolve those before the block-entity skin path (which would
        // return the 64x64 `entity/chest/normal.png` and read as plain wood when unwrapped).
        let chest_tile = material_slot.as_deref().and_then(|slot| {
            let prefix = match lookup_block.as_ref() {
                "trapped_chest" => "trapped_chest",
                "ender_chest" => "ender_chest",
                "chest" => "chest",
                _ => return None,
            };
            match slot {
                "up" | "down" => Some(format!("{prefix}_top")),
                "front" => Some(format!("{prefix}_front")),
                "side" => Some(format!("{prefix}_side")),
                _ => None,
            }
        });
        if let Some(key) = chest_tile {
            // 26.60's terrain map omits chest_* keys; bind the file path directly first,
            // then fall back to the terrain alias in packs that define it.
            let direct = format!("textures/blocks/{key}");
            let found = self.texture_path(&direct).or_else(|| self.texture_path(&key));
            if let Some((pack, source_path)) = found {
                return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
            }
        }
        if let Some(resolved) =
            self.block_entity_texture_for(&lookup_block, material_slot.as_deref())
        {
            return Some(resolved);
        }
        if let Some(slot) = material_slot.as_deref()
            && (slot.starts_with("door_") || slot.contains("_door_"))
            && let Some((pack, source_path)) = self.texture_path(&format!("textures/blocks/{slot}"))
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        if is_full_grass_block(&block)
            && let Some(texture_key) = grass_block_texture_key(block_face)
            && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        if material_slot.as_deref() == Some("candle")
            && let Some(candle_block) = cake_candle_block(&lookup_block)
            && let Some(texture_key) = self.resolved_texture_key_for(&candle_block, block_face)
            && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        // A few slots name a terrain material owned by a sibling block entry: the repeater and
        // comparator torches use the shared `repeater_torch` / `comparator_torch` art, which is
        // not part of their own `textures` map.
        if let Some(texture_key) = material_slot.as_deref().and_then(|slot| {
            shared_slot_texture(&lookup_block, slot)
                .or_else(|| shared_spike_segment_texture(&lookup_block, slot))
        }) && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        if let Some(material_slot) = material_slot.as_deref()
            && let Some(texture_key) = self.resolved_texture_key(&lookup_block, material_slot)
            && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        if let Some(texture_key) = self.resolved_texture_key_for(&lookup_block, block_face)
            && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }
        // A per-face material may name a texture the pack does not ship (`bell_stone` is listed
        // in `blocks.json` but absent). Fall back to the block's shared side material before the
        // generic fallbacks, so one missing per-face file does not repaint a whole face.
        if !matches!(block_face, BlockFace::Side)
            && let Some(texture_key) = self.resolved_texture_key_for(&lookup_block, BlockFace::Side)
            && let Some((pack, source_path)) = self.texture_path(&texture_key)
        {
            return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
        }

        for (priority, &pack_index) in self.pack_lookup_order.iter().enumerate() {
            let pack = &self.packs[pack_index];
            if let Some(texture_key) = pack.block_texture_key_for(&lookup_block, lookup_normal)
                && let Some((texture_pack, source_path)) = self.texture_path(&texture_key)
            {
                return Some(
                    texture_pack.resolved_texture(&self.texture_directory_name, source_path),
                );
            }
            // Fallback lookup already searches the entire pack stack. After its first miss,
            // repeating it for every overlay only multiplies identical file probes.
            if priority != 0 {
                continue;
            }
            for texture_key in
                fallback_texture_keys(&material_texture, &lookup_block, lookup_normal)
            {
                if let Some((texture_pack, source_path)) = self.texture_path(&texture_key) {
                    return Some(
                        texture_pack.resolved_texture(&self.texture_directory_name, source_path),
                    );
                }
            }
        }

        None
    }

    /// Resolves a `terrain_texture.json` key from the active pack stack.
    ///
    /// Callers use this for companion textures that a block material does not expose, such as
    /// the grass-side overlay mask that is composited over the dirt side.
    #[must_use]
    pub fn texture(&self, texture_key: &str) -> Option<ObjResolvedTexture> {
        let (pack, source_path) = self.texture_path(texture_key)?;
        Some(pack.resolved_texture(&self.texture_directory_name, source_path))
    }

    /// An explicit inventory-only face from blocks.json, if provided by the active pack.
    /// World and export renderers must continue to use the ordinary block face.
    #[must_use]
    pub fn carried_texture(&self, name: &str, normal: [i32; 3]) -> Option<ObjResolvedTexture> {
        let block = canonical_block_lookup_name(name.strip_prefix("minecraft:").unwrap_or(name));
        self.pack_lookup_order.iter().find_map(|&idx| {
            let key = self.packs[idx].carried_texture_key(&block, normal)?;
            self.texture(&key)
        })
    }

    /// Resolves an inventory icon from the active resource-pack stack.
    ///
    /// The embedded item-id mapping is applied first because Bedrock item ids do not always equal
    /// their icon names (legacy dyes, wood_*/gold_* tools, music discs, ...).
    #[must_use]
    pub fn item_texture(&self, item: &str) -> Option<ObjResolvedTexture> {
        let name = item.strip_prefix("minecraft:").unwrap_or(item);
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return None;
        }
        if let Some(icon) = crate::item_icons::name(name)
            && icon != name
            && let Some(resolved) = self.item_icon_texture(icon)
        {
            return Some(resolved);
        }
        self.item_icon_texture(name)
    }

    fn item_icon_texture(&self, name: &str) -> Option<ObjResolvedTexture> {
        // Item atlas entries and their PNG payloads can live in different packs, exactly like
        // block terrain textures.
        for path in self.pack_lookup_order.iter()
            .filter_map(|&index| self.packs[index].item_texture_key_path(name))
        {
            if let Some((texture_pack, source_path)) = self.texture_path(path) {
                return Some(texture_pack.resolved_texture(&self.texture_directory_name, source_path));
            }
        }
        // Bedrock renamed or dropped a few item icons; keep the canonical art reachable.
        for path in item_texture_alias_paths(name) {
            if let Some((texture_pack, source_path)) = self.texture_path(path) {
                return Some(
                    texture_pack.resolved_texture(&self.texture_directory_name, source_path),
                );
            }
        }
        let fallback = format!("textures/items/{name}");
        let (texture_pack, source_path) = self.texture_path(&fallback)?;
        Some(texture_pack.resolved_texture(&self.texture_directory_name, source_path))
    }

    /// Whether a resolved texture path is an animated flipbook strip in the pack stack.
    #[must_use]
    pub fn is_flipbook_texture(&self, relative_path: &str) -> bool {
        self.packs
            .iter()
            .rev()
            .any(|pack| pack.is_flipbook_texture(relative_path))
    }

    /// Returns the unmodified flipbook definition from the resolved texture's own pack.
    /// Frame timing, ordering, replication and blending remain CPU metadata for the consumer.
    #[must_use]
    pub fn flipbook_definition_for(&self, texture: &ObjResolvedTexture) -> Option<&Value> {
        self.packs
            .iter()
            .find_map(|pack| pack.flipbook_definition(texture))
    }

    #[must_use]
    pub fn model_errors(&self) -> &[String] {
        &self.model_errors
    }

    #[must_use]
    pub fn models(&self) -> &BlockModelRepository {
        &self.models
    }

    /// Resolves hardcoded Bedrock block-entity art (signs, beds) that has no terrain key.
    ///
    /// Bedrock renders signs and beds with engine-defined geometry and keeps their art in
    /// `textures/entity/sign_*.png` and `textures/blocks/bed_*.png`. Material slots
    /// are resolved from native captures, resource packs, or procedural Bedrock shapes.
    fn block_entity_texture_for(
        &self,
        block: &str,
        slot: Option<&str>,
    ) -> Option<ObjResolvedTexture> {
        if is_sign_texture_block(block) {
            for texture_key in sign_texture_aliases(block) {
                if let Some((pack, source_path)) = self.texture_path(&texture_key) {
                    return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
                }
            }
        }
        if is_bed_texture_block(block) {
            let slot = slot?;
            // `bed` keeps the default sprite; `bed_<colour>` carries the dye read from the
            // `Bed` block entity, because Bedrock names every bed block plain `bed`.
            if slot == "bed" || slot.starts_with("bed_") {
                // The bed now comes from the official `geometry.bed` entity model, whose art is
                // the 64x64 `textures/entity/bed/<colour>` sprite bound by bed.entity.json.
                let colour = slot
                    .strip_prefix("bed_")
                    .filter(|colour| !colour.is_empty())
                    .unwrap_or_else(|| bed_colour(block));
                for texture_key in [
                    format!("textures/entity/bed/{colour}"),
                    "textures/entity/bed/white".to_owned(),
                ] {
                    if let Some((pack, source_path)) = self.texture_path(&texture_key) {
                        return Some(
                            pack.resolved_texture(&self.texture_directory_name, source_path),
                        );
                    }
                }
            }
            if slot.starts_with("head_") || slot.starts_with("feet_") {
                let texture_key = format!("textures/blocks/bed_{slot}");
                if let Some((pack, source_path)) = self.texture_path(&texture_key) {
                    return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
                }
            }
        }
        if let Some(texture_key) = chest_entity_texture_key(block) {
            // The in-world chest is an entity box on a 64x64 sheet. `blocks.json` only maps the
            // block-item icons (`chest_top`/`chest_side`/`chest_front`), so the sheet has to be
            // resolved first or every face samples an icon instead of its own unwrapped region.
            if let Some((pack, source_path)) = self.texture_path(texture_key) {
                return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
            }
        }
        if block == "shulker_box" || block.ends_with("_shulker_box") {
            // Body/lid use the 64x64 entity skin; only the very top face uses the 16x16
            // `shulker_top_<color>` tile. Using the top tile on every face made the box a
            // flat coloured cube.
            let color = block
                .strip_suffix("_shulker_box")
                .filter(|color| *color != "undyed")
                .unwrap_or("undyed");
            // Bedrock keeps the legacy dye names for the art: the modern `light_gray` block
            // ships as `silver` (`shulker_silver`, `shulker_top_silver`). Formatting the block
            // suffix directly missed the skin, so those boxes fell back to the 16x16 top tile
            // on every face.
            let color = if color == "light_gray" { "silver" } else { color };
            let is_top = slot.is_none_or(|slot| slot == "up");
            let texture_key = if is_top {
                format!("textures/blocks/shulker_top_{color}")
            } else {
                format!("textures/entity/shulker/shulker_{color}")
            };
            if let Some((pack, source_path)) = self.texture_path(&texture_key) {
                return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
            }
        }
        if let Some(texture_key) = skull_entity_texture_key(block) {
            if let Some((pack, source_path)) = self.texture_path(texture_key) {
                return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
            }
        }
        if block.ends_with("copper_golem_statue") {
            // The statue is an entity model unwrapped from the 64x64 golem skin; `blocks.json`
            // only maps the item icon, so the skin has to win over the copper block tile.
            let wear = if block.contains("oxidized") {
                "_oxidized"
            } else if block.contains("weathered") {
                "_weathered"
            } else if block.contains("exposed") {
                "_exposed"
            } else {
                ""
            };
            for texture_key in [
                format!("textures/entity/copper_golem/copper_golem{wear}"),
                "textures/entity/copper_golem/copper_golem".to_owned(),
            ] {
                if let Some((pack, source_path)) = self.texture_path(&texture_key) {
                    return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
                }
            }
        }
        if matches!(block, "banner" | "standing_banner" | "wall_banner") || block.ends_with("_banner") {
            // `blocks.json` lists banners as `planks`; the cloth art is the entity banner
            // texture. Resolve it before the placeholder wins.
            for texture_key in ["entity/banner/banner_base", "entity/banner/banner"] {
                if let Some((pack, source_path)) = self.texture_path(texture_key) {
                    return Some(pack.resolved_texture(&self.texture_directory_name, source_path));
                }
            }
        }
        None
    }

    /// Resolves a loose entity texture key such as `entity/banner/banner_base`.
    ///
    /// Block-entity art lives outside `terrain_texture.json`, so callers that composite their own
    /// sheet (banner dye and patterns) need the same path lookup the slot resolver uses.
    #[must_use]
    pub fn entity_texture(&self, texture_key: &str) -> Option<ObjResolvedTexture> {
        let (pack, source_path) = self.texture_path(texture_key)?;
        Some(pack.resolved_texture(&self.texture_directory_name, source_path))
    }

    fn resolved_texture_key_for(&self, block: &str, face: BlockFace) -> Option<String> {
        let state = BlockStateQuery::new(block_identifier(block));
        let resolved = self.models.resolve_block(&state);
        if resolved
            .warnings
            .iter()
            .any(|warning| matches!(warning, ModelWarning::MissingBlockDefinition(_)))
        {
            return None;
        }
        texture_faces(face)
            .iter()
            .find_map(|face| resolved.face_textures.get(face))
            .map(|texture| texture.key.clone())
            .or_else(|| {
                material_slots(face)
                    .iter()
                    .find_map(|slot| resolved.materials.get(*slot))
                    .and_then(|material| material.texture_key.clone())
            })
    }

    fn resolved_texture_key(&self, block: &str, slot: &str) -> Option<String> {
        let state = BlockStateQuery::new(block_identifier(block));
        let resolved = self.models.resolve_block(&state);
        if resolved
            .warnings
            .iter()
            .any(|warning| matches!(warning, ModelWarning::MissingBlockDefinition(_)))
        {
            return None;
        }
        if let Some(texture_key) = resolved
            .materials
            .get(slot)
            .and_then(|material| material.texture_key.clone())
        {
            return Some(texture_key);
        }
        if let Some(face) = material_slot_block_face(slot)
            && let Some(texture_key) = texture_faces(face)
                .iter()
                .find_map(|face| resolved.face_textures.get(face))
                .map(|texture| texture.key.clone())
        {
            return Some(texture_key);
        }
        material_slot_candidate_list(slot)
            .iter()
            .find_map(|slot| resolved.materials.get(*slot))
            .and_then(|material| material.texture_key.clone())
    }

    fn texture_path(&self, texture_key: &str) -> Option<(&ObjResourcePack, ResourceFile)> {
        // Key resolution and file lookup may live in different packs: 26.40 keeps modern
        // blocks.json/terrain_texture mappings in versioned overlays while the PNG/TGA payload
        // stays in the vanilla base pack. A high-priority override may also map the key to a
        // missing texture, so every mapping is tried in priority order before giving up.
        // A `#<n>` suffix selects one variant of a terrain-texture array (frame n), which is how
        // stage-driven slots (dried ghast, egg cracks) bind their own frame.
        let (texture_key, variant_index) = match texture_key.rsplit_once('#') {
            Some((key, index)) if index.bytes().all(|b| b.is_ascii_digit()) => {
                (key, index.parse::<usize>().ok())
            }
            _ => (texture_key, None),
        };
        let mut mappings = self
            .pack_lookup_order
            .iter()
            .filter_map(|&index| {
                let paths = self.packs[index].texture_key_paths(texture_key)?;
                match variant_index {
                    Some(frame) if frame > 0 => paths.get(frame).cloned(),
                    _ => paths.first().cloned(),
                }
            })
            .collect::<Vec<_>>();
        if mappings.is_empty() {
            mappings.push(texture_key.to_owned());
        }
        for texture_path in &mappings {
            let normalized = normalize_texture_key(texture_path);
            for relative in texture_candidate_relatives(&normalized) {
                for path in [
                    PathBuf::from("textures").join(&relative),
                    PathBuf::from(&relative),
                ] {
                    for pack in self
                        .pack_lookup_order
                        .iter()
                        .map(|&index| &self.packs[index])
                    {
                        if let Some(file) = pack.texture_file(&path) {
                            return Some((pack, file));
                        }
                    }
                }
            }
        }
        None
    }
}

#[must_use]
pub fn material_library_string<'a>(
    materials: impl IntoIterator<Item = NamedObjMaterial<'a>>,
) -> String {
    let materials = materials.into_iter();
    let (lower_bound, _) = materials.size_hint();
    let mut output = String::with_capacity(lower_bound.saturating_mul(160).saturating_add(64));
    output.push_str("# bedrock-block-model OBJ MTL export\n");
    for NamedObjMaterial { name, material } in materials {
        let _ = writeln!(output, "newmtl {name}");
        let _ = writeln!(
            output,
            "Kd {:.6} {:.6} {:.6}",
            material.diffuse_color[0], material.diffuse_color[1], material.diffuse_color[2]
        );
        output.push_str("Ka 0.000000 0.000000 0.000000\n");
        output.push_str("Ks 0.000000 0.000000 0.000000\n");
        let dissolve = material.dissolve.clamp(0.0, 1.0);
        let _ = writeln!(output, "d {dissolve:.6}");
        if material.use_texture_alpha || dissolve < 1.0 {
            output.push_str("illum 4\n");
            let _ = writeln!(output, "Tf 1.000000 1.000000 1.000000");
        }
        if let Some(texture_path) = &material.relative_texture_path {
            let _ = writeln!(output, "map_Kd {texture_path}");
            if material.use_texture_alpha {
                let alpha_texture_path = material
                    .alpha_texture_path
                    .as_deref()
                    .unwrap_or(texture_path);
                // map_d without parser-specific options is recognized by Blender and
                // standard OBJ readers; the mask stores matching RGB and A values.
                let _ = writeln!(output, "map_d {alpha_texture_path}");
            }
        }
        output.push('\n');
    }
    output
}

#[must_use]
pub fn export_material_library<K: AsRef<str>>(
    materials: &BTreeMap<K, ObjExportMaterial>,
) -> String {
    material_library_string(materials.iter().map(|(name, material)| NamedObjMaterial {
        name: Cow::Borrowed(name.as_ref()),
        material: material.material.clone(),
    }))
}

/// Header fields shared by every OBJ document: the comment line, the
/// material-library name (`mtllib`) and the object name (`o`).
///
/// Bundling them keeps the export entry points to "action + source + optional
/// progress" instead of a positional chain that grows with every new option.
#[derive(Clone, Copy, Debug)]
pub struct ObjDocumentHeader<'a> {
    pub comment: &'a str,
    pub material_library_name: &'a str,
    pub object_name: &'a str,
}

#[must_use]
pub fn document_string<'a>(
    header: &ObjDocumentHeader<'_>,
    parts: impl IntoIterator<Item = &'a str>,
) -> String {
    let parts = parts.into_iter();
    let (lower_bound, _) = parts.size_hint();
    let mut output = String::with_capacity(
        lower_bound
            .saturating_mul(192)
            .saturating_add(header.comment.len())
            .saturating_add(header.material_library_name.len())
            .saturating_add(header.object_name.len())
            .saturating_add(64),
    );
    output.push_str("# ");
    output.push_str(header.comment);
    output.push('\n');
    output.push_str("mtllib ");
    output.push_str(header.material_library_name);
    output.push('\n');
    output.push_str("o ");
    output.push_str(header.object_name);
    output.push('\n');
    for part in parts {
        output.push_str(part);
    }
    output
}

/// Builds an export from already rendered OBJ body parts.
#[must_use]
pub fn export_parts<'a, K: AsRef<str>>(
    header: &ObjDocumentHeader<'_>,
    materials: &BTreeMap<K, ObjExportMaterial>,
    parts: impl IntoIterator<Item = &'a str>,
) -> ObjExport {
    let material_library_text = export_material_library(materials);
    let texture_copies = texture_copies(materials.values());
    let textured_material_count = materials
        .values()
        .filter(|material| material.source_texture_path.is_some())
        .count();
    let obj_text = document_string(header, parts);

    ObjExport {
        obj_text,
        material_library_text,
        texture_copies,
        material_count: materials.len(),
        textured_material_count,
    }
}

/// Culls hidden faces, renders each group and reports `(completed, total)` parts.
#[must_use]
pub fn export_face_groups<'a, G>(
    header: &ObjDocumentHeader<'_>,
    face_groups: G,
    resolver: &ObjTextureResolver,
    mut progress: impl FnMut(usize, usize),
) -> ObjExport
where
    G: IntoIterator<Item = Vec<ObjMeshFace<'a>>>,
{
    let mut face_groups = face_groups.into_iter().collect::<Vec<_>>();
    cull_hidden_mesh_faces(&mut face_groups);
    let materials = mesh_face_materials(
        face_groups.iter().flat_map(|faces| faces.iter().cloned()),
        resolver,
    );
    let offsets = vertex_offsets(face_groups.iter().map(Vec::len));
    let total_parts = face_groups.len().max(1);
    progress(0, total_parts);

    let mut parts = Vec::with_capacity(face_groups.len());
    for (index, (faces, vertex_offset)) in face_groups.into_iter().zip(offsets).enumerate() {
        parts.push(mesh_faces_string(faces, vertex_offset));
        progress(index + 1, total_parts);
    }

    export_parts(header, &materials, parts.iter().map(String::as_str))
}

/// Converts each face source into groups and exports them through [`export_face_groups`].
#[must_use]
pub fn export_face_sources<'a, S, F>(
    header: &ObjDocumentHeader<'_>,
    face_sources: F,
    resolver: &ObjTextureResolver,
    progress: impl FnMut(usize, usize),
) -> ObjExport
where
    S: ObjMeshFaceSource + ?Sized + 'a,
    F: IntoIterator<Item = &'a S>,
{
    let face_groups = face_sources
        .into_iter()
        .map(mesh_faces_from_source)
        .collect::<Vec<_>>();
    export_face_groups(header, face_groups, resolver, progress)
}

pub fn cull_hidden_mesh_faces(face_groups: &mut [Vec<ObjMeshFace<'_>>]) {
    let mut hidden = face_groups
        .iter()
        .map(|faces| vec![false; faces.len()])
        .collect::<Vec<_>>();
    let mut candidates: BTreeMap<ObjHiddenFaceKey, Vec<ObjHiddenFaceRef>> = BTreeMap::new();

    for (group_index, faces) in face_groups.iter().enumerate() {
        for (face_index, face) in faces.iter().enumerate() {
            if !mesh_face_can_be_hidden(face) {
                continue;
            }
            let Some(normal) = mesh_face_normal(face) else {
                continue;
            };
            let key = hidden_face_key(face);
            candidates.entry(key).or_default().push(ObjHiddenFaceRef {
                group_index,
                face_index,
                normal,
            });
        }
    }

    for refs in candidates.values() {
        for (left_index, left) in refs.iter().enumerate() {
            if hidden[left.group_index][left.face_index] {
                continue;
            }
            for right in refs.iter().skip(left_index + 1) {
                if hidden[right.group_index][right.face_index] {
                    continue;
                }
                if normals_are_opposite(left.normal, right.normal) {
                    hidden[left.group_index][left.face_index] = true;
                    hidden[right.group_index][right.face_index] = true;
                    break;
                }
            }
        }
    }

    for (faces, hidden_faces) in face_groups.iter_mut().zip(hidden) {
        let mut index = 0usize;
        faces.retain(|_| {
            let keep = !hidden_faces[index];
            index += 1;
            keep
        });
    }
}

#[must_use]
pub fn mesh_faces_from_source(source: &(impl ObjMeshFaceSource + ?Sized)) -> Vec<ObjMeshFace<'_>> {
    let mut faces = Vec::with_capacity(source.face_count());
    for face_index in 0..source.face_count() {
        let Some(material) = source.face_material(face_index) else {
            continue;
        };
        let Some(color) = source.face_color(face_index) else {
            continue;
        };
        let Some(triangle_positions) = source.face_triangle_positions(face_index) else {
            continue;
        };
        // A missing UV affects texturing, not the existence of the geometry.
        // The previous early-continue removed valid model faces from OBJ exports.
        let uv = source.face_uv(face_index).unwrap_or_else(|| {
            default_face_uvs_from_corners(&[
                triangle_positions[0],
                triangle_positions[1],
                triangle_positions[2],
                triangle_positions[5],
            ])
        });
        faces.push(ObjMeshFace {
            material: Cow::Borrowed(material),
            color,
            triangle_positions,
            uv,
        });
    }
    faces
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct ObjHiddenFaceKey {
    vertices: [[i64; 3]; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ObjHiddenFaceRef {
    group_index: usize,
    face_index: usize,
    normal: [i32; 3],
}

fn mesh_face_can_be_hidden(face: &ObjMeshFace<'_>) -> bool {
    face.color[3] >= 0.999 && !material_uses_texture_alpha(face.material.as_ref())
}

fn mesh_face_normal(face: &ObjMeshFace<'_>) -> Option<[i32; 3]> {
    face_normal_from_triangle(
        face.triangle_positions[0],
        face.triangle_positions[1],
        face.triangle_positions[2],
    )
}

fn hidden_face_key(face: &ObjMeshFace<'_>) -> ObjHiddenFaceKey {
    let mut vertices = [
        quantized_position(face.triangle_positions[0]),
        quantized_position(face.triangle_positions[1]),
        quantized_position(face.triangle_positions[2]),
        quantized_position(face.triangle_positions[5]),
    ];
    vertices.sort_unstable();
    ObjHiddenFaceKey { vertices }
}

#[allow(clippy::cast_possible_truncation)]
fn quantized_position(position: [f32; 3]) -> [i64; 3] {
    const SCALE: f32 = 1_000_000.0;
    [
        (position[0] * SCALE).round() as i64,
        (position[1] * SCALE).round() as i64,
        (position[2] * SCALE).round() as i64,
    ]
}

fn normals_are_opposite(left: [i32; 3], right: [i32; 3]) -> bool {
    left[0] == -right[0] && left[1] == -right[1] && left[2] == -right[2]
}

#[must_use]
pub fn vertex_offsets(face_counts: impl IntoIterator<Item = usize>) -> Vec<usize> {
    let mut next_offset = 1usize;
    face_counts
        .into_iter()
        .map(|face_count| {
            let offset = next_offset;
            next_offset = next_offset.saturating_add(face_count.saturating_mul(4));
            offset
        })
        .collect()
}

#[must_use]
pub fn faces_string<'a>(
    faces: impl IntoIterator<Item = ObjFace<'a>>,
    vertex_offset: usize,
) -> String {
    let faces = faces.into_iter();
    let (lower_bound, _) = faces.size_hint();
    let mut output = String::with_capacity(lower_bound.saturating_mul(192));
    let mut current_material: Option<String> = None;
    for (face_index, face) in faces.enumerate() {
        if current_material.as_deref() != Some(face.material.as_ref()) {
            output.push_str("usemtl ");
            output.push_str(face.material.as_ref());
            output.push('\n');
            current_material = Some(face.material.into_owned());
        }
        for position in face.positions {
            push_vertex(&mut output, position);
        }
        push_texcoords(&mut output, &face.uv);
        let a = vertex_offset.saturating_add(face_index.saturating_mul(4));
        let b = a.saturating_add(1);
        let c = a.saturating_add(2);
        let d = a.saturating_add(3);
        push_quad_face(&mut output, a, b, c, d);
    }
    output
}

#[must_use]
pub fn mesh_faces_string<'a>(
    faces: impl IntoIterator<Item = ObjMeshFace<'a>>,
    vertex_offset: usize,
) -> String {
    faces_string(faces.into_iter().map(face_from_mesh_face), vertex_offset)
}

#[must_use]
pub fn default_face_uvs_from_corners(corners: &[[f32; 3]; 4]) -> [[f32; 2]; 4] {
    let u_span = vec3_distance(corners[1], corners[0]).max(1.0);
    let v_span = vec3_distance(corners[3], corners[0]).max(1.0);
    [[0.0, 0.0], [u_span, 0.0], [u_span, v_span], [0.0, v_span]]
}

#[must_use]
pub fn face_normal_from_triangle(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<[i32; 3]> {
    let normal = vec3_normalize(vec3_cross(vec3_sub(b, a), vec3_sub(c, a)));
    let axis = (0..3).max_by(|left, right| {
        normal[*left]
            .abs()
            .partial_cmp(&normal[*right].abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let mut result = [0, 0, 0];
    result[axis] = if normal[axis].is_sign_negative() {
        -1
    } else {
        1
    };
    Some(result)
}

#[must_use]
pub fn export_materials<'a>(
    samples: impl IntoIterator<Item = ObjMaterialSample<'a>>,
    resolver: &ObjTextureResolver,
) -> BTreeMap<String, ObjExportMaterial> {
    let mut materials = BTreeMap::new();
    for sample in samples {
        let material_name = sample.name.into_owned();
        materials.entry(material_name).or_insert_with_key(|name| {
            let resolved_texture = resolver.texture_for(name, sample.normal);
            ObjExportMaterial::from_preview_color(
                name,
                sample.color,
                resolved_texture
                    .as_ref()
                    .map(|texture| texture.source_path.clone()),
                resolved_texture.map(|texture| texture.relative_path),
            )
        });
    }
    materials
}

#[must_use]
pub fn mesh_face_materials<'a>(
    faces: impl IntoIterator<Item = ObjMeshFace<'a>>,
    resolver: &ObjTextureResolver,
) -> BTreeMap<String, ObjExportMaterial> {
    export_materials(
        faces.into_iter().map(material_sample_from_mesh_face),
        resolver,
    )
}

#[must_use]
pub fn texture_copies<'a>(
    materials: impl IntoIterator<Item = &'a ObjExportMaterial>,
) -> Vec<ObjTextureCopy> {
    let mut texture_copies = Vec::new();
    for material in materials {
        let Some(source_path) = material.source_texture_path.clone() else {
            continue;
        };
        if let Some(relative_path) = material.material.relative_texture_path.clone() {
            texture_copies.push(ObjTextureCopy {
                source_path: source_path.clone(),
                relative_path,
                tint: material.material.texture_tint,
                alpha_mask: false,
            });
        }
        if let Some(relative_path) = material.material.alpha_texture_path.clone() {
            texture_copies.push(ObjTextureCopy {
                source_path,
                relative_path,
                tint: None,
                alpha_mask: true,
            });
        }
    }
    texture_copies
}

#[must_use]
pub fn face_texture_slot_suffix(normal: [i32; 3]) -> &'static str {
    match face_texture_slot(normal) {
        ObjTextureSlot::Up => "up",
        ObjTextureSlot::Down => "down",
        ObjTextureSlot::Side => "side",
    }
}

#[must_use]
pub fn material_name(block: &str) -> String {
    let mut material = String::with_capacity(block.len().saturating_add(8));
    for character in block.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
            material.push(character);
        } else {
            material.push('_');
        }
    }
    let material = material.trim_matches('_');
    if material.is_empty() {
        FALLBACK_MATERIAL_NAME.to_owned()
    } else {
        material.to_owned()
    }
}

#[must_use]
pub fn face_material_name(base: &str, normal: [i32; 3]) -> String {
    format!("{base}_{}", face_texture_slot_suffix(normal))
}

#[must_use]
pub fn slot_material_name(base: &str, slot: &str) -> String {
    format!(
        "{base}{MATERIAL_SLOT_SEPARATOR}{}",
        material_slot_component(slot)
    )
}

/// Material name for one model plane: the slot variant when the plane names a
/// material slot, otherwise the face variant derived from its normal.
#[must_use]
pub fn plane_material_name(base: &str, normal: [i32; 3], material_slot: Option<&str>) -> String {
    if let Some(slot) = material_slot {
        slot_material_name(base, slot)
    } else {
        face_material_name(base, normal)
    }
}

#[must_use]
pub fn material_slot_component(slot: &str) -> String {
    let slot = slot.trim();
    if slot == "*" {
        return "default".to_string();
    }
    let mut component = String::with_capacity(slot.len());
    for character in slot.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
            component.push(character);
        } else {
            component.push('_');
        }
    }
    let component = component.trim_matches('_');
    if component.is_empty() {
        "default".to_string()
    } else {
        component.to_string()
    }
}

fn face_from_mesh_face<'a>(face: ObjMeshFace<'a>) -> ObjFace<'a> {
    ObjFace {
        material: face.material,
        positions: [
            face.triangle_positions[0],
            face.triangle_positions[1],
            face.triangle_positions[2],
            face.triangle_positions[5],
        ],
        uv: face.uv,
    }
}

fn material_sample_from_mesh_face(face: ObjMeshFace<'_>) -> ObjMaterialSample<'static> {
    let normal = face_normal_from_triangle(
        face.triangle_positions[0],
        face.triangle_positions[1],
        face.triangle_positions[2],
    )
    .unwrap_or([0, 1, 0]);
    ObjMaterialSample {
        name: Cow::Owned(face.material.into_owned()),
        color: face.color,
        normal,
    }
}

fn push_vertex(output: &mut String, position: [f32; 3]) {
    let _ = writeln!(
        output,
        "v {:.6} {:.6} {:.6}",
        position[0], position[1], position[2]
    );
}

fn push_texcoords(output: &mut String, uv: &[[f32; 2]; 4]) {
    for [u, v] in uv {
        let _ = writeln!(output, "vt {:.6} {:.6}", u.max(0.0), v.max(0.0));
    }
}

fn push_quad_face(output: &mut String, a: usize, b: usize, c: usize, d: usize) {
    let _ = writeln!(output, "f {a}/{a} {b}/{b} {c}/{c} {d}/{d}");
}

fn vec3_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    vec3_length_squared(vec3_sub(a, b)).sqrt()
}

fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec3_length_squared(value: [f32; 3]) -> f32 {
    value[0].mul_add(value[0], value[1].mul_add(value[1], value[2] * value[2]))
}

fn vec3_normalize(value: [f32; 3]) -> [f32; 3] {
    let length = vec3_length_squared(value).sqrt().max(0.0001);
    [value[0] / length, value[1] / length, value[2] / length]
}

#[must_use]
pub fn alpha_texture_path(relative_texture_path: &str) -> String {
    let slash_index = relative_texture_path
        .rfind('/')
        .map_or(0, |index| index + 1);
    let file_name = &relative_texture_path[slash_index..];
    let extension_index = file_name
        .rfind('.')
        .map(|index| slash_index + index)
        .unwrap_or(relative_texture_path.len());
    let stem = &relative_texture_path[..extension_index];
    let extension = &relative_texture_path[extension_index..];
    if stem.ends_with("_alpha") {
        relative_texture_path.to_owned()
    } else {
        format!("{stem}_alpha{extension}")
    }
}

#[must_use]
pub fn uses_preview_tint(material_name: &str) -> bool {
    let block = block_texture_name(material_name);
    is_water_block(&block)
        || is_lava_block(&block)
        || block == "redstone_wire"
        || block == "portal"
        || block == "nether_portal"
        || block == "end_portal"
        || block == "glass"
        || block.contains("stained_glass")
        || block.contains("glass_pane")
        || block.contains("grate")
        || block.contains("grass")
        || block.contains("leaves")
        || block.contains("leaf")
        || block.contains("foliage")
}

#[must_use]
pub fn material_texture_tint(material_name: &str, color: [f32; 4]) -> Option<[f32; 3]> {
    let block = block_texture_name(material_name);
    if is_water_block(&block) {
        return Some([0.267, 0.686, 0.961]);
    }
    // The cauldron liquid is the vanilla grey sheet; the standard water colour replaces the
    // biome sample the full water blocks use, since the cauldron is not itself a water block.
    if block == "cauldron"
        && material_instance_slot(material_name).as_deref() == Some("cauldron_water")
    {
        return Some([0.267, 0.686, 0.961]);
    }
    if !biome_tint_applies(material_name) {
        return None;
    }
    let tint = [
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
    ];
    if biome_tint_color_is_visible(tint) {
        Some(tint)
    } else if block.contains("leaves") || block.contains("leaf") || block.contains("foliage") {
        Some([0.29, 0.61, 0.20])
    } else {
        Some([0.48, 0.74, 0.32])
    }
}

fn material_preview_dissolve(material_name: &str, color: [f32; 4], use_preview_color: bool) -> f32 {
    let block = block_texture_name(material_name);
    if is_water_block(&block) {
        return 0.65;
    }
    if use_preview_color {
        color[3].clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[must_use]
pub fn biome_tint_applies(material_name: &str) -> bool {
    let block = block_texture_name(material_name);
    let texture_name = material_texture_name(material_name);
    if is_full_grass_block(&block) {
        // Only the top face (grass_up) gets biome tint.
        // Side faces use grass_side_carried which already has blended color baked in.
        // Bottom face (dirt) is never tinted.
        return texture_name.ends_with("_up")
            || material_instance_slot(material_name)
                .as_deref()
                .is_some_and(is_top_material_slot);
    }
    is_biome_tinted_plant_or_foliage(&block)
}

#[must_use]
pub fn material_uses_texture_alpha(material_name: &str) -> bool {
    let block = block_texture_name(material_name);
    let texture_name = material_texture_name(material_name);
    if is_full_grass_block(&block) {
        return texture_name.ends_with("_side")
            || texture_name.ends_with("_side_carried")
            || texture_name.ends_with("_snowed")
            || material_instance_slot(material_name)
                .as_deref()
                .is_some_and(is_side_material_slot);
    }
    if is_foliage_block(&block) {
        return !texture_name.ends_with("_opaque");
    }
    if block == "cauldron" {
        // Only the liquid sheet is half-transparent; the metal body stays opaque.
        return material_instance_slot(material_name).as_deref() == Some("cauldron_water");
    }
    if is_cross_plant(&block) || is_transparent_detail_block(&block) {
        return true;
    }
    if block == "web" || block == "cobweb" || block == "redstone_wire" {
        return true;
    }
    block == "iron_bars"
        || block == "glass"
        || block == "glass_pane"
        || block.contains("stained_glass")
        || block.contains("glass_pane")
        || block == "portal"
        || block == "nether_portal"
        || block == "end_portal"
        || block.contains("grass")
        || block.contains("flower")
        || block.contains("sapling")
        || block.contains("fern")
        || block.contains("vine")
        || block.contains("coral")
        || block.contains("kelp")
        || block.contains("seagrass")
        || block.contains("mushroom")
        || block.contains("torch")
        || block.contains("lantern")
        || block.contains("candle")
        || block.contains("ladder")
        || block.contains("door")
        || block.contains("trapdoor")
        || block.contains("rail")
        || block.contains("chain")
        || block.contains("bars")
        || block.contains("pane")
        || block.contains("grate")
        || block.contains("fence")
        || block.contains("gate")
        || block.contains("scaffold")
        || is_water_block(&block)
        || is_lava_block(&block)
        || block.contains("banner")
        || block.contains("sign")
}

/// Relative texture paths used when Bedrock no longer stores an item icon under its item id.
#[must_use]
pub fn item_texture_alias_paths(item: &str) -> &'static [&'static str] {
    match item {
        "firework_star" => &["textures/items/fireworks_charge"],
        "ink_sac" => &[
            "textures/items/dye_powder_black",
            "textures/items/dye_powder_black_new",
        ],
        "filled_map" => &["textures/map/map_background"],
        "black_dye" => &[
            "textures/items/dye_powder_black_new",
            "textures/items/dye_powder_black",
        ],
        _ => &[],
    }
}

#[must_use]
pub fn block_texture_name(material: &str) -> String {
    let material_base = material_base(material);
    let material = material_base
        .strip_prefix("minecraft_")
        .unwrap_or(material_base)
        .trim_end_matches("_up")
        .trim_end_matches("_down")
        .trim_end_matches("_side")
        .trim_end_matches("_north")
        .trim_end_matches("_south")
        .trim_end_matches("_east")
        .trim_end_matches("_west")
        .replace('-', "_");
    if let Some(stripped) = material.strip_prefix("minecraft:") {
        stripped.to_owned()
    } else {
        material
    }
}

#[must_use]
pub fn material_texture_name(material: &str) -> String {
    let material_base = material_base(material);
    material_base
        .strip_prefix("minecraft_")
        .unwrap_or(material_base)
        .replace('-', "_")
}

#[must_use]
pub fn material_base(material: &str) -> &str {
    material
        .split_once(MATERIAL_SLOT_SEPARATOR)
        .map_or(material, |(base, _)| base)
}

#[must_use]
pub fn block_identifier(block: &str) -> String {
    if block.contains(':') {
        block.to_owned()
    } else {
        format!("minecraft:{block}")
    }
}

#[must_use]
pub fn canonical_block_lookup_name(block: &str) -> Cow<'_, str> {
    match block {
        "grass_block" => Cow::Borrowed("grass"),
        "flowing_water" | "water_still" | "water_flow" | "still_water" | "flowing_water_grey"
        | "still_water_grey" => Cow::Borrowed("water"),
        "flowing_lava" | "lava_still" | "lava_flow" | "still_lava" => Cow::Borrowed("lava"),
        "short_grass" => Cow::Borrowed("tallgrass"),
        // Oak keeps the legacy shared block names in `blocks.json`; only the other wood
        // variants have per-wood entries. Without this remap oak doors and trapdoors resolved
        // no texture at all. Signs are handled by their own wood-alias path.
        "oak_door" => Cow::Borrowed("wooden_door"),
        "oak_trapdoor" => Cow::Borrowed("trapdoor"),
        _ => Cow::Borrowed(block),
    }
}

#[must_use]
pub fn material_instance_slot(material: &str) -> Option<Cow<'_, str>> {
    let (_, slot) = material.split_once(MATERIAL_SLOT_SEPARATOR)?;
    let slot = slot.trim();
    if slot.is_empty() {
        None
    } else if slot == "default" {
        Some(Cow::Borrowed("*"))
    } else {
        Some(Cow::Borrowed(slot))
    }
}

#[must_use]
pub fn material_block_face(material: &str) -> Option<BlockFace> {
    let normalized = material_texture_name(material);
    if normalized.ends_with("_up") {
        Some(BlockFace::Up)
    } else if normalized.ends_with("_down") {
        Some(BlockFace::Down)
    } else if normalized.ends_with("_north") {
        Some(BlockFace::North)
    } else if normalized.ends_with("_south") {
        Some(BlockFace::South)
    } else if normalized.ends_with("_east") {
        Some(BlockFace::East)
    } else if normalized.ends_with("_west") {
        Some(BlockFace::West)
    } else if normalized.ends_with("_side") {
        Some(BlockFace::Side)
    } else {
        None
    }
}

#[must_use]
pub fn block_face_from_normal(normal: [i32; 3]) -> BlockFace {
    match normal {
        [0, 1, 0] => BlockFace::Up,
        [0, -1, 0] => BlockFace::Down,
        [1, 0, 0] => BlockFace::East,
        [-1, 0, 0] => BlockFace::West,
        [0, 0, 1] => BlockFace::South,
        [0, 0, -1] => BlockFace::North,
        _ => BlockFace::Default,
    }
}

#[must_use]
pub fn normal_from_block_face(face: BlockFace) -> [i32; 3] {
    match face {
        BlockFace::Up => [0, 1, 0],
        BlockFace::Down => [0, -1, 0],
        BlockFace::East => [1, 0, 0],
        BlockFace::West => [-1, 0, 0],
        BlockFace::South | BlockFace::Side | BlockFace::All | BlockFace::Default => [0, 0, 1],
        BlockFace::North => [0, 0, -1],
    }
}

#[must_use]
pub fn texture_faces(face: BlockFace) -> &'static [BlockFace] {
    match face {
        BlockFace::Up => &[BlockFace::Up, BlockFace::All, BlockFace::Default],
        BlockFace::Down => &[BlockFace::Down, BlockFace::All, BlockFace::Default],
        BlockFace::North => &[
            BlockFace::North,
            BlockFace::Side,
            BlockFace::All,
            BlockFace::Default,
        ],
        BlockFace::South => &[
            BlockFace::South,
            BlockFace::Side,
            BlockFace::All,
            BlockFace::Default,
        ],
        BlockFace::East => &[
            BlockFace::East,
            BlockFace::Side,
            BlockFace::All,
            BlockFace::Default,
        ],
        BlockFace::West => &[
            BlockFace::West,
            BlockFace::Side,
            BlockFace::All,
            BlockFace::Default,
        ],
        BlockFace::Side => &[BlockFace::Side, BlockFace::All, BlockFace::Default],
        BlockFace::All => &[BlockFace::All, BlockFace::Default],
        BlockFace::Default => &[BlockFace::Default, BlockFace::All],
    }
}

#[must_use]
pub fn material_slots(face: BlockFace) -> &'static [&'static str] {
    match face {
        BlockFace::Up => &["up", "*"],
        BlockFace::Down => &["down", "*"],
        BlockFace::North => &["north", "side", "*"],
        BlockFace::South => &["south", "side", "*"],
        BlockFace::East => &["east", "side", "*"],
        BlockFace::West => &["west", "side", "*"],
        BlockFace::Side => &["side", "*"],
        BlockFace::All | BlockFace::Default => &["*"],
    }
}

#[must_use]
pub fn material_slot_candidates(slot: &str) -> [&str; 2] {
    if slot == "default" {
        ["*", "default"]
    } else {
        [slot, "*"]
    }
}

fn material_slot_candidate_list(slot: &str) -> Vec<&str> {
    match slot {
        "default" => vec!["*", "default"],
        "front" => vec!["front", "south", "north", "side", "*"],
        "back" => vec!["back", "north", "south", "side", "*"],
        "top" => vec!["top", "up", "*"],
        "bottom" => vec!["bottom", "down", "*"],
        "up" => vec!["up", "top", "*"],
        "down" => vec!["down", "bottom", "*"],
        "north" | "south" | "east" | "west" => vec![slot, "side", "*"],
        "side" => vec!["side", "north", "south", "east", "west", "*"],
        _ => vec![slot, "*"],
    }
}

fn material_slot_block_face(slot: &str) -> Option<BlockFace> {
    let face = BlockFace::parse(slot);
    if matches!(face, BlockFace::Default | BlockFace::All) {
        None
    } else {
        Some(face)
    }
}

#[must_use]
pub fn cake_candle_block(block: &str) -> Option<String> {
    if block == "candle_cake" {
        return Some("candle".to_owned());
    }
    block
        .strip_suffix("_candle_cake")
        .map(|color| format!("{color}_candle"))
}

#[must_use]
pub fn texture_key_from_value(value: &Value, normal: [i32; 3]) -> Option<String> {
    match value {
        Value::String(text) => Some(normalize_texture_key(text)),
        Value::Array(values) => values
            .iter()
            .find_map(|value| texture_key_from_value(value, normal)),
        Value::Object(object) => {
            let keys = texture_value_keys(normal);
            keys.iter()
                .find_map(|key| object.get(*key))
                .and_then(|value| texture_key_from_value(value, normal))
                .or_else(|| {
                    object
                        .values()
                        .find_map(|value| texture_key_from_value(value, normal))
                })
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn texture_value_keys(normal: [i32; 3]) -> &'static [&'static str] {
    match block_face_from_normal(normal) {
        BlockFace::Up => &["up", "top", "all", "side", "default"],
        BlockFace::Down => &["down", "bottom", "all", "side", "default"],
        BlockFace::North => &["north", "side", "all", "default"],
        BlockFace::South => &["south", "side", "all", "default"],
        BlockFace::East => &["east", "side", "all", "default"],
        BlockFace::West => &["west", "side", "all", "default"],
        BlockFace::Side => &["side", "north", "south", "east", "west", "all", "default"],
        BlockFace::All | BlockFace::Default => {
            &["all", "default", "side", "north", "south", "east", "west"]
        }
    }
}

/// Frame index of a stained-glass colour in the Bedrock `stained_glass` /
/// `stained_glass_pane_top` terrain arrays (the legacy data order; silver = light grey).
#[must_use]
fn stained_glass_color_frame(color: &str) -> Option<usize> {
    const ORDER: [&str; 16] = [
        "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray", "silver",
        "cyan", "purple", "blue", "brown", "green", "red", "black",
    ];
    let normalized = match color {
        "light_gray" => "silver",
        other => other,
    };
    ORDER.iter().position(|candidate| *candidate == normalized)
}

#[must_use]
/// Terrain material for a model slot whose art lives in a sibling block entry.
fn shared_slot_texture(block: &str, slot: &str) -> Option<String> {
    // The piston head block (`pistonArmCollision` / `stickyPistonArmCollision`) draws its
    // plate from the piston's own face art: `platform` is the normal/sticky top and `inner`
    // the dark hole band behind it (`piston_top` = `piston_inner` in terrain_texture).
    if block.ends_with("arm_collision") {
        return match slot {
            "platform" => Some("piston_top_normal".to_owned()),
            "platform_sticky" => Some("piston_top_sticky".to_owned()),
            "inner" => Some("piston_top".to_owned()),
            "side" => Some("piston_side".to_owned()),
            _ => None,
        };
    }
    // The observer's back is the two-frame `observer_south` terrain array
    // `[observer_back, observer_back_lit]`; a powered observer lights its red dot up,
    // which the shape selects with the `south_on` slot suffix.
    if block == "observer" && slot == "south_on" {
        return Some("observer_south#1".to_owned());
    }
    // The piston base's own slots name terrain keys directly (`piston_top_normal` /
    // `piston_top_sticky`), which `blocks.json` never exposes — its map only has
    // `up`/`down`/`side`. Without this branch the slot fell through the face chain and
    // repainted the retracted platform face with the dark side/bottom art.
    if block == "piston" || block == "sticky_piston" {
        return match slot {
            "top_normal" => Some("piston_top_normal".to_owned()),
            "top_sticky" => Some("piston_top_sticky".to_owned()),
            "top" => Some("piston_top".to_owned()),
            "bottom" => Some("piston_bottom".to_owned()),
            "side" => Some("piston_side".to_owned()),
            _ => None,
        };
    }
    // The stained glass panes have no `blocks.json` entry either. JE binds their parts to
    // two textures: the wall (`#pane`) = the stained **glass block** texture and the edge
    // (`#edge`) = the dedicated stained `glass_pane_top`; Bedrock carries both as 16-frame
    // terrain arrays in the legacy colour order. Without this branch the slot chain landed
    // on the fully opaque pane-top rim and painted the whole wall with it.
    if let Some(color) = block.strip_suffix("_stained_glass_pane")
        && let Some(frame) = stained_glass_color_frame(color)
    {
        return match slot {
            "side" => Some(format!("stained_glass#{frame}")),
            "east" => Some(format!("stained_glass_pane_top#{frame}")),
            _ => None,
        };
    }
    // `repeater_torch` / `comparator_torch` are two-frame terrain arrays [off, on]. The shape
    // puts the powered state in the slot suffix (`torch_on`/`torch_off`) so an active repeater's
    // redstone torch lights up instead of always using frame 0 (off).
    if let Some(state) = slot.strip_prefix("torch_")
        && (block.ends_with("repeater") || block.ends_with("comparator"))
    {
        let key = if block.ends_with("repeater") {
            "repeater_torch"
        } else {
            "comparator_torch"
        };
        return match state {
            "on" => Some(format!("{key}#1")),
            "off" => Some(format!("{key}#0")),
            _ => None,
        };
    }
    // Repeater/comparator slab: the mechanism art on top is the two-frame `repeater_up` /
    // `comparator_up` array [off, on]; the stone base is the shared floor slab.
    if block.ends_with("repeater") || block.ends_with("comparator") {
        let top_key = if block.ends_with("repeater") {
            "repeater_up"
        } else {
            "comparator_up"
        };
        match slot {
            "top_off" => return Some(format!("{top_key}#0")),
            "top_on" => return Some(format!("{top_key}#1")),
            "repeater_floor" => return Some("repeater_floor".to_owned()),
            "comparator_floor" => return Some("comparator_stone_slab".to_owned()),
            _ => {}
        }
    }
    // The lectern's capture/model parts name their own sheet (base, front,
    // sides, top, bottom); blocks.json only exposes those sheets through the
    // face map, so part slots resolve here.
    if block == "lectern" {
        match slot {
            "base" => return Some("lectern_base".to_owned()),
            "front" => return Some("lectern_front".to_owned()),
            "sides" => return Some("lectern_sides".to_owned()),
            "top" => return Some("lectern_top".to_owned()),
            "bottom" => return Some("lectern_bottom".to_owned()),
            _ => {}
        }
    }
    if slot == "torch" && block.ends_with("repeater") {
        return Some("repeater_torch".to_owned());
    }
    if slot == "torch" && block.ends_with("comparator") {
        return Some("comparator_torch".to_owned());
    }
    // Stage-variant slots: the terrain arrays are indexed by the block state the shape turned
    // into the slot suffix, and the per-face sheets need the block's own face name appended.
    if let Some(rest) = slot.strip_prefix("ghast_")
        && block == "dried_ghast"
    {
        let (stage, face) = rest.split_once('_')?;
        let stage: usize = stage.parse().ok()?;
        // Terrain arrays are `[state_1, state_2, state_3, state_4]` — frame = rehydration_level.
        return Some(format!("dried_ghast_{face}#{stage}"));
    }
    if block == "turtle_egg" && let Some(stage) = slot.strip_prefix("turtle_") {
        return match stage {
            "" | "no_cracks" => Some("turtle_egg#0".to_owned()),
            "cracked" => Some("turtle_egg#1".to_owned()),
            "max_cracked" => Some("turtle_egg#2".to_owned()),
            _ => None,
        };
    }
    if block == "sniffer_egg" && let Some(stage) = slot.strip_prefix("sniffer_") {
        return sniffer_stage_key(stage);
    }
    if block == "cocoa" && let Some(stage) = slot.strip_prefix("cocoa_") {
        // `cocoa` is a 3-frame terrain array [stage0, stage1, stage2] indexed by the pod age.
        return stage.parse::<usize>().ok().map(|frame| format!("cocoa#{frame}"));
    }
    if block == "decorated_pot" {
        return match slot {
            "pot_base" => Some("decorated_pot#1".to_owned()),
            _ => None,
        };
    }
    // The stonecutter's saw blade names the `stonecutter2_saw` sheet, which the block's
    // face map only exposes through the west/east keys.
    if block == "stonecutter_block" && slot == "saw" {
        return Some("stonecutter2_saw".to_owned());
    }
    // The capture-baked anvil meshes name their faces `flattened_anvil_top` / `_base`. The top
    // art is a four-frame `anvil_top_damaged_x` array indexed by damage, so the pristine alias
    // alone painted every chipped/damaged anvil with the undamaged top.
    if slot == "flattened_anvil_top" && matches!(block, "anvil" | "chipped_anvil" | "damaged_anvil")
    {
        let damage = match block {
            "chipped_anvil" => 1,
            "damaged_anvil" => 2,
            _ => 0,
        };
        return Some(format!("anvil_top_damaged_x#{damage}"));
    }
    // A potted plant's cross cards name the plant species as their material slot; resolve it
    // to that flower's own block texture (e.g. poppy -> flower_rose.png) instead of the pot.
    if block.starts_with("potted_") && !slot.starts_with("flower_pot") {
        let plant = &block[7..];
        if let Some(key) = shared_slot_texture(&format!("minecraft:{plant}"), slot) {
            return Some(key);
        }
        return Some(format!("{plant}"));
    }
    if block.ends_with("lever") && (slot == "lever_base" || slot == "lever_particle") {
        // The lever's cobblestone plate; `blocks.json` only exposes it through the east slot
        // (`lever_particle` → cobblestone). The captured mesh names the slot `lever_particle`
        // directly.
        return Some("lever_particle".to_owned());
    }
    // Bedrock chests use independent 16x16 tiles (chest_top/side/front) with the metal rim
    // and latch baked in — the 64x64 entity skin is only for the in-world block entity model.
    // `blocks.json` maps chest faces to `chest_inventory_*` terrain keys, but those can fall
    // through to the entity skin; bind the inventory tiles directly so the 3D map keeps the
    // correct per-face art.
    if block == "chest" || block == "trapped_chest" || block.ends_with("_chest") {
        let suffix = if matches!(block, "ender_chest" | "waxed_ender_chest") { "ender" } else { "" };
        let prefix = if block == "trapped_chest" { "trapped_chest" }
            else if suffix == "ender" { "ender_chest" }
            else { "chest" };
        return match slot {
            "up" | "down" => Some(format!("{prefix}_top")),
            "front" => Some(format!("{prefix}_front")),
            "side" => Some(format!("{prefix}_side")),
            _ => None,
        };
    }
    if block.ends_with("sculk_sensor") {
        // The sensor's art (base faces, tendril sheets, calibrated amethyst cross) has no
        // `blocks.json` entry, so each slot names its own terrain key directly.
        let calibrated = block.starts_with("calibrated_");
        return match slot {
            "sculk_top" => Some(
                if calibrated {
                    "calibrated_sculk_sensor_top"
                } else {
                    "sculk_sensor_top"
                }
                .to_owned(),
            ),
            "sculk_side" => Some("sculk_sensor_side".to_owned()),
            "sculk_input_side" => Some("calibrated_sculk_sensor_input_side".to_owned()),
            "sculk_bottom" => Some("sculk_sensor_bottom".to_owned()),
            "sculk_tendrils" => Some("sculk_sensor_tendril_inactive".to_owned()),
            "sculk_amethyst" => Some("calibrated_sculk_sensor_amethyst".to_owned()),
            _ => None,
        };
    }
    if block == "cauldron" {
        // The liquid surface is its own texture, not a face of the metal body:
        // `cauldron_water` is the vanilla grey half-transparent sheet (tinted like water
        // below), lava and powder snow reuse their block textures.
        return match slot {
            "cauldron_water" => Some("cauldron_water".to_owned()),
            "cauldron_lava" => Some("still_lava".to_owned()),
            "cauldron_snow" => Some("snow".to_owned()),
            _ => None,
        };
    }
    if slot == "north_open" && block == "barrel" {
        // `barrel_top` is a two-variant terrain material; the open barrel uses its second frame.
        return Some("barrel_top_open".to_owned());
    }
    if slot == "log" && block.ends_with("campfire") {
        // `campfire_log` is the plain 16 x 16 bark tile; the block's own slots only expose the
        // lit strip (`side`) and the fire sheet, so the unlit bark has to be named directly.
        let prefix = if block.starts_with("soul") {
            "soul_campfire"
        } else {
            "campfire"
        };
        return Some(format!("{prefix}_log"));
    }
    None
}

/// Terrain material for one spike segment: the pack keys each segment's art as
/// `pointed_dripstone_<thickness>` / `sulfur_spike_<thickness>`.
fn shared_spike_segment_texture(block: &str, slot: &str) -> Option<String> {
    if !(block.ends_with("spike") || block == "pointed_dripstone") {
        return None;
    }
    // `<segment>_up` / `<segment>_down` name the frame of the segment's two-frame terrain array;
    // `terrain_texture.json` lists them as `[down, up]`, so the direction must be explicit.
    if let Some((segment, direction)) = slot.rsplit_once('_') {
        if matches!(direction, "up" | "down")
            && matches!(segment, "tip" | "frustum" | "middle" | "base" | "merge")
        {
            return Some(format!("{block}_{direction}_{segment}"));
        }
    }
    match slot {
        "tip" | "frustum" | "middle" | "base" | "merge" => Some(format!("{block}_{slot}")),
        _ => None,
    }
}

/// The sniffer egg's per-face terrain key for one crack stage: the shape's slot is
/// `sniffer_<stage>_<face>`, and `terrain_texture.json` registers one three-frame array per
/// face — `[not_cracked, slightly_cracked, very_cracked]` selected by the `#frame` suffix.
fn sniffer_stage_key(slot: &str) -> Option<String> {
    // The stage name itself contains underscores (`max_cracked`), so split at the LAST
    // underscore — `split_once` cut `max_cracked_top` into stage=`max`, face=`cracked_top`,
    // which matched no stage and fell back to the uncracked sheet.
    let (stage, face) = slot.rsplit_once('_')?;
    let frame = match stage {
        "" | "no_cracks" => 0,
        "cracked" => 1,
        "max_cracked" => 2,
        _ => return None,
    };
    Some(format!("sniffer_egg_{face}#{frame}"))
}

pub fn fallback_texture_keys(material_texture: &str, block: &str, normal: [i32; 3]) -> Vec<String> {
    let mut keys = Vec::with_capacity(24);
    if is_water_block(block) {
        for key in [
            "still_water",
            "flowing_water",
            "water_still",
            "water_flow",
            "still_water_grey",
            "flowing_water_grey",
        ] {
            push_texture_key_aliases(&mut keys, key);
        }
    } else if is_lava_block(block) {
        for key in ["still_lava", "flowing_lava", "lava_still", "lava_flow"] {
            push_texture_key_aliases(&mut keys, key);
        }
    } else if is_full_grass_block(block) {
        match face_texture_slot(normal) {
            ObjTextureSlot::Up => {
                for key in ["grass_top", "grass"] {
                    push_texture_key_aliases(&mut keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["grass_bottom", "dirt", "grass"] {
                    push_texture_key_aliases(&mut keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["grass_side_carried", "grass_side", "grass_carried", "grass"] {
                    push_texture_key_aliases(&mut keys, key);
                }
            }
        }
    }
    push_block_specific_texture_aliases(&mut keys, block, normal);
    push_texture_key_aliases(&mut keys, block);
    match face_texture_slot(normal) {
        ObjTextureSlot::Up => {
            push_texture_key_aliases(&mut keys, format!("{block}_top"));
            push_texture_key_aliases(&mut keys, format!("{block}_up"));
        }
        ObjTextureSlot::Down => {
            push_texture_key_aliases(&mut keys, format!("{block}_bottom"));
            push_texture_key_aliases(&mut keys, format!("{block}_down"));
        }
        ObjTextureSlot::Side => {
            push_texture_key_aliases(&mut keys, format!("{block}_side"));
        }
    }
    push_texture_key_aliases(&mut keys, material_texture);
    keys
}

#[must_use]
pub fn path_starts_with_directory(path: &str, directory: &str) -> bool {
    let directory = directory.trim_matches('/');
    if directory.is_empty() {
        return false;
    }
    path.eq_ignore_ascii_case(directory)
        || path
            .get(..directory.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(directory))
            && path.as_bytes().get(directory.len()) == Some(&b'/')
}

#[must_use]
pub fn prefixed_relative_path(texture_directory_name: &str, path: &Path) -> String {
    relative_path_string(path)
        .map(|path| format!("{texture_directory_name}/{path}"))
        .unwrap_or_else(|| format!("{texture_directory_name}/texture.png"))
}

#[must_use]
pub fn relative_path_string(path: &Path) -> Option<String> {
    let path = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    (!path.is_empty()).then_some(path)
}

#[must_use]
pub fn path_extension_eq(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

#[must_use]
pub fn string_extension_eq(path: &str, extension: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, value)| value.eq_ignore_ascii_case(extension))
}

#[must_use]
pub fn replace_path_extension(path: &str, extension: &str) -> String {
    let dot_index = path.rfind('.');
    let slash_index = path.rfind('/');
    if let Some(dot_index) = dot_index
        && slash_index.is_none_or(|slash_index| dot_index > slash_index)
    {
        return format!("{}.{extension}", &path[..dot_index]);
    }
    format!("{path}.{extension}")
}

#[must_use]
pub fn normalize_texture_key(value: &str) -> String {
    let mut value = value.trim().replace('\\', "/");
    if value
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("textures/"))
    {
        value.drain(..9);
    }
    for extension in [".png", ".tga", ".jpg", ".jpeg"] {
        if value
            .get(value.len().saturating_sub(extension.len())..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(extension))
        {
            value.truncate(value.len().saturating_sub(extension.len()));
            break;
        }
    }
    value
}

#[must_use]
pub fn texture_candidate_relatives(texture_path: &str) -> Vec<String> {
    let mut paths = Vec::with_capacity(3);
    push_unique_string(&mut paths, texture_path.to_owned());
    if !texture_path.starts_with("blocks/") {
        push_unique_string(&mut paths, format!("blocks/{texture_path}"));
    }
    if !texture_path.starts_with("textures/") {
        push_unique_string(&mut paths, format!("textures/{texture_path}"));
    }
    paths
}

#[must_use]
pub fn find_texture_file(root: &Path, relative_path: &str) -> Option<PathBuf> {
    let path = root.join(relative_path);
    if path.is_file() {
        return Some(path);
    }
    for extension in ["png", "tga", "jpg", "jpeg"] {
        let path = root.join(format!("{relative_path}.{extension}"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn is_biome_tinted_plant_or_foliage(normalized: &str) -> bool {
    is_grass_tinted_detail_block(normalized) || is_foliage_block(normalized)
}

fn is_grass_tinted_detail_block(normalized: &str) -> bool {
    matches!(
        normalized,
        "short_grass"
            | "tall_grass"
            | "tallgrass"
            | "fern"
            | "large_fern"
            | "vine"
            | "twisting_vines"
            | "weeping_vines"
            | "seagrass"
            | "tall_seagrass"
            | "kelp"
            | "kelp_plant"
    ) || normalized.contains("grass")
        || normalized.contains("fern")
        || normalized.contains("vine")
}

fn biome_tint_color_is_visible(color: [f32; 3]) -> bool {
    let luminance = color[0] * 0.2126 + color[1] * 0.7152 + color[2] * 0.0722;
    color[1] > color[0] * 0.85 && color[1] > color[2] * 0.75 && luminance < 0.92
}

fn is_transparent_detail_block(normalized: &str) -> bool {
    let transparent_exact = [
        "short_grass",
        "tall_grass",
        "fern",
        "large_fern",
        "deadbush",
        "vine",
        "twisting_vines",
        "weeping_vines",
        "kelp",
        "kelp_plant",
        "seagrass",
        "tall_seagrass",
        "snow_layer",
        "tripwire",
        "chain",
        "redstone_wire",
        "web",
        "cobweb",
        "copper_grate",
        "exposed_copper_grate",
        "weathered_copper_grate",
        "oxidized_copper_grate",
        "waxed_copper_grate",
        "waxed_exposed_copper_grate",
        "waxed_weathered_copper_grate",
        "waxed_oxidized_copper_grate",
    ];
    if transparent_exact.contains(&normalized) {
        return true;
    }

    let transparent_suffixes = [
        "sapling",
        "flower",
        "mushroom",
        "torch",
        "rail",
        "button",
        "pressure_plate",
        "carpet",
        "ladder",
        "door",
        "trapdoor",
        "fence",
        "wall",
        "pane",
        "grate",
        "sign",
        "banner",
        "coral",
        "candle",
        "lantern",
    ];

    transparent_suffixes
        .iter()
        .any(|suffix| normalized == *suffix || normalized.ends_with(&format!("_{suffix}")))
}

fn is_cross_plant(normalized: &str) -> bool {
    let plant_exact = [
        "yellow_flower",
        "red_flower",
        "double_plant",
        "short_grass",
        "tall_grass",
        "fern",
        "large_fern",
        "deadbush",
        "vine",
        "twisting_vines",
        "weeping_vines",
        "kelp",
        "kelp_plant",
        "seagrass",
        "tall_seagrass",
        "dandelion",
        "poppy",
        "blue_orchid",
        "allium",
        "azure_bluet",
        "red_tulip",
        "orange_tulip",
        "white_tulip",
        "pink_tulip",
        "oxeye_daisy",
        "cornflower",
        "lily_of_the_valley",
        "wither_rose",
        "sunflower",
        "lilac",
        "rose_bush",
        "peony",
        "torchflower",
        "pitcher_plant",
        "web",
        "cobweb",
        "wheat",
        "carrots",
        "potatoes",
        "beetroot",
        "beetroots",
        "nether_wart",
        "sweet_berry_bush",
    ];
    plant_exact.contains(&normalized)
        || normalized.ends_with("_sapling")
        || normalized.ends_with("_flower")
        || normalized.ends_with("_crop")
        || normalized.ends_with("_stem")
        || normalized == "flower"
        || normalized.ends_with("_mushroom")
        || normalized == "mushroom"
        || normalized.ends_with("_coral")
        || normalized == "coral"
}

fn is_full_grass_block(normalized: &str) -> bool {
    normalized == "grass" || normalized == "grass_block" || normalized.ends_with("_grass_block")
}

fn is_top_material_slot(slot: &str) -> bool {
    matches!(slot, "up" | "top")
}

fn is_side_material_slot(slot: &str) -> bool {
    matches!(slot, "north" | "south" | "east" | "west" | "side")
}

fn is_water_block(normalized: &str) -> bool {
    matches!(
        normalized,
        "water"
            | "flowing_water"
            | "water_still"
            | "water_flow"
            | "still_water"
            | "flowing_water_grey"
            | "still_water_grey"
    )
}

fn is_lava_block(normalized: &str) -> bool {
    matches!(
        normalized,
        "lava" | "flowing_lava" | "lava_still" | "lava_flow" | "still_lava"
    )
}

fn is_foliage_block(normalized: &str) -> bool {
    if normalized.contains("leaf_litter") {
        return false;
    }
    normalized == "leaves"
        || normalized.ends_with("_leaves")
        || normalized.contains("leaves")
        || normalized.ends_with("_leaf")
        || normalized.contains("foliage")
}

fn grass_block_texture_key(face: BlockFace) -> Option<String> {
    match face {
        BlockFace::Up => Some("grass_top".to_owned()),
        BlockFace::Down => Some("dirt".to_owned()),
        BlockFace::North
        | BlockFace::South
        | BlockFace::East
        | BlockFace::West
        | BlockFace::Side => Some("grass_side_carried".to_owned()),
        BlockFace::All | BlockFace::Default => None,
    }
}

fn face_texture_slot(normal: [i32; 3]) -> ObjTextureSlot {
    if normal[1] > 0 {
        ObjTextureSlot::Up
    } else if normal[1] < 0 {
        ObjTextureSlot::Down
    } else {
        ObjTextureSlot::Side
    }
}

fn block_definition<'a>(blocks: &'a Value, block: &str) -> Option<&'a Value> {
    let mut keys = Vec::with_capacity(6);
    push_unique_string(&mut keys, block.to_owned());
    if !block.contains(':') {
        push_unique_string(&mut keys, format!("minecraft:{block}"));
    }
    if let Some(stripped) = block.strip_suffix("_block") {
        push_unique_string(&mut keys, stripped.to_owned());
        push_unique_string(&mut keys, format!("minecraft:{stripped}"));
    }
    if block == "grass_block" {
        push_unique_string(&mut keys, "grass".to_owned());
        push_unique_string(&mut keys, "minecraft:grass".to_owned());
    }

    for key in &keys {
        if let Some(value) = blocks.get(key).or_else(|| {
            blocks
                .get("blocks")
                .and_then(|blocks| blocks.get(key.as_str()))
        }) {
            return Some(value);
        }
    }
    None
}

fn read_optional_json(path: &Path) -> Option<Value> {
    read_json_file(path).ok()
}

fn read_texture_data_maps(root: &Path, texture_root: &Path) -> HashMap<String, Vec<String>> {
    let mut textures = HashMap::new();
    for path in texture_data_json_paths(root, texture_root) {
        merge_texture_data_map(&mut textures, &path);
    }
    textures
}

fn texture_data_json_paths(root: &Path, texture_root: &Path) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    paths.insert(root.join("terrain_texture.json"));
    paths.insert(texture_root.join("terrain_texture.json"));
    collect_direct_json_paths(root, &mut paths);
    collect_direct_json_paths(texture_root, &mut paths);
    paths
}

fn collect_direct_json_paths(root: &Path, paths: &mut BTreeSet<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
                && path
                    .file_name()
                    .and_then(|file_name| file_name.to_str())
                    .is_some_and(|file_name| {
                        file_name.to_ascii_lowercase().contains("terrain_texture")
                    })
            {
                paths.insert(path);
            }
        }
    }
}

/// True for the unversioned base `vanilla` pack root — never the versioned
/// `vanilla_<version>` overlays or their `client` subdirectories.
fn is_base_vanilla_root(root: &Path) -> bool {
    root.file_name().and_then(std::ffi::OsStr::to_str) == Some("vanilla")
}

fn merge_texture_data_map(textures: &mut HashMap<String, Vec<String>>, path: &Path) {
    let Some(value) = read_optional_json(path) else {
        return;
    };
    let Some(texture_data) = value.get("texture_data").and_then(Value::as_object) else {
        return;
    };
    for (key, value) in texture_data {
        let paths: Vec<String> = terrain_texture_paths(value)
            .into_iter()
            .map(|path| normalize_texture_key(&path))
            .collect();
        if paths.is_empty() {
            continue;
        }
        textures.entry(key.clone()).or_insert(paths);
    }
}

/// Collects every texture path declared for one `terrain_texture.json` key, in
/// declaration order. Arrays are variants (legacy data values or block states
/// such as `furnace_front` off/on), so the full list must survive parsing; the
/// game selects the variant at runtime. Callers that only need one texture
/// (or want the documented default) use the first entry.
fn terrain_texture_paths(value: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    collect_terrain_texture_paths(value, &mut paths);
    paths
}

fn collect_terrain_texture_paths(value: &Value, paths: &mut Vec<String>) {
    if let Some(text) = value.as_str() {
        paths.push(text.to_owned());
        return;
    }
    if let Some(text) = value.get("path").and_then(Value::as_str) {
        paths.push(text.to_owned());
    }
    let Some(textures) = value.get("textures").or_else(|| value.get("texture")) else {
        return;
    };
    match textures {
        Value::String(text) => paths.push(text.to_owned()),
        Value::Array(values) => {
            for item in values {
                collect_terrain_texture_paths(item, paths);
            }
        }
        Value::Object(object) => {
            if let Some(path) = object.get("path").and_then(Value::as_str) {
                paths.push(path.to_owned());
            }
            for item in object.values() {
                collect_terrain_texture_paths(item, paths);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn terrain_texture_path(value: &Value) -> Option<String> {
    terrain_texture_paths(value).into_iter().next()
}

fn push_block_specific_texture_aliases(keys: &mut Vec<String>, block: &str, normal: [i32; 3]) {
    if matches!(block, "banner" | "standing_banner" | "wall_banner") || block.ends_with("_banner") {
        // `blocks.json` maps banners to `planks` as a placeholder; the cloth art is the
        // entity banner texture. Without this every banner rendered as oak planks.
        for key in ["entity/banner/banner_base", "entity/banner/banner"] {
            push_texture_key_aliases(keys, key);
        }
        return;
    }
    if let Some(color) = block.strip_suffix("_wool") {
        for key in [
            format!("wool_colored_{color}"),
            format!("{color}_wool"),
            format!("wool_{color}"),
            format!("blocks/wool_colored_{color}"),
        ] {
            push_texture_key_aliases(keys, key);
        }
        return;
    }
    if block == "wool" {
        for key in ["wool_colored_white", "white_wool", "wool"] {
            push_texture_key_aliases(keys, key);
        }
        return;
    }

    let texture_slot = face_texture_slot(normal);
    // Flora whose terrain_texture key predates or differs from the block id;
    // the pack stack defines no key matching the block name itself.
    if block == "sugar_cane" {
        for key in ["reeds", "sugar_canes"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "lily_pad" {
        for key in ["waterlily", "waterlily_carried"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "tall_seagrass" {
        for key in ["seagrass_tall_top_a", "seagrass_tall_bot_a"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "kelp_plant" {
        for key in ["kelp_c", "kelp_a"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "bricks" {
        for key in ["brick_block", "bricks", "brick"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // The chain block ships its art as chain1/chain2 without any blocks.json or
    // terrain_texture entry under its own id; those keys only exist in the
    // older overlay packs' terrain_texture.json.
    if block == "iron_chain" || block == "chain" {
        for key in ["chain1", "chain2", "chain"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "stone_bricks" {
        for key in ["stonebrick", "stone_brick", "stone_bricks"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "mossy_stone_bricks" {
        for key in [
            "stonebrick_mossy",
            "mossy_stone_brick",
            "mossy_stone_bricks",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "nether_bricks" {
        for key in ["nether_brick", "nether_bricks"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "red_nether_bricks" {
        for key in ["red_nether_brick", "red_nether_bricks"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "end_bricks" || block == "end_stone_bricks" || block == "end_stone_brick" {
        for key in [
            "end_bricks",
            "end_brick",
            "end_stone_bricks",
            "end_stone_brick",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if let Some(wood) = block.strip_suffix("_trapdoor") {
        for key in [format!("{wood}_trapdoor"), format!("trapdoor_{wood}")] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "fence" || block == "fence_gate" {
        push_wood_planks_texture_aliases(keys, "oak");
    }
    if let Some(wood) = block.strip_suffix("_fence_gate") {
        push_wood_planks_texture_aliases(keys, wood);
    }
    if block == "nether_brick_fence" {
        for key in ["nether_brick", "nether_bricks"] {
            push_texture_key_aliases(keys, key);
        }
    } else if let Some(wood) = block.strip_suffix("_fence") {
        push_wood_planks_texture_aliases(keys, wood);
    }
    if let Some(wood) = block.strip_suffix("_planks") {
        push_wood_planks_texture_aliases(keys, wood);
    }
    if let Some(color) = block.strip_suffix("_stained_glass") {
        for key in [format!("glass_{color}"), format!("stained_glass_{color}")] {
            push_texture_key_aliases(keys, key);
        }
    }
    if let Some(color) = block.strip_suffix("_stained_glass_pane") {
        for key in [
            format!("glass_pane_top_{color}"),
            format!("glass_{color}"),
            format!("stained_glass_{color}"),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "iron_bars" {
        for key in ["iron_bars", "ironbars"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "web" || block == "cobweb" {
        for key in ["web", "cobweb"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "redstone_wire" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["redstone_dust_cross", "redstone_dust_dot", "redstone_wire"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down | ObjTextureSlot::Side => {
                for key in ["redstone_dust_line", "redstone_dust_line0", "redstone_wire"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "hopper" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["hopper_top", "hopper_inside", "hopper"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["hopper_inside", "hopper_top", "hopper"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["hopper_outside", "hopper_side", "hopper"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "chest" || block == "trapped_chest" || block.ends_with("_chest") {
        for key in chest_texture_aliases(block, texture_slot) {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "standing_sign"
        || block == "wall_sign"
        || block == "hanging_sign"
        || block.ends_with("_standing_sign")
        || block.ends_with("_wall_sign")
        || block.ends_with("_hanging_sign")
    {
        for key in sign_texture_aliases(block) {
            push_texture_key_aliases(keys, key);
        }
    }
    if let Some(texture_key) = copper_golem_texture_key(block) {
        for key in [
            format!("entity/copper_golem/{texture_key}"),
            format!("copper_golem/{texture_key}"),
            texture_key.to_owned(),
            block.to_owned(),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "torch" || block == "wall_torch" {
        for key in ["torch_on", "torch"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "soul_torch" || block == "soul_wall_torch" {
        for key in ["soul_torch", "torch_on", "torch"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "redstone_torch" || block == "redstone_wall_torch" {
        for key in ["redstone_torch_on", "redstone_torch"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "unlit_redstone_torch" || block == "unlit_redstone_wall_torch" {
        for key in ["redstone_torch_off", "redstone_torch"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "anvil" || block == "chipped_anvil" || block == "damaged_anvil" {
        let (damage, top_key) = match block {
            "chipped_anvil" => ("1", "chipped_anvil_top"),
            "damaged_anvil" => ("2", "damaged_anvil_top"),
            _ => ("0", "flattened_anvil_top"),
        };
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in [
                    top_key.to_owned(),
                    format!("anvil_top_damaged_{damage}"),
                    "anvil_top".to_owned(),
                    block.to_owned(),
                ] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["anvil_base", "anvil_bottom", "anvil"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["anvil_side", "anvil"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "stonecutter" || block == "stonecutter_block" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in [
                    "stonecutter2_top",
                    "stonecutter_top",
                    "stonecutter_saw",
                    "stonecutter",
                ] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["stonecutter2_bottom", "stonecutter_bottom", "stonecutter"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in [
                    "stonecutter2_side",
                    "stonecutter2_saw",
                    "stonecutter_side",
                    "stonecutter",
                ] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "portal" || block == "nether_portal" {
        for key in ["portal", "nether_portal"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "end_portal" {
        for key in ["end_portal", "end_portal_frame_top"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "decorated_pot" {
        let suffix = match texture_slot {
            ObjTextureSlot::Up => "top",
            ObjTextureSlot::Down => "bottom",
            ObjTextureSlot::Side => "side",
        };
        for key in [
            format!("decorated_pot_{suffix}"),
            "decorated_pot_side".to_owned(),
            "decorated_pot".to_owned(),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "shulker_box" || block.ends_with("_shulker_box") {
        if let Some(color) = block.strip_suffix("_shulker_box") {
            for key in [
                format!("shulker_top_{color}"),
                format!("{color}_shulker_box"),
                format!("shulker_box_{color}"),
                format!("shulker_{color}"),
                format!("blocks/shulker_top_{color}"),
            ] {
                push_texture_key_aliases(keys, key);
            }
        }
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["shulker_top", "shulker_box_top", "shulker_box"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["shulker_bottom", "shulker_box_bottom", "shulker_box"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["shulker_side", "shulker_box_side", "shulker_box"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Barrel
    if block == "barrel" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["barrel_top", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["barrel_bottom", "barrel_top", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["barrel_side", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Barrel open top mapping
    if block == "barrel" && texture_slot == ObjTextureSlot::Up {
        push_texture_key_aliases(keys, "barrel_top_open");
    }
    // Water
    if is_water_block(block) {
        for key in [
            "still_water",
            "flowing_water",
            "water_still",
            "water_flow",
            "still_water_grey",
            "flowing_water_grey",
            "water",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Lava
    if is_lava_block(block) {
        for key in [
            "still_lava",
            "flowing_lava",
            "lava_still",
            "lava_flow",
            "lava",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Crafting table
    if block == "crafting_table" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["crafting_table_top", "crafting_table"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in [
                    "crafting_table_side",
                    "crafting_table_front",
                    "crafting_table",
                ] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["planks_oak", "oak_planks", "crafting_table"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Furnace variants
    if block == "furnace" || block == "lit_furnace" {
        let is_lit = block == "lit_furnace";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["furnace_top", "furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in [
                        "furnace_front_on",
                        "furnace_front",
                        "furnace_side",
                        "furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in [
                        "furnace_front_off",
                        "furnace_front",
                        "furnace_side",
                        "furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["furnace_top", "furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "smoker" || block == "lit_smoker" {
        let is_lit = block == "lit_smoker";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["smoker_top", "smoker"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in ["smoker_front_on", "smoker_front", "smoker_side", "smoker"] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in ["smoker_front_off", "smoker_front", "smoker_side", "smoker"] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["smoker_bottom", "smoker"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "blast_furnace" || block == "lit_blast_furnace" {
        let is_lit = block == "lit_blast_furnace";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["blast_furnace_top", "blast_furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in [
                        "blast_furnace_front_on",
                        "blast_furnace_front",
                        "blast_furnace_side",
                        "blast_furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in [
                        "blast_furnace_front_off",
                        "blast_furnace_front",
                        "blast_furnace_side",
                        "blast_furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["blast_furnace_top", "blast_furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Dispenser / Dropper
    if block == "dispenser" || block == "dropper" {
        let block_str = block.to_owned();
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, format!("{block_str}_top"));
                push_texture_key_aliases(keys, "furnace_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, format!("{block_str}_front_horizontal"));
                push_texture_key_aliases(keys, format!("{block_str}_front"));
                push_texture_key_aliases(keys, format!("{block_str}_side"));
                push_texture_key_aliases(keys, block);
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, format!("{block_str}_top"));
                push_texture_key_aliases(keys, block);
            }
        }
    }
    // Observer
    if block == "observer" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["observer_top", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["observer_front", "observer_side", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["observer_back", "observer_top", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Piston
    if block == "piston" || block == "sticky_piston" {
        let top_key = if block == "sticky_piston" {
            "piston_top_sticky"
        } else {
            "piston_top_normal"
        };
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in [top_key, "piston_top", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["piston_side", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["piston_bottom", "piston_side", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // TNT
    if block == "tnt" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["tnt_top", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["tnt_bottom", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["tnt_side", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Cauldron
    if block == "cauldron" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["cauldron_inner", "cauldron_top", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["cauldron_bottom", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["cauldron_side", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Bookshelf
    if block == "bookshelf" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["planks_oak", "oak_planks"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["bookshelf", "books"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Dirt variants
    if block == "mycelium" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "mycelium_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "mycelium_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "dirt");
            }
        }
    }
    if block == "podzol" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "dirt_podzol_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "dirt_podzol_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "dirt");
            }
        }
    }
    // Terracotta (colored)
    if let Some(color) = block.strip_suffix("_terracotta") {
        for key in [
            format!("glazed_terracotta_{color}"),
            format!("{color}_glazed_terracotta"),
            format!("hardened_clay_stained_{color}"),
            format!("{color}_terracotta"),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "terracotta" || block == "hardened_clay" {
        for key in ["hardened_clay", "terracotta"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Concrete
    if let Some(color) = block.strip_suffix("_concrete") {
        for key in [format!("concrete_{color}"), format!("{color}_concrete")] {
            push_texture_key_aliases(keys, key);
        }
    }
    if let Some(color) = block.strip_suffix("_concrete_powder") {
        for key in [
            format!("concrete_powder_{color}"),
            format!("{color}_concrete_powder"),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Melon / Pumpkin
    if block == "melon_block" || block == "melon" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["melon_top", "melon"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["melon_side", "melon"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "pumpkin" || block == "carved_pumpkin" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["pumpkin_top", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["pumpkin_face_off", "pumpkin_side", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "lit_pumpkin" || block == "jack_o_lantern" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["pumpkin_top", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["pumpkin_face_on", "pumpkin_side", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Cake
    if block == "cake" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "cake_top");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "cake_bottom");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "cake_side");
            }
        }
    }
    // Jukebox
    if block == "jukebox" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["jukebox_top", "jukebox"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            _ => {
                for key in ["jukebox_side", "jukebox"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Glowstone / Sea lantern / Shroomlight
    if block == "glowstone" {
        for key in ["glowstone", "glowstone_diamond"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "sea_lantern" {
        for key in ["sea_lantern", "sealantern"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "shroomlight" {
        for key in ["shroomlight", "shroom_light"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Smooth stone
    if block == "smooth_stone" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["smooth_stone", "stone_slab_top"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["smooth_stone", "stone_slab_side"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Quartz
    if block == "quartz_block" || block.starts_with("quartz") {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["quartz_block_top", "quartz_block", "quartz"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["quartz_block_side", "quartz_block", "quartz"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Purpur
    if block == "purpur_block" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["purpur_block_top", "purpur_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["purpur_block_side", "purpur_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Sponge
    if block == "sponge" {
        push_texture_key_aliases(keys, "sponge");
    }
    if block == "wet_sponge" {
        for key in ["sponge_wet", "sponge"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // End stone
    if block == "end_stone" {
        for key in ["end_stone", "endstone"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Netherrack
    if block == "netherrack" {
        for key in ["netherrack", "netherrack_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Soul sand
    if block == "soul_sand" {
        for key in ["soul_sand", "soulsand"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Ancient debris
    if block == "ancient_debris" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["ancient_debris_top", "ancient_debris"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["ancient_debris_side", "ancient_debris"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Hay block
    if block == "hay_block" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["hay_block_top", "hay_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["hay_block_side", "hay_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Sculk catalyst
    if block == "sculk_catalyst" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "sculk_catalyst_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "sculk_catalyst_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "sculk_catalyst_bottom");
            }
        }
    }
    // Ore generic fallback
    if block.ends_with("_ore") {
        let ore_name = block.strip_suffix("_ore").unwrap_or(block);
        push_texture_key_aliases(keys, &format!("ore_{ore_name}"));
    }
    // Noteblock
    if block == "noteblock" || block == "note_block" {
        for key in ["noteblock", "note_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Command block
    if block.contains("command_block") {
        for key in ["command_block_front", "command_block_side", "command_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Spawner
    if block == "mob_spawner" || block == "spawner" {
        for key in ["mob_spawner", "spawner"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Daylight detector
    if block == "daylight_detector" || block == "daylight_detector_inverted" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "daylight_detector_top");
            }
            ObjTextureSlot::Side | ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "daylight_detector_side");
            }
        }
    }
    // Moss block
    if block == "moss_block" {
        for key in ["moss_block", "moss"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Amethyst
    if block.contains("amethyst") {
        push_texture_key_aliases(keys, block);
        push_texture_key_aliases(keys, "amethyst_block");
    }
    // Copper blocks (oxidation variants, excluding chests)
    if block.contains("copper") && !block.contains("chest") {
        let base = block.trim_start_matches("waxed_");
        push_texture_key_aliases(keys, base);
    }
    // Packed mud / mud brick
    if block == "mud" {
        push_texture_key_aliases(keys, "mud");
    }
    if block == "packed_mud" {
        push_texture_key_aliases(keys, "packed_mud");
    }
    // Chiseled bookshelf
    if block == "chiseled_bookshelf" {
        for key in ["chiseled_bookshelf", "chiseled_bookshelf_side"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Sand aliases
    if block == "red_sand" {
        for key in ["red_sand", "sand_red"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Nether gold ore
    if block == "nether_gold_ore" {
        for key in ["nether_gold_ore", "gold_ore_nether"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Dried kelp block
    if block == "dried_kelp_block" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["dried_kelp_top", "dried_kelp_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["dried_kelp_side", "dried_kelp_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Barrel textures
    if block == "barrel" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["barrel_top", "barrel_top_open", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["barrel_bottom", "barrel_top", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["barrel_side", "barrel"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Water
    if is_water_block(block) {
        for key in [
            "still_water",
            "flowing_water",
            "water_still",
            "water_flow",
            "still_water_grey",
            "flowing_water_grey",
            "water",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Lava
    if is_lava_block(block) {
        for key in [
            "still_lava",
            "flowing_lava",
            "lava_still",
            "lava_flow",
            "lava",
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Crafting table
    if block == "crafting_table" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["crafting_table_top", "crafting_table"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in [
                    "crafting_table_side",
                    "crafting_table_front",
                    "crafting_table",
                ] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["planks_oak", "oak_planks", "crafting_table"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Furnace variants
    if block == "furnace" || block == "lit_furnace" {
        let is_lit = block == "lit_furnace";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["furnace_top", "furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in [
                        "furnace_front_on",
                        "furnace_front",
                        "furnace_side",
                        "furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in [
                        "furnace_front_off",
                        "furnace_front",
                        "furnace_side",
                        "furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["furnace_top", "furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "smoker" || block == "lit_smoker" {
        let is_lit = block == "lit_smoker";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["smoker_top", "smoker"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in ["smoker_front_on", "smoker_front", "smoker_side", "smoker"] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in ["smoker_front_off", "smoker_front", "smoker_side", "smoker"] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["smoker_bottom", "smoker"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "blast_furnace" || block == "lit_blast_furnace" {
        let is_lit = block == "lit_blast_furnace";
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["blast_furnace_top", "blast_furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                if is_lit {
                    for key in [
                        "blast_furnace_front_on",
                        "blast_furnace_front",
                        "blast_furnace_side",
                        "blast_furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                } else {
                    for key in [
                        "blast_furnace_front_off",
                        "blast_furnace_front",
                        "blast_furnace_side",
                        "blast_furnace",
                    ] {
                        push_texture_key_aliases(keys, key);
                    }
                }
            }
            ObjTextureSlot::Down => {
                for key in ["blast_furnace_top", "blast_furnace"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Dispenser/Dropper
    if block == "dispenser" || block == "dropper" {
        let block_str = block.to_owned();
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, &format!("{block_str}_top"));
                push_texture_key_aliases(keys, "furnace_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, &format!("{block_str}_front_horizontal"));
                push_texture_key_aliases(keys, &format!("{block_str}_front"));
                push_texture_key_aliases(keys, &format!("{block_str}_side"));
                push_texture_key_aliases(keys, block);
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, &format!("{block_str}_top"));
                push_texture_key_aliases(keys, block);
            }
        }
    }
    // Observer
    if block == "observer" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["observer_top", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["observer_front", "observer_side", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["observer_back", "observer_top", "observer"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Piston
    if block == "piston" || block == "sticky_piston" {
        let top_key = if block == "sticky_piston" {
            "piston_top_sticky"
        } else {
            "piston_top_normal"
        };
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in [top_key, "piston_top", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["piston_side", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["piston_bottom", "piston_side", "piston"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // TNT
    if block == "tnt" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["tnt_top", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["tnt_bottom", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["tnt_side", "tnt"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Cauldron
    if block == "cauldron" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["cauldron_inner", "cauldron_top", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Down => {
                for key in ["cauldron_bottom", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["cauldron_side", "cauldron"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Bookshelf
    if block == "bookshelf" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["planks_oak", "oak_planks"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["bookshelf", "books"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Dirt variants
    if block == "mycelium" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "mycelium_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "mycelium_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "dirt");
            }
        }
    }
    if block == "podzol" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "dirt_podzol_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "dirt_podzol_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "dirt");
            }
        }
    }
    // Terracotta (stained)
    if let Some(color) = block.strip_suffix("_terracotta") {
        for key in [
            format!("glazed_terracotta_{color}"),
            format!("{color}_glazed_terracotta"),
            format!("hardened_clay_stained_{color}"),
            format!("{color}_terracotta"),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "terracotta" || block == "hardened_clay" {
        for key in ["hardened_clay", "terracotta"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Concrete
    if let Some(color) = block.strip_suffix("_concrete") {
        for key in [format!("concrete_{color}"), format!("{color}_concrete")] {
            push_texture_key_aliases(keys, key);
        }
    }
    if let Some(color) = block.strip_suffix("_concrete_powder") {
        for key in [
            format!("concrete_powder_{color}"),
            format!("{color}_concrete_powder"),
        ] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Melon / Pumpkin
    if block == "melon_block" || block == "melon" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["melon_top", "melon"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["melon_side", "melon"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "pumpkin" || block == "carved_pumpkin" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["pumpkin_top", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["pumpkin_face_off", "pumpkin_side", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    if block == "lit_pumpkin" || block == "jack_o_lantern" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["pumpkin_top", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["pumpkin_face_on", "pumpkin_side", "pumpkin"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Cake
    if block == "cake" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "cake_top");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "cake_bottom");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "cake_side");
            }
        }
    }
    // Jukebox
    if block == "jukebox" {
        match texture_slot {
            ObjTextureSlot::Up => {
                for key in ["jukebox_top", "jukebox"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            _ => {
                for key in ["jukebox_side", "jukebox"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Glowstone / Sea lantern / Shroomlight
    if block == "glowstone" {
        for key in ["glowstone", "glowstone_diamond"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "sea_lantern" {
        for key in ["sea_lantern", "sealantern"] {
            push_texture_key_aliases(keys, key);
        }
    }
    if block == "shroomlight" {
        for key in ["shroomlight", "shroom_light"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Smooth stone
    if block == "smooth_stone" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["smooth_stone", "stone_slab_top"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["smooth_stone", "stone_slab_side"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Quartz
    if block == "quartz_block" || block.starts_with("quartz") {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["quartz_block_top", "quartz_block", "quartz"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["quartz_block_side", "quartz_block", "quartz"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Purpur
    if block == "purpur_block" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["purpur_block_top", "purpur_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["purpur_block_side", "purpur_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Sponge
    if block == "sponge" {
        push_texture_key_aliases(keys, "sponge");
    }
    if block == "wet_sponge" {
        for key in ["sponge_wet", "sponge"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // End stone
    if block == "end_stone" {
        for key in ["end_stone", "endstone"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Netherrack
    if block == "netherrack" {
        for key in ["netherrack", "netherrack_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Soul sand
    if block == "soul_sand" {
        for key in ["soul_sand", "soulsand"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Ancient debris
    if block == "ancient_debris" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["ancient_debris_top", "ancient_debris"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["ancient_debris_side", "ancient_debris"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Hay block
    if block == "hay_block" {
        match texture_slot {
            ObjTextureSlot::Up | ObjTextureSlot::Down => {
                for key in ["hay_block_top", "hay_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
            ObjTextureSlot::Side => {
                for key in ["hay_block_side", "hay_block"] {
                    push_texture_key_aliases(keys, key);
                }
            }
        }
    }
    // Sculk
    if block == "sculk_catalyst" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "sculk_catalyst_top");
            }
            ObjTextureSlot::Side => {
                push_texture_key_aliases(keys, "sculk_catalyst_side");
            }
            ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "sculk_catalyst_bottom");
            }
        }
    }
    // Ore generic fallback
    if block.ends_with("_ore") {
        let ore_name = block.strip_suffix("_ore").unwrap_or(block);
        push_texture_key_aliases(keys, &format!("ore_{ore_name}"));
    }
    // Noteblock
    if block == "noteblock" || block == "note_block" {
        for key in ["noteblock", "note_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Command block
    if block.contains("command_block") {
        for key in ["command_block_front", "command_block_side", "command_block"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Spawner
    if block == "mob_spawner" || block == "spawner" {
        for key in ["mob_spawner", "spawner"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Daylight detector
    if block == "daylight_detector" || block == "daylight_detector_inverted" {
        match texture_slot {
            ObjTextureSlot::Up => {
                push_texture_key_aliases(keys, "daylight_detector_top");
            }
            ObjTextureSlot::Side | ObjTextureSlot::Down => {
                push_texture_key_aliases(keys, "daylight_detector_side");
            }
        }
    }
    // Moss block
    if block == "moss_block" {
        for key in ["moss_block", "moss"] {
            push_texture_key_aliases(keys, key);
        }
    }
    // Amethyst
    if block.contains("amethyst") {
        push_texture_key_aliases(keys, block);
        push_texture_key_aliases(keys, "amethyst_block");
    }
}

fn push_wood_planks_texture_aliases(keys: &mut Vec<String>, wood: &str) {
    match wood {
        "dark_oak" | "darkoak" | "big_oak" => {
            for key in [
                "wood_big_oak",
                "planks_big_oak",
                "big_oak_planks",
                "dark_oak_planks",
                "planks_dark_oak",
                "wood_dark_oak",
                "planks",
            ] {
                push_texture_key_aliases(keys, key);
            }
        }
        "spruce" => push_bedrock_wood_planks_aliases(keys, wood, "wood_spruce"),
        "birch" => push_bedrock_wood_planks_aliases(keys, wood, "wood_birch"),
        "jungle" => push_bedrock_wood_planks_aliases(keys, wood, "wood_jungle"),
        "acacia" => push_bedrock_wood_planks_aliases(keys, wood, "wood_acacia"),
        "oak" => push_bedrock_wood_planks_aliases(keys, wood, "wood_oak"),
        "mangrove" | "cherry" | "crimson" | "warped" | "pale_oak" | "bamboo" => {
            for key in [
                format!("{wood}_planks"),
                format!("planks_{wood}"),
                format!("wood_{wood}"),
                "planks".to_owned(),
            ] {
                push_texture_key_aliases(keys, key);
            }
        }
        _ => {
            for key in [
                format!("{wood}_planks"),
                format!("planks_{wood}"),
                format!("wood_{wood}"),
                "planks".to_owned(),
            ] {
                push_texture_key_aliases(keys, key);
            }
        }
    }
}

fn push_bedrock_wood_planks_aliases(keys: &mut Vec<String>, wood: &str, bedrock_key: &str) {
    for key in [
        bedrock_key.to_owned(),
        format!("planks_{wood}"),
        format!("{wood}_planks"),
        format!("wood_{wood}"),
        "planks".to_owned(),
    ] {
        push_texture_key_aliases(keys, key);
    }
}

fn chest_texture_aliases(block: &str, slot: ObjTextureSlot) -> Vec<String> {
    let face = match slot {
        ObjTextureSlot::Up | ObjTextureSlot::Down => "top",
        ObjTextureSlot::Side => "side",
    };
    let front_face = if matches!(slot, ObjTextureSlot::Side) {
        Some("front")
    } else {
        None
    };
    let inventory_base = match block {
        "ender_chest" => "ender_chest",
        "trapped_chest" => "chest",
        value if value.starts_with("waxed_") => value.trim_start_matches("waxed_"),
        value => value,
    };
    let entity_base = match block {
        "trapped_chest" => "trapped",
        "ender_chest" => "ender",
        "copper_chest" | "waxed_copper_chest" => "copper_default",
        "exposed_copper_chest" | "waxed_exposed_copper_chest" => "copper_exposed",
        "weathered_copper_chest" | "waxed_weathered_copper_chest" => "copper_weathered",
        "oxidized_copper_chest" | "waxed_oxidized_copper_chest" => "copper_oxidized",
        _ => "normal",
    };
    let mut keys = Vec::with_capacity(12);
    if let Some(front_face) = front_face {
        let front_base = if block == "trapped_chest" {
            "trapped_chest"
        } else {
            inventory_base
        };
        keys.push(format!("{front_base}_inventory_{front_face}"));
        keys.push(format!("{front_base}_{front_face}"));
    }
    keys.push(format!("{inventory_base}_inventory_{face}"));
    keys.push(format!("{inventory_base}_{face}"));
    if inventory_base != "chest" && inventory_base.ends_with("_chest") {
        keys.push(format!("chest_inventory_{face}"));
    }
    keys.push(format!("chest_{face}"));
    keys.push(format!("entity/chest/{entity_base}"));
    keys.push(format!("chest/{entity_base}"));
    keys.push(block.to_owned());
    if entity_base != "normal" {
        keys.push(format!("{entity_base}_chest"));
    }
    if matches!(slot, ObjTextureSlot::Side) {
        keys.push("chest_front".to_owned());
        keys.push("chest_side".to_owned());
        if block == "trapped_chest" {
            keys.push("trapped_chest_front".to_owned());
        }
        if block == "ender_chest" {
            keys.push("ender_chest_front".to_owned());
            keys.push("ender_chest_side".to_owned());
        }
    } else {
        keys.push("chest_top".to_owned());
        if block == "ender_chest" {
            keys.push("ender_chest_top".to_owned());
        }
    }
    keys
}

fn is_sign_texture_block(block: &str) -> bool {
    matches!(
        block,
        "sign" | "standing_sign" | "wall_sign" | "hanging_sign" | "wall_hanging_sign"
    ) || block.ends_with("_standing_sign")
        || block.ends_with("_wall_sign")
        || block.ends_with("_hanging_sign")
}

fn is_bed_texture_block(block: &str) -> bool {
    block == "bed" || block.ends_with("_bed")
}

/// Bed colour from the block name, matching bed.entity.json's texture keys.
fn bed_colour(block: &str) -> &str {
    block
        .strip_suffix("_bed")
        .filter(|colour| !colour.is_empty())
        .unwrap_or("white")
}

/// Maps a skull block to its real texture key.
///
/// Vanilla `blocks.json` maps every skull to the shared `skull` key, which points at
/// `textures/blocks/soul_sand` as a placeholder. The real art lives in the entity textures, so
/// heads must be redirected there or they render as soul sand.
/// Maps a chest block to its 64x64 entity sheet.
///
/// The pack ships `normal`, `trapped`, `ender` and one `copper_<stage>` sheet per weathering
/// stage; the textures directory holds no per-face tiles for the in-world model.
fn chest_entity_texture_key(block: &str) -> Option<&'static str> {
    match block {
        "chest" => return Some("textures/entity/chest/normal"),
        "trapped_chest" => return Some("textures/entity/chest/trapped"),
        "ender_chest" => return Some("textures/entity/chest/ender"),
        _ => {}
    }
    let prefix = block.strip_suffix("copper_chest")?;
    let stage = prefix.strip_suffix('_').unwrap_or(prefix);
    Some(match stage {
        "exposed" | "waxed_exposed" => "textures/entity/chest/copper_exposed",
        "weathered" | "waxed_weathered" => "textures/entity/chest/copper_weathered",
        "oxidized" | "waxed_oxidized" => "textures/entity/chest/copper_oxidized",
        _ => "textures/entity/chest/copper_default",
    })
}

fn skull_entity_texture_key(block: &str) -> Option<&'static str> {
    match block {
        "skeleton_skull" => Some("textures/entity/skulls/skeleton"),
        "wither_skeleton_skull" => Some("textures/entity/skulls/wither_skeleton"),
        "zombie_head" => Some("textures/entity/skulls/zombie"),
        "creeper_head" => Some("textures/entity/skulls/creeper"),
        // `entity/skull.entity.json` binds the `default`/`steve` skull variant to this 64x64
        // player skin. `textures/entity/char` is the legacy 16x16 humanoid sheet, not a head.
        "player_head" => Some("textures/entity/steve"),
        "dragon_head" => Some("textures/entity/dragon/dragon"),
        "piglin_head" => Some("textures/entity/piglin/piglin"),
        _ => None,
    }
}

fn sign_texture_aliases(block: &str) -> Vec<String> {
    let mut keys = Vec::with_capacity(24);
    if matches!(block, "standing_sign" | "wall_sign") {
        keys.push("entity/sign".to_owned());
        keys.push("sign".to_owned());
        return keys;
    }
    if block == "hanging_sign" {
        keys.push("entity/hanging_sign".to_owned());
        keys.push("hanging_sign".to_owned());
        return keys;
    }

    if let Some(wood) = block
        .strip_suffix("_standing_sign")
        .or_else(|| block.strip_suffix("_wall_sign"))
    {
        if matches!(wood, "oak" | "wood") {
            // Oak signs use the unprefixed `entity/sign` art.
            keys.push("entity/sign".to_owned());
            keys.push("sign".to_owned());
        }
        for wood in sign_wood_name_aliases(wood) {
            keys.push(format!("entity/{wood}_sign"));
            keys.push(format!("entity/sign_{wood}"));
            keys.push(format!("entity/signs/{wood}"));
            keys.push(format!("{wood}_sign"));
            keys.push(format!("sign_{wood}"));
        }
    }
    if let Some(wood) = block
        .strip_suffix("_wall_hanging_sign")
        .or_else(|| block.strip_suffix("_hanging_sign"))
    {
        keys.push(format!("entity/{block}"));
        for wood in sign_wood_name_aliases(wood) {
            keys.push(format!("entity/{wood}_hanging_sign"));
            keys.push(format!("entity/signs/hanging/{wood}"));
            keys.push(format!("{wood}_hanging_sign"));
            keys.push(format!("hanging_sign_{wood}"));
            keys.push(format!("{wood}_sign"));
            keys.push(format!("sign_{wood}"));
        }
    }
    keys.push(block.to_owned());
    keys
}

fn sign_wood_name_aliases(wood: &str) -> Vec<String> {
    let mut aliases = Vec::with_capacity(3);
    push_unique_string(&mut aliases, wood.to_owned());
    match wood {
        "dark_oak" => {
            push_unique_string(&mut aliases, "darkoak".to_owned());
            push_unique_string(&mut aliases, "big_oak".to_owned());
        }
        "darkoak" | "big_oak" => {
            push_unique_string(&mut aliases, "dark_oak".to_owned());
            push_unique_string(&mut aliases, "darkoak".to_owned());
        }
        _ => {}
    }
    aliases
}

fn copper_golem_texture_key(block: &str) -> Option<&'static str> {
    let block = block.strip_prefix("waxed_").unwrap_or(block);
    match block {
        "copper_golem_statue" => Some("copper_golem"),
        "exposed_copper_golem_statue" => Some("copper_golem_exposed"),
        "weathered_copper_golem_statue" => Some("copper_golem_weathered"),
        "oxidized_copper_golem_statue" => Some("copper_golem_oxidized"),
        _ => None,
    }
}

fn push_texture_key_aliases(keys: &mut Vec<String>, texture_key: impl AsRef<str>) {
    let normalized = normalize_texture_key(texture_key.as_ref());
    if normalized.is_empty() {
        return;
    }

    let mut aliases = Vec::with_capacity(8);
    push_unique_string(&mut aliases, normalized.clone());
    if let Some(stripped) = normalized.strip_prefix("minecraft:") {
        push_unique_string(&mut aliases, stripped.to_owned());
    }
    if let Some(stripped) = strip_texture_face_suffix(&normalized) {
        push_unique_string(&mut aliases, stripped);
    }
    if let Some(file_name) = normalized
        .rsplit('/')
        .next()
        .filter(|name| *name != normalized.as_str())
    {
        push_unique_string(&mut aliases, file_name.to_owned());
        if let Some(stripped) = file_name.strip_prefix("minecraft:") {
            push_unique_string(&mut aliases, stripped.to_owned());
        }
        if let Some(stripped) = strip_texture_face_suffix(file_name) {
            push_unique_string(&mut aliases, stripped);
        }
    }

    for alias in aliases {
        push_unique_string(keys, alias);
    }
}

fn strip_texture_face_suffix(value: &str) -> Option<String> {
    for suffix in [
        "_top", "_bottom", "_up", "_down", "_side", "_north", "_south", "_east", "_west",
    ] {
        if let Some(stripped) = value
            .strip_suffix(suffix)
            .filter(|stripped| !stripped.is_empty())
        {
            return Some(stripped.to_owned());
        }
    }
    None
}

fn push_unique_string(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NamedObjMaterial, ObjDocumentHeader, ObjExportMaterial, ObjFace, ObjMaterial, ObjMeshFace,
        ObjMeshFaceSource, ObjTextureCopy, ObjTextureResolver, alpha_mask_texture_image,
        alpha_texture_path, cake_candle_block, default_face_uvs_from_corners, document_string,
        export_face_groups, export_face_sources, export_material_library, face_material_name,
        face_normal_from_triangle, face_texture_slot_suffix, faces_string, material_library_string,
        material_name, material_slot_component, mesh_face_materials, mesh_faces_from_source,
        mesh_faces_string, path_starts_with_directory, slot_material_name, texture_copies,
        write_texture_copy,
    };
    use std::borrow::Cow;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    #[test]
    fn alpha_mask_export_writes_real_alpha_channel_and_matching_luminance() {
        let source = image::RgbaImage::from_raw(2, 1, vec![255, 255, 255, 0, 255, 255, 255, 255])
            .expect("valid fixture");
        let mask = alpha_mask_texture_image(image::DynamicImage::ImageRgba8(source)).to_rgba8();
        assert_eq!(mask.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert_eq!(mask.get_pixel(mask.width() - 1, 0).0, [255, 255, 255, 255]);
    }

    #[test]
    fn material_library_should_emit_alpha_map_for_cutout_detail_textures() {
        let material = ObjMaterial::from_preview_color(
            "minecraft_redstone_wire__mat_up",
            [0.8, 0.0, 0.0, 1.0],
            Some("textures/blocks/redstone_dust_cross.png".to_owned()),
        );

        let material_library = material_library_string([NamedObjMaterial {
            name: Cow::Borrowed("minecraft_redstone_wire__mat_up"),
            material: material.clone(),
        }]);

        assert!(material_library.contains("map_d textures/blocks/redstone_dust_cross_alpha.png"));
        assert_eq!(
            material.alpha_texture_path.as_deref(),
            Some("textures/blocks/redstone_dust_cross_alpha.png")
        );
    }

    #[test]
    fn candle_cake_slot_should_resolve_to_candle_block_name() {
        assert_eq!(cake_candle_block("candle_cake").as_deref(), Some("candle"));
        assert_eq!(
            cake_candle_block("blue_candle_cake").as_deref(),
            Some("blue_candle")
        );
        assert_eq!(cake_candle_block("cake"), None);
    }

    #[test]
    fn material_library_should_tint_grass_top_but_not_plain_stone() {
        let grass = ObjMaterial::from_preview_color(
            "minecraft_grass_block_up",
            [0.25, 0.70, 0.20, 1.0],
            Some("textures/blocks/grass_top.png".to_owned()),
        );
        let grass_slot = ObjMaterial::from_preview_color(
            "minecraft_grass__mat_up",
            [0.25, 0.70, 0.20, 1.0],
            Some("textures/blocks/grass_top.png".to_owned()),
        );
        let grass_side = ObjMaterial::from_preview_color(
            "minecraft_grass__mat_side",
            [0.25, 0.70, 0.20, 1.0],
            Some("textures/blocks/grass_side_carried.png".to_owned()),
        );
        let water = ObjMaterial::from_preview_color(
            "minecraft_flowing_water__mat_up",
            [1.0, 1.0, 1.0, 1.0],
            Some("textures/blocks/water_still.png".to_owned()),
        );
        let stone = ObjMaterial::from_preview_color(
            "minecraft_stone_side",
            [0.25, 0.70, 0.20, 0.4],
            Some("textures/blocks/stone.png".to_owned()),
        );

        assert_eq!(grass.texture_tint, Some([0.25, 0.70, 0.20]));
        assert_eq!(grass_slot.texture_tint, Some([0.25, 0.70, 0.20]));
        assert!(grass_side.use_texture_alpha);
        assert_eq!(water.texture_tint, Some([0.267, 0.686, 0.961]));
        assert!((water.dissolve - 0.65).abs() < f32::EPSILON);
        assert_eq!(stone.texture_tint, None);
        assert_eq!(stone.diffuse_color, [1.0, 1.0, 1.0]);
        assert_eq!(stone.dissolve, 1.0);
    }

    #[test]
    fn material_library_should_use_preview_color_when_texture_is_missing() {
        let material = ObjMaterial::from_preview_color(
            "minecraft_unknown_side",
            [0.25, 0.50, 0.75, 0.40],
            None,
        );

        let material_library = material_library_string([NamedObjMaterial {
            name: Cow::Borrowed("minecraft_unknown_side"),
            material,
        }]);

        assert!(material_library.contains("Kd 0.250000 0.500000 0.750000"));
        assert!(material_library.contains("d 0.400000"));
        assert!(!material_library.contains("map_Kd"));
    }

    #[test]
    fn material_library_should_emit_alpha_maps_for_named_cutout_textures() {
        let materials = [
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_iron_bars_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_iron_bars_side",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/iron_bars.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_glass_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_glass_side",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/glass.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_black_stained_glass_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_black_stained_glass_side",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/glass_black.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_glass_pane__mat_east"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_glass_pane__mat_east",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/glass_pane_top.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_poppy_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_poppy_side",
                    [0.45, 0.72, 0.33, 1.0],
                    Some("textures/blocks/flower_rose.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_web_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_web_side",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/web.png".to_owned()),
                ),
            },
            NamedObjMaterial {
                name: Cow::Borrowed("minecraft_copper_grate_side"),
                material: ObjMaterial::from_preview_color(
                    "minecraft_copper_grate_side",
                    [1.0, 1.0, 1.0, 1.0],
                    Some("textures/blocks/copper_grate.png".to_owned()),
                ),
            },
        ];

        let material_library = material_library_string(materials);

        assert!(material_library.contains("map_d textures/blocks/iron_bars_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/glass_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/glass_black_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/glass_pane_top_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/flower_rose_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/web_alpha.png"));
        assert!(material_library.contains("map_d textures/blocks/copper_grate_alpha.png"));
        assert!(material_library.contains("d 1.000000"));
        assert!(material_library.contains("illum 4"));
    }

    #[test]
    fn texture_resolver_should_resolve_redstone_wire_cross_and_line() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{
                "texture_data": {
                    "redstone_dust_cross": {"textures":"textures/blocks/redstone_dust_cross"},
                    "redstone_dust_line": {"textures":"textures/blocks/redstone_dust_line"}
                }
            }"#,
        );
        pack.write_bytes("textures/blocks/redstone_dust_cross.png", b"png");
        pack.write_bytes("textures/blocks/redstone_dust_line.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let cross = resolver
            .texture_for("minecraft_redstone_wire__mat_up", [0, 1, 0])
            .unwrap_or_else(|| panic!("missing redstone cross texture"));
        let line = resolver
            .texture_for("minecraft_redstone_wire__mat_down", [0, 1, 0])
            .unwrap_or_else(|| panic!("missing redstone line texture"));

        assert_eq!(
            cross.relative_path.as_str(),
            "textures/blocks/redstone_dust_cross.png"
        );
        assert_eq!(
            line.relative_path.as_str(),
            "textures/blocks/redstone_dust_line.png"
        );
    }

    #[test]
    fn material_index_cache_round_trips_and_falls_back_on_staleness() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{"texture_data":{"stone":{"textures":"textures/blocks/stone"}}}"#,
        );
        pack.write_bytes("textures/blocks/stone.png", b"png");
        let cache = tempfile::tempdir().unwrap();

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        resolver.open_material_index(cache.path(), 7);
        let first = resolver
            .texture_for("minecraft_stone", [0, 0, 1])
            .unwrap_or_else(|| panic!("direct resolve"));
        assert_eq!(first.relative_path, "textures/blocks/stone.png");
        let missing = resolver.texture_for("minecraft_no_such_block", [0, 0, 1]);
        assert!(missing.is_none());
        resolver.flush_material_index();
        assert!(
            cache
                .path()
                .join("material_index_0000000000000007.json")
                .is_file()
        );

        let cached = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        cached.open_material_index(cache.path(), 7);
        let again = cached
            .texture_for("minecraft_stone", [0, 0, 1])
            .unwrap_or_else(|| panic!("cache round trip"));
        assert_eq!(again, first);
        assert!(
            cached
                .texture_for("minecraft_no_such_block", [0, 0, 1])
                .is_none()
        );

        // A different stamp rotates the file; the stale entry never leaks in.
        let rotated = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        rotated.open_material_index(cache.path(), 8);
        assert_eq!(
            rotated.texture_for("minecraft_stone", [0, 0, 1]),
            Some(first)
        );

        // A corrupt cache file degrades to full resolution.
        std::fs::write(
            cache.path().join("material_index_0000000000000007.json"),
            "not json",
        )
        .unwrap();
        let repaired = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        repaired.open_material_index(cache.path(), 7);
        assert_eq!(
            repaired
                .texture_for("minecraft_stone", [0, 0, 1])
                .map(|t| t.relative_path),
            Some("textures/blocks/stone.png".to_owned())
        );
    }

    #[test]
    fn texture_resolver_should_match_camel_case_blocks_json_from_snake_case_ids() {
        let pack = TestPack::new();
        pack.write(
            "blocks.json",
            r#"{
                "pistonArmCollision": {"textures": "piston_top"},
                "stickyPistonArmCollision": {"textures": "piston_top"}
            }"#,
        );
        pack.write(
            "textures/terrain_texture.json",
            r#"{"texture_data":{"piston_top":{"textures":"textures/blocks/piston_top"}}}"#,
        );
        pack.write_bytes("textures/blocks/piston_top.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        for material in [
            "minecraft_piston_arm_collision",
            "minecraft_sticky_piston_arm_collision",
        ] {
            let resolved = resolver
                .texture_for(material, [0, 0, 1])
                .unwrap_or_else(|| panic!("missing texture for {material}"));
            assert_eq!(resolved.relative_path, "textures/blocks/piston_top.png");
        }
    }

    #[test]
    fn firework_star_uses_charge_icon_unless_the_pack_maps_it_explicitly() {
        let pack = TestPack::new();
        pack.write_bytes("textures/items/fireworks_charge.tga", b"tga");
        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let texture = resolver.item_texture("minecraft:firework_star").unwrap();
        assert!(
            texture
                .source_path
                .path()
                .ends_with("textures/items/fireworks_charge.tga")
        );
        pack.write(
            "textures/item_texture.json",
            r#"{
            "texture_data":{"firework_star":{"textures":"textures/items/custom_star"}}
        }"#,
        );
        pack.write_bytes("textures/items/custom_star.png", b"png");
        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        assert!(
            resolver
                .item_texture("minecraft:firework_star")
                .unwrap()
                .source_path
                .path()
                .ends_with("textures/items/custom_star.png")
        );
    }

    #[test]
    fn texture_resolver_should_alias_iron_chain_to_chain_textures() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{"texture_data":{"chain1":{"textures":"textures/blocks/chain1"}}}"#,
        );
        pack.write_bytes("textures/blocks/chain1.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let resolved = resolver
            .texture_for("minecraft_iron_chain", [0, 0, 1])
            .unwrap_or_else(|| panic!("missing chain texture"));

        assert_eq!(resolved.relative_path, "textures/blocks/chain1.png");
    }

    #[test]
    fn texture_resolver_should_ignore_item_texture_json_for_block_materials() {
        let pack = TestPack::new();
        pack.write(
            "textures/item_texture.json",
            r#"{"texture_data":{"brick":{"textures":"textures/items/brick"}}"#,
        );
        pack.write_bytes("textures/items/brick.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");

        assert!(
            resolver
                .texture_for("minecraft_brick_side", [0, 0, 1])
                .is_none()
        );
    }

    #[test]
    fn texture_resolver_should_resolve_common_variant_aliases_and_block_faces() {
        let pack = TestPack::new();
        pack.write(
            "blocks.json",
            r#"{
                "grass": {
                    "textures": {
                        "up": "grass_top",
                        "down": "grass_bottom",
                        "side": "grass_side"
                    },
                    "carried_textures": {
                        "side": "grass_side_carried"
                    }
                },
                "torch": { "textures": "torch_on" },
                "chest": {
                    "textures": {
                        "up": "chest_inventory_top",
                        "down": "chest_inventory_top",
                        "north": "chest_inventory_side",
                        "south": "chest_inventory_front",
                        "west": "chest_inventory_side",
                        "east": "chest_inventory_side"
                    }
                },
                "hopper": {
                    "textures": {
                        "up": "hopper_top",
                        "down": "hopper_inside",
                        "north": "hopper_outside",
                        "south": "hopper_outside",
                        "west": "hopper_outside",
                        "east": "hopper_outside"
                    }
                },
                "spruce_fence_gate": {
                    "textures": "wood_spruce"
                },
                "glass_pane": {
                    "textures": {
                        "down": "glass",
                        "east": "glass_pane_top",
                        "north": "glass",
                        "south": "glass",
                        "up": "glass",
                        "west": "glass"
                    }
                }
            }"#,
        );
        pack.write(
            "textures/terrain_texture.json",
            r#"{
                "texture_data": {
                    "wool_colored_red": {"textures":"textures/blocks/wool_colored_red"},
                    "wool_colored_blue": {"textures":"textures/blocks/wool_colored_blue"},
                    "brick_block": {"textures":"textures/blocks/brick_block"},
                    "wood_big_oak": {"textures":"textures/blocks/wood_big_oak"},
                    "iron_bars": {"textures":"textures/blocks/iron_bars"},
                    "portal": {"textures":"textures/blocks/portal"},
                    "shulker_top_blue": {"textures":"textures/blocks/shulker_top_blue"},
                    "grass_top": {"textures":"textures/blocks/grass_top"},
                    "grass_bottom": {"textures":"textures/blocks/dirt"},
                    "grass_side_carried": {"textures":"textures/blocks/grass_side_carried"},
                    "torch_on": {"textures":"textures/blocks/torch_on"},
                    "chest_inventory_top": {"textures":"textures/blocks/chest_top"},
                    "chest_inventory_side": {"textures":"textures/blocks/chest_side"},
                    "chest_inventory_front": {"textures":"textures/blocks/chest_front"},
                    "hopper_top": {"textures":"textures/blocks/hopper_top"},
                    "hopper_inside": {"textures":"textures/blocks/hopper_inside"},
                    "hopper_outside": {"textures":"textures/blocks/hopper_outside"},
                    "wood_spruce": {"textures":"textures/blocks/wood_spruce"},
                    "wood_birch": {"textures":"textures/blocks/wood_birch"},
                    "flattened_anvil_top": {"textures":"textures/blocks/anvil_top_damaged_0"},
                    "anvil_top_damaged_x": {"textures": ["textures/blocks/anvil_top_damaged_0", "textures/blocks/anvil_top_damaged_1", "textures/blocks/anvil_top_damaged_2", "textures/blocks/anvil_base"]},
                    "glass": {"textures":"textures/blocks/glass"},
                    "glass_pane_top": {"textures":"textures/blocks/glass_pane_top"},
                    "still_water": {"textures":"textures/blocks/water_still"}
                }
            }"#,
        );
        for file_name in [
            "wool_colored_red.png",
            "wool_colored_blue.png",
            "brick_block.png",
            "wood_big_oak.png",
            "iron_bars.png",
            "portal.png",
            "shulker_top_blue.png",
            "grass_top.png",
            "dirt.png",
            "grass_side_carried.png",
            "torch_on.png",
            "chest_top.png",
            "chest_side.png",
            "chest_front.png",
            "hopper_top.png",
            "hopper_inside.png",
            "hopper_outside.png",
            "wood_spruce.png",
            "wood_birch.png",
            "anvil_top_damaged_0.png",
            "anvil_top_damaged_1.png",
            "anvil_top_damaged_2.png",
            "anvil_base.png",
            "glass.png",
            "glass_pane_top.png",
            "water_still.png",
        ] {
            pack.write_bytes(&format!("textures/blocks/{file_name}"), b"png");
        }
        pack.write_bytes("textures/entity/oak_sign.png", b"png");
        pack.write_bytes("textures/entity/sign_darkoak.png", b"png");
        pack.write_bytes(
            "textures/entity/copper_golem/copper_golem_weathered.png",
            b"png",
        );

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");

        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_red_wool_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/wool_colored_red.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_blue_wool_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/wool_colored_blue.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_bricks_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/brick_block.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_dark_oak_planks_side", [0, 0, 1])
                .as_deref(),
            Some("textures/blocks/wood_big_oak.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_iron_bars_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/iron_bars.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_portal_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/portal.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_blue_shulker_box_up", [0, 1, 0])
                .as_deref(),
            Some("textures/blocks/shulker_top_blue.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_grass_block_up", [0, 1, 0]).as_deref(),
            Some("textures/blocks/grass_top.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_grass_block_down", [0, -1, 0]).as_deref(),
            Some("textures/blocks/dirt.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_grass_block_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/grass_side_carried.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_torch_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/torch_on.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_chest_up", [0, 1, 0]).as_deref(),
            Some("textures/blocks/chest_top.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_chest_south", [0, 0, -1]).as_deref(),
            Some("textures/blocks/chest_front.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_hopper_down", [0, -1, 0]).as_deref(),
            Some("textures/blocks/hopper_inside.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_hopper_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/hopper_outside.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_spruce_fence_gate_side", [0, 0, 1])
                .as_deref(),
            Some("textures/blocks/wood_spruce.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_birch_fence_gate_side", [0, 0, 1])
                .as_deref(),
            Some("textures/blocks/wood_birch.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_birch_fence_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/wood_birch.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_anvil_up", [0, 1, 0]).as_deref(),
            Some("textures/blocks/anvil_top_damaged_0.png")
        );
        // Capture meshes encode their engine aliases as `bsc_` hex slots; the
        // anvil damage top must pick its frame from the block name, not paint
        // every damaged variant with the pristine texture.
        let top_alias = crate::runtime_capture::encode_texture_slot("flattened_anvil_top");
        assert_eq!(
            resolved_relative_path(
                &resolver,
                &format!("minecraft_anvil__mat_{top_alias}"),
                [0, 1, 0],
            )
            .as_deref(),
            Some("textures/blocks/anvil_top_damaged_0.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                &format!("minecraft_chipped_anvil__mat_{top_alias}"),
                [0, 1, 0],
            )
            .as_deref(),
            Some("textures/blocks/anvil_top_damaged_1.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                &format!("minecraft_damaged_anvil__mat_{top_alias}"),
                [0, 1, 0],
            )
            .as_deref(),
            Some("textures/blocks/anvil_top_damaged_2.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_glass_pane__mat_east", [0, 1, 0])
                .as_deref(),
            Some("textures/blocks/glass_pane_top.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_glass_pane_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/glass.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_flowing_water__mat_up", [0, 1, 0])
                .as_deref(),
            Some("textures/blocks/water_still.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_oak_wall_sign__mat_front", [0, 0, 1])
                .as_deref(),
            Some("textures/entity/oak_sign.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                "minecraft_dark_oak_wall_sign__mat_front",
                [0, 0, 1],
            )
            .as_deref(),
            Some("textures/entity/sign_darkoak.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                "minecraft_waxed_weathered_copper_golem_statue__mat_body",
                [0, 0, 1],
            )
            .as_deref(),
            Some("textures/entity/copper_golem/copper_golem_weathered.png")
        );
    }

    #[test]
    fn texture_resolver_should_resolve_entity_texture_fallbacks() {
        let pack = TestPack::new();
        pack.write_bytes("textures/entity/chest/normal.png", b"png");
        pack.write_bytes("textures/entity/chest/trapped.png", b"png");
        pack.write_bytes("textures/entity/dark_oak_hanging_sign.png", b"png");
        pack.write_bytes("textures/entity/oak_hanging_sign.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");

        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_chest__mat_front", [0, 0, 1]).as_deref(),
            Some("textures/entity/chest/normal.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_trapped_chest_side", [0, 0, 1]).as_deref(),
            Some("textures/entity/chest/trapped.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                "minecraft_dark_oak_hanging_sign__mat_front",
                [0, 0, 1],
            )
            .as_deref(),
            Some("textures/entity/dark_oak_hanging_sign.png")
        );
        assert_eq!(
            resolved_relative_path(
                &resolver,
                "minecraft_oak_wall_hanging_sign__mat_front",
                [0, 0, 1],
            )
            .as_deref(),
            Some("textures/entity/oak_hanging_sign.png")
        );
    }

    #[test]
    fn texture_resolver_should_resolve_material_instances_across_resource_stack() {
        let pack = TestPack::new();
        pack.write(
            "block_pack/blocks/split_block.json",
            r#"{
                "minecraft:block": {
                    "description": { "identifier": "minecraft:split_block" },
                    "components": {
                        "minecraft:material_instances": {
                            "*": { "texture": "split_custom_key" }
                        }
                    }
                }
            }"#,
        );
        pack.write(
            "block_pack/blocks/stonecutter.json",
            r#"{
                "minecraft:block": {
                    "description": { "identifier": "minecraft:stonecutter" },
                    "components": {
                        "minecraft:material_instances": {
                            "*": { "texture": "stonecutter2_side" },
                            "saw": { "texture": "stonecutter2_saw" }
                        }
                    }
                }
            }"#,
        );
        pack.write(
            "texture_pack/textures/terrain_texture.json",
            r#"{
                "texture_data": {
                    "split_custom_key": {"textures":"textures/blocks/split_custom"},
                    "stonecutter2_side": {"textures":"textures/blocks/stonecutter2_side"},
                    "stonecutter2_saw": {"textures":"textures/blocks/stonecutter2_saw"}
                }
            }"#,
        );
        pack.write_bytes("texture_pack/textures/blocks/split_custom.png", b"png");
        pack.write_bytes("texture_pack/textures/blocks/stonecutter2_side.png", b"png");
        pack.write_bytes("texture_pack/textures/blocks/stonecutter2_saw.tga", b"tga");

        let resolver = ObjTextureResolver::with_pack_roots(
            [
                pack.path().join("block_pack"),
                pack.path().join("texture_pack"),
            ],
            "textures",
        );

        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_split_block_side", [0, 0, 1]).as_deref(),
            Some("textures/blocks/split_custom.png")
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_stonecutter__mat_saw", [0, 1, 0])
                .as_deref(),
            Some("textures/blocks/stonecutter2_saw.png")
        );
    }

    #[test]
    fn texture_resolver_should_resolve_versioned_package_overlay_texture() {
        let package = TestPack::new();
        package.write_bytes("data/resource_packs/vanilla/textures/.keep", b"");
        package.write(
            "data/resource_packs/vanilla_1.17.0/blocks.json",
            r#"{"amethyst_cluster":{"textures":"amethyst_cluster"}}"#,
        );
        package.write(
            "data/resource_packs/vanilla_1.17.0/textures/terrain_texture.json",
            r#"{"texture_data":{"amethyst_cluster":{"textures":"textures/blocks/amethyst_cluster"}}}"#,
        );
        package.write_bytes(
            "data/resource_packs/vanilla_1.17.0/textures/blocks/amethyst_cluster.png",
            b"png",
        );

        let resolver = ObjTextureResolver::with_package_roots([package.path()], "textures");

        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_amethyst_cluster_up", [0, 1, 0])
                .as_deref(),
            Some("textures/blocks/amethyst_cluster.png")
        );
    }

    #[test]
    fn texture_resolver_prefers_newest_vanilla_definition_and_texture() {
        let package = TestPack::new();
        package.write_bytes("data/resource_packs/vanilla/textures/.keep", b"");
        for (version, texture) in [("1.21.90", "old"), ("1.21.100", "new")] {
            let root = format!("data/resource_packs/vanilla_{version}");
            package.write(
                &format!("{root}/blocks.json"),
                r#"{"stone":{"textures":"stone"}}"#,
            );
            package.write(
                &format!("{root}/textures/terrain_texture.json"),
                &format!(
                    r#"{{"texture_data":{{"stone":{{"textures":"textures/blocks/{texture}"}}}}}}"#
                ),
            );
            package.write_bytes(&format!("{root}/textures/blocks/{texture}.png"), b"png");
        }
        let resolver = ObjTextureResolver::with_package_roots([package.path()], "textures");
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_stone_up", [0, 1, 0]).as_deref(),
            Some("textures/blocks/new.png")
        );
    }

    #[test]
    fn texture_prefix_should_require_path_separator() {
        assert!(!path_starts_with_directory(
            "texturesamethyst_cluster_up.png",
            "textures"
        ));
        assert!(path_starts_with_directory(
            "textures/amethyst_cluster_up.png",
            "textures"
        ));
    }

    #[test]
    fn missing_overlay_texture_still_uses_lower_pack_mapping() {
        let pack = TestPack::new();
        pack.write("base/blocks.json", r#"{"probe":{"textures":"base_probe"}}"#);
        pack.write(
            "overlay/blocks.json",
            r#"{"probe":{"textures":"absent_probe"}}"#,
        );
        pack.write_bytes("base/textures/blocks/base_probe.png", b"png");
        let resolver = ObjTextureResolver::with_pack_roots(
            [pack.path().join("base"), pack.path().join("overlay")],
            "textures",
        );
        assert_eq!(
            resolved_relative_path(&resolver, "minecraft_probe_up", [0, 1, 0]).as_deref(),
            Some("textures/blocks/base_probe.png"),
        );
        assert!(
            resolver
                .texture_for("minecraft_absent_up", [0, 1, 0])
                .is_none()
        );
    }

    #[test]
    fn obj_export_target_should_use_directory_named_after_selected_obj_stem() {
        let root = TestPack::new();
        let selected_path = root.path().join("chunk-selection.obj");

        let target = must_ok(super::ObjExportTarget::from_path(&selected_path));

        assert_eq!(target.export_root, root.path().join("chunk-selection"));
        assert_eq!(
            target.obj_path,
            root.path()
                .join("chunk-selection")
                .join("chunk-selection.obj")
        );
        assert_eq!(
            target.material_library_path,
            root.path()
                .join("chunk-selection")
                .join("chunk-selection.mtl")
        );
        assert_eq!(target.material_library_name, "chunk-selection.mtl");
    }

    #[test]
    fn alpha_texture_path_should_append_alpha_before_extension() {
        assert_eq!(
            alpha_texture_path("textures/blocks/web.png"),
            "textures/blocks/web_alpha.png"
        );
        assert_eq!(
            alpha_texture_path("textures/blocks/web_alpha.png"),
            "textures/blocks/web_alpha.png"
        );
        assert_eq!(
            alpha_texture_path("textures/blocks/custom"),
            "textures/blocks/custom_alpha"
        );
    }

    #[test]
    fn obj_faces_string_should_write_material_vertices_uvs_and_indices() {
        let text = faces_string(
            [
                ObjFace {
                    material: Cow::Borrowed("minecraft_test_side"),
                    positions: [
                        [0.0, 0.0, 0.0],
                        [1.0, 0.0, 0.0],
                        [1.0, 1.0, 0.0],
                        [0.0, 1.0, 0.0],
                    ],
                    uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                },
                ObjFace {
                    material: Cow::Borrowed("minecraft_test_side"),
                    positions: [
                        [0.0, 0.0, 1.0],
                        [1.0, 0.0, 1.0],
                        [1.0, 1.0, 1.0],
                        [0.0, 1.0, 1.0],
                    ],
                    uv: [[-1.0, 0.0], [0.5, 0.0], [0.5, 0.5], [0.0, 0.5]],
                },
            ],
            5,
        );

        assert_eq!(text.matches("usemtl minecraft_test_side").count(), 1);
        assert!(text.contains("v 1.000000 1.000000 1.000000"));
        assert!(text.contains("vt 0.000000 0.000000"));
        assert!(text.contains("f 5/5 6/6 7/7 8/8"));
        assert!(text.contains("f 9/9 10/10 11/11 12/12"));
    }

    #[test]
    fn obj_mesh_faces_string_should_convert_triangle_faces_to_obj_quads() {
        let text = mesh_faces_string(
            [ObjMeshFace {
                material: Cow::Borrowed("minecraft_test_side"),
                color: [1.0, 1.0, 1.0, 1.0],
                triangle_positions: [
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [1.0, 1.0, 0.0],
                    [0.0, 0.0, 0.0],
                    [1.0, 1.0, 0.0],
                    [0.0, 1.0, 0.0],
                ],
                uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            }],
            13,
        );

        assert!(text.contains("usemtl minecraft_test_side\n"));
        assert!(text.contains("v 0.000000 1.000000 0.000000\n"));
        assert!(text.contains("f 13/13 14/14 15/15 16/16\n"));
    }

    #[test]
    fn obj_mesh_face_materials_should_sample_normal_from_triangle_vertices() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{"texture_data":{"test_top":{"textures":"textures/blocks/test_top"}}}"#,
        );
        pack.write_bytes("textures/blocks/test_top.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let materials = mesh_face_materials(
            [ObjMeshFace {
                material: Cow::Borrowed("minecraft_test_up"),
                color: [0.2, 0.3, 0.4, 1.0],
                triangle_positions: [
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [1.0, 0.0, -1.0],
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, -1.0],
                    [1.0, 0.0, 0.0],
                ],
                uv: [[0.0, 0.0]; 4],
            }],
            &resolver,
        );

        let material = materials
            .get("minecraft_test_up")
            .unwrap_or_else(|| panic!("missing sampled mesh material"));
        assert_eq!(
            material.material.relative_texture_path.as_deref(),
            Some("textures/blocks/test_top.png")
        );
    }

    #[test]
    fn obj_export_from_mesh_face_groups_should_assemble_document_materials_and_progress() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{"texture_data":{"test_top":{"textures":"textures/blocks/test_top"}}}"#,
        );
        pack.write_bytes("textures/blocks/test_top.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let face = ObjMeshFace {
            material: Cow::Borrowed("minecraft_test_up"),
            color: [0.2, 0.3, 0.4, 1.0],
            triangle_positions: [
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 0.0, -1.0],
                [0.0, 0.0, 0.0],
                [1.0, 0.0, -1.0],
                [1.0, 0.0, 0.0],
            ],
            uv: [[0.0, 0.0]; 4],
        };
        let mut progress = Vec::new();

        let export = export_face_groups(
            &ObjDocumentHeader {
                comment: "test export",
                material_library_name: "selection.mtl",
                object_name: "selection",
            },
            [vec![face]],
            &resolver,
            |done, total| progress.push((done, total)),
        );

        assert!(
            export
                .obj_text
                .starts_with("# test export\nmtllib selection.mtl\n")
        );
        assert!(export.obj_text.contains("usemtl minecraft_test_up\n"));
        assert!(
            export
                .material_library_text
                .contains("map_Kd textures/blocks/test_top.png")
        );
        assert_eq!(export.texture_copies.len(), 1);
        assert_eq!(progress, [(0, 1), (1, 1)]);
    }

    #[test]
    fn obj_export_from_mesh_face_groups_should_cull_internal_opaque_faces_before_materials() {
        let pack = TestPack::new();
        pack.write(
            "textures/terrain_texture.json",
            r#"{
                "texture_data": {
                    "stone": {"textures":"textures/blocks/stone"},
                    "dirt": {"textures":"textures/blocks/dirt"},
                    "gold_block": {"textures":"textures/blocks/gold_block"}
                }
            }"#,
        );
        pack.write_bytes("textures/blocks/stone.png", b"png");
        pack.write_bytes("textures/blocks/dirt.png", b"png");
        pack.write_bytes("textures/blocks/gold_block.png", b"png");

        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");
        let export = export_face_groups(
            &ObjDocumentHeader {
                comment: "test export",
                material_library_name: "selection.mtl",
                object_name: "selection",
            },
            [
                vec![
                    mesh_face(
                        "minecraft_stone_side",
                        [
                            [1.0, 0.0, 0.0],
                            [1.0, 1.0, 0.0],
                            [1.0, 1.0, 1.0],
                            [1.0, 0.0, 1.0],
                        ],
                    ),
                    mesh_face(
                        "minecraft_gold_block_side",
                        [
                            [0.0, 0.0, 2.0],
                            [1.0, 0.0, 2.0],
                            [1.0, 1.0, 2.0],
                            [0.0, 1.0, 2.0],
                        ],
                    ),
                ],
                vec![mesh_face(
                    "minecraft_dirt_side",
                    [
                        [1.0, 0.0, 0.0],
                        [1.0, 0.0, 1.0],
                        [1.0, 1.0, 1.0],
                        [1.0, 1.0, 0.0],
                    ],
                )],
            ],
            &resolver,
            |_, _| {},
        );

        assert_eq!(export.obj_text.matches("\nf ").count(), 1);
        assert_eq!(export.material_count, 1);
        assert_eq!(export.texture_copies.len(), 1);
        assert!(
            export
                .obj_text
                .contains("usemtl minecraft_gold_block_side\n")
        );
        assert!(!export.material_library_text.contains("stone.png"));
        assert!(!export.material_library_text.contains("dirt.png"));
    }

    #[test]
    fn obj_export_from_mesh_face_groups_should_keep_transparent_overlapping_faces() {
        let pack = TestPack::new();
        let resolver = ObjTextureResolver::with_pack_roots([pack.path()], "textures");

        let export = export_face_groups(
            &ObjDocumentHeader {
                comment: "test export",
                material_library_name: "selection.mtl",
                object_name: "selection",
            },
            [
                vec![mesh_face(
                    "minecraft_glass_side",
                    [
                        [1.0, 0.0, 0.0],
                        [1.0, 1.0, 0.0],
                        [1.0, 1.0, 1.0],
                        [1.0, 0.0, 1.0],
                    ],
                )],
                vec![mesh_face(
                    "minecraft_stone_side",
                    [
                        [1.0, 0.0, 0.0],
                        [1.0, 0.0, 1.0],
                        [1.0, 1.0, 1.0],
                        [1.0, 1.0, 0.0],
                    ],
                )],
            ],
            &resolver,
            |_, _| {},
        );

        assert_eq!(export.obj_text.matches("\nf ").count(), 2);
        assert_eq!(export.material_count, 2);
        assert!(export.obj_text.contains("usemtl minecraft_glass_side\n"));
        assert!(export.obj_text.contains("usemtl minecraft_stone_side\n"));
    }

    #[test]
    fn obj_export_from_face_sources_should_build_faces_and_resolve_package_textures() {
        let package = TestPack::new();
        package.write_bytes("data/resource_packs/vanilla/textures/.keep", b"");
        package.write(
            "data/resource_packs/vanilla_1.21.0/textures/terrain_texture.json",
            r#"{"texture_data":{"test_top":{"textures":"textures/blocks/test_top"}}}"#,
        );
        package.write_bytes(
            "data/resource_packs/vanilla_1.21.0/textures/blocks/test_top.png",
            b"png",
        );
        let source = TestFaceSource {
            material: "minecraft_test_up",
        };
        let mut progress = Vec::new();

        let resolver = ObjTextureResolver::with_package_roots([package.path()], "textures");
        let export = export_face_sources(
            &ObjDocumentHeader {
                comment: "face source export",
                material_library_name: "selection.mtl",
                object_name: "selection",
            },
            [&source],
            &resolver,
            |done, total| progress.push((done, total)),
        );

        assert!(export.obj_text.contains("usemtl minecraft_test_up\n"));
        assert!(
            export
                .material_library_text
                .contains("map_Kd textures/blocks/test_top.png")
        );
        assert_eq!(export.texture_copies.len(), 1);
        assert_eq!(progress, [(0, 1), (1, 1)]);
    }

    #[test]
    fn obj_export_keeps_valid_faces_without_explicit_uvs() {
        let faces = mesh_faces_from_source(&TestNoUvFaceSource);
        assert_eq!(faces.len(), 1, "missing UVs must never delete geometry");
        assert_eq!(
            faces[0].uv,
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
        );
    }

    #[test]
    fn obj_mesh_faces_from_source_should_skip_incomplete_faces() {
        let source = TestSparseFaceSource;

        let faces = mesh_faces_from_source(&source);

        assert_eq!(faces.len(), 1);
        assert_eq!(faces[0].material, Cow::Borrowed("minecraft_test_up"));
    }

    #[test]
    fn obj_default_face_uvs_should_scale_with_face_edges() {
        let uv = default_face_uvs_from_corners(&[
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 3.0, 0.0],
            [0.0, 3.0, 0.0],
        ]);

        assert_eq!(uv, [[0.0, 0.0], [2.0, 0.0], [2.0, 3.0], [0.0, 3.0]]);
    }

    #[test]
    fn obj_face_normal_from_triangle_should_return_dominant_axis() {
        assert_eq!(
            face_normal_from_triangle([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]),
            Some([0, 0, 1])
        );
        assert_eq!(
            face_normal_from_triangle([0.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, -1.0]),
            Some([1, 0, 0])
        );
    }

    #[test]
    fn obj_document_string_should_write_header_and_parts() {
        let text = document_string(
            &ObjDocumentHeader {
                comment: "bedrock-block-model OBJ export",
                material_library_name: "selection.mtl",
                object_name: "bedrock_block_model_selection",
            },
            ["usemtl minecraft_test_side\n", "f 1/1 2/2 3/3 4/4\n"],
        );

        assert!(text.starts_with("# bedrock-block-model OBJ export\n"));
        assert!(text.contains("mtllib selection.mtl\n"));
        assert!(text.contains("o bedrock_block_model_selection\n"));
        assert!(text.ends_with("f 1/1 2/2 3/3 4/4\n"));
    }

    #[test]
    fn face_texture_slot_suffix_should_match_obj_export_convention() {
        assert_eq!(face_texture_slot_suffix([0, 1, 0]), "up");
        assert_eq!(face_texture_slot_suffix([0, -1, 0]), "down");
        assert_eq!(face_texture_slot_suffix([1, 0, 0]), "side");
    }

    #[test]
    fn material_name_helpers_should_sanitize_slots_and_append_face_suffixes() {
        assert_eq!(
            material_name("minecraft:grass block"),
            "minecraft_grass_block"
        );
        assert_eq!(material_name(" ! "), "minecraft_unknown");
        assert_eq!(
            face_material_name("minecraft_test", [0, 1, 0]),
            "minecraft_test_up"
        );
        assert_eq!(
            slot_material_name("minecraft_chest", "front latch"),
            "minecraft_chest__mat_front_latch"
        );
        assert_eq!(material_slot_component("*"), "default");
        assert_eq!(material_slot_component(" ! "), "default");
    }

    #[test]
    fn material_library_from_export_materials_should_wrap_named_materials() {
        let mut materials = BTreeMap::new();
        materials.insert(
            "minecraft_stone_side",
            ObjExportMaterial::from_preview_color(
                "minecraft_stone_side",
                [0.25, 0.5, 0.75, 0.4],
                Some(crate::ResourceFile::file(PathBuf::from("stone.png"))),
                Some("textures/blocks/stone.png".to_owned()),
            ),
        );

        let material_library = export_material_library(&materials);

        assert!(material_library.contains("newmtl minecraft_stone_side"));
        assert!(material_library.contains("map_Kd textures/blocks/stone.png"));
    }

    #[test]
    fn export_from_parts_should_build_obj_mtl_texture_copies_and_counts() {
        let mut materials = BTreeMap::new();
        materials.insert(
            "minecraft_web_side",
            ObjExportMaterial::from_preview_color(
                "minecraft_web_side",
                [1.0, 1.0, 1.0, 1.0],
                Some(crate::ResourceFile::file(PathBuf::from(
                    "textures/blocks/web.png",
                ))),
                Some("textures/blocks/web.png".to_owned()),
            ),
        );

        let export = super::export_parts(
            &ObjDocumentHeader {
                comment: "bedrock-block-model OBJ export",
                material_library_name: "selection.mtl",
                object_name: "bedrock_block_model_selection",
            },
            &materials,
            ["usemtl minecraft_web_side\n"],
        );

        assert!(export.obj_text.contains("mtllib selection.mtl"));
        assert!(
            export
                .material_library_text
                .contains("newmtl minecraft_web_side")
        );
        assert_eq!(export.material_count, 1);
        assert_eq!(export.textured_material_count, 1);
        assert_eq!(export.texture_copies.len(), 2);
    }

    #[test]
    fn texture_copies_should_include_diffuse_and_alpha_mask_targets() {
        let material = ObjExportMaterial::from_preview_color(
            "minecraft_web_side",
            [1.0, 1.0, 1.0, 1.0],
            Some(crate::ResourceFile::file(PathBuf::from(
                "textures/blocks/web.tga",
            ))),
            Some("textures/blocks/web.png".to_owned()),
        );

        let copies = texture_copies([&material]);

        assert_eq!(copies.len(), 2);
        assert!(
            copies
                .iter()
                .any(|copy| copy.relative_path == "textures/blocks/web.png"
                    && !copy.alpha_mask
                    && copy.png_conversion_required())
        );
        assert!(
            copies
                .iter()
                .any(|copy| copy.relative_path == "textures/blocks/web_alpha.png"
                    && copy.alpha_mask
                    && copy.png_conversion_required())
        );
    }

    #[test]
    fn write_obj_texture_copy_should_write_alpha_mask_png_from_source_alpha() {
        let pack = TestPack::new();
        let source_path = pack.path().join("web.png");
        let target_path = pack.path().join("web_alpha.png");
        let mut image = image::RgbaImage::new(2, 1);
        image.put_pixel(0, 0, image::Rgba([10, 20, 30, 0]));
        image.put_pixel(1, 0, image::Rgba([200, 210, 220, 255]));
        must_ok(image.save(&source_path));
        let texture_copy = ObjTextureCopy {
            source_path: crate::ResourceFile::file(source_path),
            relative_path: "textures/blocks/web_alpha.png".to_owned(),
            tint: None,
            alpha_mask: true,
        };

        must_ok(write_texture_copy(&texture_copy, &target_path));

        let mask = must_ok(image::open(&target_path)).to_rgb8();
        assert_eq!(mask.get_pixel(0, 0), &image::Rgb([0, 0, 0]));
        assert_eq!(
            mask.get_pixel(mask.width() - 1, 0),
            &image::Rgb([255, 255, 255])
        );
    }

    #[test]
    fn write_obj_texture_copy_should_apply_biome_tint_to_png() {
        let pack = TestPack::new();
        let source_path = pack.path().join("grass.png");
        let target_path = pack.path().join("grass_tinted.png");
        let mut image = image::RgbaImage::new(1, 1);
        image.put_pixel(0, 0, image::Rgba([100, 150, 200, 255]));
        must_ok(image.save(&source_path));
        let texture_copy = ObjTextureCopy {
            source_path: crate::ResourceFile::file(source_path),
            relative_path: "textures/blocks/grass.png".to_owned(),
            tint: Some([0.5, 1.0, 0.25]),
            alpha_mask: false,
        };

        must_ok(write_texture_copy(&texture_copy, &target_path));

        let tinted = must_ok(image::open(&target_path)).to_rgba8();
        assert_eq!(tinted.get_pixel(0, 0), &image::Rgba([50, 150, 50, 255]));
    }

    #[test]
    fn write_obj_export_files_should_write_document_materials_and_textures() {
        let pack = TestPack::new();
        let source_path = pack.path().join("pack/textures/blocks/grass.png");
        let mut image = image::RgbaImage::new(1, 1);
        image.put_pixel(0, 0, image::Rgba([100, 150, 200, 255]));
        must_ok(fs::create_dir_all(
            source_path
                .parent()
                .unwrap_or_else(|| panic!("source texture should have parent")),
        ));
        must_ok(image.save(&source_path));
        let export = super::ObjExport {
            obj_text: "# obj\n".to_owned(),
            material_library_text: "# mtl\n".to_owned(),
            texture_copies: vec![ObjTextureCopy {
                source_path: crate::ResourceFile::file(source_path),
                relative_path: "textures/blocks/grass.png".to_owned(),
                tint: Some([0.5, 1.0, 0.25]),
                alpha_mask: false,
            }],
            material_count: 1,
            textured_material_count: 1,
        };
        let export_root = pack.path().join("export");
        let obj_path = export_root.join("selection.obj");
        let material_path = export_root.join("selection.mtl");

        let summary = must_ok(super::write_export_files(
            &export,
            &obj_path,
            &material_path,
            &export_root,
        ));

        assert_eq!(summary.texture_copy_count, 1);
        assert_eq!(must_ok(fs::read_to_string(&obj_path)), "# obj\n");
        assert_eq!(must_ok(fs::read_to_string(&material_path)), "# mtl\n");
        let copied = must_ok(image::open(export_root.join("textures/blocks/grass.png"))).to_rgba8();
        assert_eq!(copied.get_pixel(0, 0), &image::Rgba([50, 150, 50, 255]));
    }

    #[test]
    fn write_obj_export_files_should_reject_texture_paths_outside_export_root() {
        let pack = TestPack::new();
        let source_path = pack.path().join("stone.png");
        must_ok(fs::write(&source_path, b"not used"));
        let export = super::ObjExport {
            obj_text: "# obj\n".to_owned(),
            material_library_text: "# mtl\n".to_owned(),
            texture_copies: vec![ObjTextureCopy {
                source_path: crate::ResourceFile::file(source_path),
                relative_path: "../outside.png".to_owned(),
                tint: None,
                alpha_mask: false,
            }],
            material_count: 1,
            textured_material_count: 1,
        };
        let export_root = pack.path().join("export");
        let obj_path = export_root.join("selection.obj");
        let material_path = export_root.join("selection.mtl");

        let error = super::write_export_files(&export, &obj_path, &material_path, &export_root)
            .unwrap_err();

        assert!(error.to_string().contains("inside export root"));
    }

    struct TestPack {
        directory: TempDir,
    }

    impl TestPack {
        fn new() -> Self {
            Self {
                directory: must_ok(TempDir::new()),
            }
        }

        fn path(&self) -> PathBuf {
            self.directory.path().to_path_buf()
        }

        fn write(&self, relative_path: &str, content: &str) {
            self.write_bytes(relative_path, content.as_bytes());
        }

        fn write_bytes(&self, relative_path: &str, content: &[u8]) {
            let path = self.directory.path().join(relative_path);
            if let Some(parent) = path.parent() {
                must_ok(fs::create_dir_all(parent));
            }
            must_ok(fs::write(path, content));
        }
    }

    fn must_ok<T, E: std::fmt::Debug>(result: std::result::Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("unexpected error: {error:?}"),
        }
    }

    fn resolved_relative_path(
        resolver: &ObjTextureResolver,
        material: &str,
        normal: [i32; 3],
    ) -> Option<String> {
        resolver
            .texture_for(material, normal)
            .map(|texture| texture.relative_path)
    }

    fn mesh_face(material: &'static str, positions: [[f32; 3]; 4]) -> ObjMeshFace<'static> {
        ObjMeshFace {
            material: Cow::Borrowed(material),
            color: [1.0, 1.0, 1.0, 1.0],
            triangle_positions: [
                positions[0],
                positions[1],
                positions[2],
                positions[0],
                positions[2],
                positions[3],
            ],
            uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        }
    }

    struct TestFaceSource {
        material: &'static str,
    }

    impl ObjMeshFaceSource for TestFaceSource {
        fn face_count(&self) -> usize {
            1
        }

        fn face_material(&self, face_index: usize) -> Option<&str> {
            (face_index == 0).then_some(self.material)
        }

        fn face_color(&self, face_index: usize) -> Option<[f32; 4]> {
            (face_index == 0).then_some([1.0, 1.0, 1.0, 1.0])
        }

        fn face_triangle_positions(&self, face_index: usize) -> Option<[[f32; 3]; 6]> {
            (face_index == 0).then_some([
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 0.0, -1.0],
                [0.0, 0.0, 0.0],
                [1.0, 0.0, -1.0],
                [1.0, 0.0, 0.0],
            ])
        }

        fn face_uv(&self, face_index: usize) -> Option<[[f32; 2]; 4]> {
            (face_index == 0).then_some([[0.0, 0.0]; 4])
        }
    }

    struct TestNoUvFaceSource;

    impl ObjMeshFaceSource for TestNoUvFaceSource {
        fn face_count(&self) -> usize {
            1
        }

        fn face_material(&self, face_index: usize) -> Option<&str> {
            (face_index == 0).then_some("minecraft_test_up")
        }

        fn face_color(&self, face_index: usize) -> Option<[f32; 4]> {
            (face_index == 0).then_some([1.0, 1.0, 1.0, 1.0])
        }

        fn face_triangle_positions(&self, face_index: usize) -> Option<[[f32; 3]; 6]> {
            (face_index == 0).then_some([
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ])
        }

        fn face_uv(&self, _: usize) -> Option<[[f32; 2]; 4]> {
            None
        }
    }

    struct TestSparseFaceSource;

    impl ObjMeshFaceSource for TestSparseFaceSource {
        fn face_count(&self) -> usize {
            2
        }

        fn face_material(&self, face_index: usize) -> Option<&str> {
            match face_index {
                0 => Some("minecraft_test_up"),
                1 => None,
                _ => None,
            }
        }

        fn face_color(&self, face_index: usize) -> Option<[f32; 4]> {
            (face_index == 0).then_some([1.0, 1.0, 1.0, 1.0])
        }

        fn face_triangle_positions(&self, face_index: usize) -> Option<[[f32; 3]; 6]> {
            TestFaceSource {
                material: "minecraft_test_up",
            }
            .face_triangle_positions(face_index)
        }

        fn face_uv(&self, face_index: usize) -> Option<[[f32; 2]; 4]> {
            (face_index == 0).then_some([[0.0, 0.0]; 4])
        }
    }

    #[test]
    fn texture_tint_should_fallback_to_standard_minecraft_biome_colors() {
        let grass_tint =
            super::material_texture_tint("minecraft_grass_block_up", [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(grass_tint, Some([0.48, 0.74, 0.32]));

        let water_tint =
            super::material_texture_tint("minecraft_flowing_water_up", [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(water_tint, Some([0.267, 0.686, 0.961]));
    }

    #[test]
    fn decode_texture_image_should_retry_colormap_tga_with_unreachable_palette_alpha() {
        // The vanilla water normal maps ship a 24-bit palette plus an 8-alpha-bit
        // descriptor; a 24-bit palette entry cannot carry alpha, and the TGA
        // decoder rejects the combination outright.
        let mut bytes = Vec::from([
            0, 1, 1, // id length, color-map type, color-mapped image
            0, 0, 4, 0, 24, // map origin 0, map length 4, 24-bit entries
            0, 0, 0, 0, // x/y origin
            2, 0, 2, 0, // 2x2
            8, 0x08, // 8-bit indices, 8 alpha bits in the descriptor
        ]);
        // 24-bit palette entries in BGR order.
        bytes.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30]);
        // Bottom-up rows: the first byte is the bottom-left pixel.
        bytes.extend_from_slice(&[2, 3, 0, 1]);

        assert!(image::load_from_memory_with_format(&bytes, image::ImageFormat::Tga).is_err());
        let decoded = super::decode_texture_image(&bytes, true).unwrap();
        let pixels = decoded.to_rgba8();
        assert_eq!(pixels.dimensions(), (2, 2));
        assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(pixels.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(pixels.get_pixel(0, 1).0, [255, 0, 0, 255]);
        assert_eq!(pixels.get_pixel(1, 1).0, [30, 20, 10, 255]);
    }

    #[test]
    fn decode_texture_image_should_decode_colormap_tga_without_alpha_claim_directly() {
        let mut bytes = Vec::from([
            0, 1, 1, // id length, color-map type, color-mapped image
            0, 0, 2, 0, 24, // map origin 0, map length 2, 24-bit entries
            0, 0, 0, 0, // x/y origin
            1, 0, 1, 0, // 1x1
            8, 0x20, // 8-bit indices, top-down origin, no alpha bits
        ]);
        bytes.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
        bytes.push(1);

        assert!(
            super::tga_without_unreachable_palette_alpha(&bytes).is_none(),
            "no palette alpha bits to clear"
        );
        let decoded = super::decode_texture_image(&bytes, true).unwrap();
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0, [0, 255, 0, 255]);
    }

    #[test]
    fn decode_texture_image_should_pass_non_tga_bytes_to_format_detection() {
        let mut png_bytes = Vec::new();
        image::DynamicImage::new_rgb8(1, 1)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let decoded = super::decode_texture_image(&png_bytes, false).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1, 1));
        assert!(super::decode_texture_image(&[], true).is_err());
    }
}
