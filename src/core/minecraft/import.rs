// src/core/minecraft/import.rs

use anyhow::{Context, Result};
use gpui::image::ImageFormat;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::core::minecraft::paths::{GamePathOptions, resolve_target_parent};

pub(crate) mod compatibility;
pub(crate) mod download;
mod entries;
use compatibility::WorldVersions;

// [修改] 预览信息结构体，现在包含完整的 manifest
#[derive(Debug, Serialize, Clone)]
pub enum PreviewImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
    Bmp,
}

/// Encoded package icon retained by import previews and their UI image sources.
/// Clones share the original payload; serialization preserves the byte-array representation.
#[derive(Debug, Serialize, Clone)]
pub struct PreviewIconData {
    /// Container format used by the existing preview decoder.
    pub format: PreviewImageFormat,
    /// Immutable shared encoded bytes. The original vector allocation and spare
    /// capacity remain alive until the last preview or image source releases it.
    pub bytes: Arc<Vec<u8>>,
}

fn image_format_from_mime(mime: &str) -> PreviewImageFormat {
    match mime {
        "image/jpeg" => PreviewImageFormat::Jpeg,
        "image/webp" => PreviewImageFormat::Webp,
        "image/gif" => PreviewImageFormat::Gif,
        "image/bmp" => PreviewImageFormat::Bmp,
        _ => PreviewImageFormat::Png,
    }
}

fn normalize_preview_icon(bytes: Vec<u8>) -> Result<(PreviewIconData, u32, u32)> {
    let decoded =
        gpui::image::load_from_memory(&bytes).context("failed to decode preview icon bytes")?;
    let width = decoded.width();
    let height = decoded.height();

    let mut encoded = Cursor::new(Vec::new());
    decoded
        .write_to(&mut encoded, ImageFormat::Png)
        .context("failed to normalize preview icon into png")?;

    Ok((
        PreviewIconData {
            format: PreviewImageFormat::Png,
            bytes: Arc::new(encoded.into_inner()),
        },
        width,
        height,
    ))
}

#[derive(Debug, Serialize, Clone)]
pub struct PackagePreview {
    pub name: String,
    pub description: String,
    pub icon: Option<PreviewIconData>,
    pub kind: String, // "World", "Resource Pack", etc.
    pub version: Option<String>,
    pub size: u64,
    pub manifest: Option<PartialManifest>,      // [新增]
    pub sub_packs: Option<Vec<PackagePreview>>, // [新增] 子包信息
    pub world_pack_references: Option<Vec<WorldPackReference>>,
    #[serde(skip)]
    pub(crate) world_versions: WorldVersions,
    pub valid: bool,                    // [新增] 规范校验
    pub invalid_reason: Option<String>, // [新增]
}

#[derive(Debug, Serialize, Clone)]
pub struct WorldPackReference {
    pub pack_type: String,
    pub order: usize,
    pub uuid: String,
    pub version: Option<String>,
    pub subpack: Option<String>,
}

// [新增] 导入检查结果
#[derive(Debug, Serialize)]
pub struct ImportCheckResult {
    pub has_conflict: bool,
    pub conflict_type: Option<String>, // "uuid_match"
    pub target_name: String,
    pub message: String,
    pub existing_pack_info: Option<PackagePreview>,
    pub incoming_pack_info: Option<PackagePreview>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related_conflicts: Vec<ImportCheckResult>,
}

#[derive(Debug, PartialEq, Eq, Clone, Hash)]
pub enum ImportTargetType {
    World,         // minecraftWorlds
    WorldTemplate, // world_templates
    ResourcePack,  // resource_packs
    BehaviorPack,  // behavior_packs
    SkinPack,      // skin_packs
    CapePack,      // capes
    Compound,      // 包含多个包的复合文件 (.mcaddon)
    Unknown,
}

impl ImportTargetType {
    pub fn directory_name(&self) -> &'static str {
        match self {
            ImportTargetType::World => "minecraftWorlds",
            ImportTargetType::WorldTemplate => "world_templates",
            ImportTargetType::ResourcePack => "resource_packs",
            ImportTargetType::BehaviorPack => "behavior_packs",
            ImportTargetType::SkinPack => "skin_packs",
            ImportTargetType::CapePack => "capes",
            _ => "unknown_imported",
        }
    }
    // 返回供界面本地化显示的标签键。
    pub fn label_key(&self) -> &'static str {
        match self {
            ImportTargetType::World => "Import.minecraftWorlds",
            ImportTargetType::WorldTemplate => "Import.worldTemplates",
            ImportTargetType::ResourcePack => "Import.resourcePacks",
            ImportTargetType::BehaviorPack => "Import.behaviorPacks",
            ImportTargetType::SkinPack => "Import.skinPacks",
            ImportTargetType::CapePack => "Import.capePacks",
            ImportTargetType::Compound => "Import.addon",
            _ => "Import.unknown",
        }
    }
}

fn is_shared_pack_type(target_type: &ImportTargetType) -> bool {
    matches!(
        target_type,
        ImportTargetType::ResourcePack
            | ImportTargetType::BehaviorPack
            | ImportTargetType::SkinPack
    )
}

fn primary_world_root(scan: &ArchiveScanResult) -> Option<&str> {
    if scan.level_roots.iter().any(|root| root.is_empty()) {
        return Some("");
    }

    if scan.level_roots.len() == 1 {
        return scan.level_roots.first().map(String::as_str);
    }

    None
}

fn is_world_archive(scan: &ArchiveScanResult) -> bool {
    primary_world_root(scan).is_some() && scan.packs.is_empty() && !scan.has_nested_archive
}

fn resolve_world_archive_primary(scan: &ArchiveScanResult) -> Option<String> {
    let world_root = primary_world_root(scan)?;
    if scan.has_nested_archive {
        return None;
    }

    let normalized_world_root = normalize_root_key(world_root);
    for pack in &scan.packs {
        let root = normalize_root_key(&pack.root);
        let is_allowed = if normalized_world_root.is_empty() {
            root.starts_with("resource_packs/")
                || root.starts_with("behavior_packs/")
                || root.starts_with("skin_packs/")
        } else {
            root.starts_with(&format!("{normalized_world_root}resource_packs/"))
                || root.starts_with(&format!("{normalized_world_root}behavior_packs/"))
                || root.starts_with(&format!("{normalized_world_root}skin_packs/"))
        };
        if !is_allowed {
            return None;
        }
    }

    Some(normalized_world_root)
}

#[derive(Debug, Clone)]
pub struct ArchiveScanResult {
    pub is_world: bool,
    pub is_compound: bool,
    pub has_nested_archive: bool,
    pub level_roots: Vec<String>,
    pub packs: Vec<PackEntry>,
}

#[derive(Debug, Clone)]
pub struct PackEntry {
    pub root: String, // "" / "RP/" / "BP/"
    pub manifest_path: String,
    pub manifest: PartialManifest,
    pub pack_type: ImportTargetType,
}

// --- Manifest 结构定义 ---
#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(untagged)]
pub enum ManifestFormatVersion {
    Number(u64),
    String(String),
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(untagged)]
pub enum ManifestVersion {
    Numbers(Vec<u32>),
    String(String),
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ManifestHeader {
    pub name: Option<String>,
    pub uuid: Option<String>,
    pub description: Option<String>,
    pub version: Option<ManifestVersion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_engine_version: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_game_version: Option<serde_json::Value>,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ManifestModule {
    #[serde(rename = "type")]
    pub module_type: String,
    pub version: Option<ManifestVersion>, // [新增]
    pub uuid: Option<String>,             // [新增]
    pub description: Option<String>,      // [新增]
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct PartialManifest {
    pub format_version: Option<ManifestFormatVersion>,
    pub header: Option<ManifestHeader>,
    pub modules: Option<Vec<ManifestModule>>,
}

fn version_to_string(version: &ManifestVersion) -> String {
    match version {
        ManifestVersion::Numbers(numbers) => numbers
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("."),
        ManifestVersion::String(version) => version.clone(),
    }
}

fn manifest_version_numbers(version: &ManifestVersion) -> Option<[u32; 3]> {
    match version {
        ManifestVersion::Numbers(parts) => parts.as_slice().try_into().ok(),
        ManifestVersion::String(version) => {
            let mut parts = version.trim().split('.');
            let result = [
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            ];
            parts.next().is_none().then_some(result)
        }
    }
}

fn select_compound_packs<T>(
    packages: impl IntoIterator<Item = T>,
    manifest_of: impl Fn(&T) -> Option<&PartialManifest>,
) -> Vec<T> {
    let mut chosen = Vec::<T>::new();
    let mut by_identity: HashMap<(ImportTargetType, String), usize> = HashMap::new();
    for package in packages {
        let Some(manifest) = manifest_of(&package) else {
            chosen.push(package); // Worlds have no pack UUID and must not be collapsed.
            continue;
        };
        let Some(uuid) = manifest.header.as_ref().and_then(|header| header.uuid.as_ref()) else {
            chosen.push(package); // Preserve validation of malformed manifests.
            continue;
        };
        let key = (detect_type_from_manifest(manifest), uuid.to_ascii_lowercase());
        if let Some(&index) = by_identity.get(&key) {
            let version_of = |manifest: &PartialManifest| {
                manifest.header.as_ref()?.version.as_ref().and_then(manifest_version_numbers)
            };
            // Equal or uncomparable versions keep the first candidate; traversal
            // presents outer packs before embedded copies.
            if let Some((incoming, previous)) = version_of(manifest)
                .zip(manifest_of(&chosen[index]).and_then(version_of))
                && incoming > previous
            {
                chosen[index] = package;
            }
        } else {
            by_identity.insert(key, chosen.len());
            chosen.push(package);
        }
    }
    chosen
}

fn world_pack_type_label_key(file_name: &str) -> &'static str {
    if file_name.eq_ignore_ascii_case("world_behavior_packs.json") {
        ImportTargetType::BehaviorPack.label_key()
    } else {
        ImportTargetType::ResourcePack.label_key()
    }
}

fn parse_world_pack_reference_version(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Array(values) => {
            let parts = values
                .iter()
                .filter_map(|item| match item {
                    serde_json::Value::Number(number) => Some(number.to_string()),
                    serde_json::Value::String(text) => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join("."))
        }
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn parse_world_pack_references(
    content: &str,
    file_name: &str,
) -> Vec<WorldPackReference> {
    let cleaned = strip_json_comments(content.trim_start_matches('\u{feff}'));
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };

    items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let object = item.as_object()?;
            let uuid = object
                .get("pack_id")
                .and_then(serde_json::Value::as_str)
                .or_else(|| object.get("uuid").and_then(serde_json::Value::as_str))?
                .to_string();

            Some(WorldPackReference {
                pack_type: world_pack_type_label_key(file_name).to_string(),
                order: index + 1,
                uuid,
                version: object
                    .get("version")
                    .and_then(parse_world_pack_reference_version),
                subpack: object
                    .get("subpack")
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned),
            })
        })
        .collect()
}

fn world_pack_references_from_zip<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
) -> Vec<WorldPackReference> {
    let mut references = Vec::new();
    for file_name in ["world_behavior_packs.json", "world_resource_packs.json"] {
        let path = format!("{root_prefix}{file_name}");
        if let Some(content) = read_zip_text_case_insensitive(archive, &path) {
            references.extend(parse_world_pack_references(&content, file_name));
        }
    }
    references
}

fn world_pack_references_from_dir(dir: &Path) -> Vec<WorldPackReference> {
    let mut references = Vec::new();
    for file_name in ["world_behavior_packs.json", "world_resource_packs.json"] {
        let path = dir.join(file_name);
        if !path.exists() {
            continue;
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        references.extend(parse_world_pack_references(&content, file_name));
    }
    references
}

/// Builds the import preview for a cape pack using the same reader the manager uses.
fn cape_pack_preview(
    path: &Path,
    preferred_lang: Option<&str>,
    size: u64,
) -> Result<PackagePreview> {
    let lang = preferred_lang.unwrap_or("en_US");
    let pack = crate::core::minecraft::capes::read_pack(path, lang).map_err(anyhow::Error::msg)?;
    let icon = pack.icon_path.as_ref().and_then(|icon_path| {
        fs::read(icon_path).ok().map(|bytes| PreviewIconData {
            format: PreviewImageFormat::Png,
            bytes: Arc::new(bytes),
        })
    });
    let description = pack
        .capes
        .iter()
        .map(|cape| cape.name.as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    Ok(PackagePreview {
        name: pack.name,
        description,
        icon,
        kind: ImportTargetType::CapePack.label_key().to_string(),
        version: None,
        size,
        manifest: None,
        sub_packs: None,
        world_pack_references: None,
        world_versions: WorldVersions::default(),
        valid: true,
        invalid_reason: None,
    })
}

// --- [核心功能] 检查包信息 (带 i18n 支持) ---
pub fn inspect_archive(path: &Path, preferred_lang: Option<&str>) -> Result<PackagePreview> {
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut archive = ZipArchive::new(file)?;

    // 1. 基础分析 (确定类型和默认名称)
    let (target_type, default_name, _uuid, scan) = analyze_archive(&mut archive, path)?;

    if target_type == ImportTargetType::CapePack {
        return cape_pack_preview(path, preferred_lang, file_size);
    }

    let mut name = default_name;
    let mut description = "".to_string();
    let mut icon = None;
    let mut version_str = None;
    let mut manifest_data = None;
    let mut sub_packs = Vec::new();
    let mut world_pack_references = Vec::new();
    let mut world_versions = WorldVersions::default();
    let mut valid = true;
    let mut invalid_reason: Option<String> = None;
    let mut effective_type = target_type.clone();
    let mut template_pack: Option<PackEntry> = None;

    if target_type == ImportTargetType::Compound {
        if let Some(p) = resolve_world_template_primary(&scan) {
            effective_type = ImportTargetType::WorldTemplate;
            template_pack = Some(p);
        }
    }

    // 2. 尝试读取详细信息
    if effective_type == ImportTargetType::World {
        // --- 存档处理 ---
        if let Some(world_root) = resolve_world_archive_primary(&scan)
            .or_else(|| primary_world_root(&scan).map(normalize_root_key))
        {
            debug!(
                "Inspect world preview: archive={:?}, root={}, embedded_packs={}",
                path,
                world_root,
                scan.packs.len()
            );
            if let Ok(world_preview) = world_preview_from_zip(&mut archive, &world_root) {
                world_versions = world_preview.world_versions;
                if !world_preview.name.trim().is_empty() {
                    name = world_preview.name;
                }
                if !world_preview.description.trim().is_empty() {
                    description = world_preview.description;
                }
                if world_preview.icon.is_some() {
                    icon = world_preview.icon;
                }
                if let Some(references) = world_preview.world_pack_references {
                    world_pack_references = references;
                }
                debug!(
                    "Inspect world preview resolved: archive={:?}, name={}, icon={}, refs={}",
                    path,
                    name,
                    icon.is_some(),
                    world_pack_references.len()
                );
            }
        }

        if !scan.packs.is_empty() {
            let mut seen = std::collections::HashSet::new();
            for pack in &scan.packs {
                if !seen.insert(pack.manifest_path.clone()) {
                    continue;
                }
                if let Ok(preview) = pack_preview_from_zip(&mut archive, pack, preferred_lang) {
                    sub_packs.push(preview);
                }
            }
        }
    } else if effective_type == ImportTargetType::Compound {
        if !scan.has_nested_archive {
            // No nested archives: only read the source manifests and preview metadata.
            for pack in filter_packs_excluding_template(&scan.packs) {
                if let Ok(preview) = pack_preview_from_zip(&mut archive, &pack, preferred_lang) {
                    sub_packs.push(preview);
                }
            }
            for root in filter_level_roots(&scan.level_roots, &scan.packs) {
                if !root.is_empty() && let Ok(preview) = world_preview_from_zip(&mut archive, &root) {
                    sub_packs.push(preview);
                }
            }
            sub_packs = select_compound_packs(sub_packs, |preview| preview.manifest.as_ref());
        } else {
            // Nested packs must share the same candidate selection as installation;
            // keep the prepared cache so preflight and install don't re-extract.
            let (key, work) = take_or_extract_compound(&mut archive, path)?;
            for dir in &work.pack_dirs {
                let preview = if dir.join("manifest.json").is_file() {
                    pack_preview_from_dir(dir, &ImportTargetType::Unknown, preferred_lang)
                } else {
                    world_preview_from_dir(dir)
                };
                if let Ok(preview) = preview {
                    sub_packs.push(preview);
                }
            }
            return_compound_work(key, work);
        }

        // 复合包图标：优先使用子包中“第一个有图标的”，否则使用第一个子包的图标（可能为空）
        if icon.is_none() {
            if let Some(p) = sub_packs.iter().find(|p| p.icon.is_some()) {
                icon = p.icon.clone();
            } else if let Some(p) = sub_packs.first() {
                icon = p.icon.clone();
            }
        }

        if !sub_packs.is_empty() {
            let primary = sub_packs
                .iter()
                .find(|p| p.kind == ImportTargetType::WorldTemplate.label_key())
                .or_else(|| sub_packs.first());
            if let Some(p) = primary {
                name = p.name.clone();
                description = p.description.clone();
                if icon.is_none() {
                    icon = p.icon.clone();
                }
            }
        }
        if name.is_empty() {
            name = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
        }
        if description.is_empty() {
            description = format!("包含 {} 个子包", sub_packs.len());
        }
        if sub_packs.iter().any(|p| !p.valid) {
            valid = false;
            invalid_reason = Some("存在子包缺少 UUID".to_string());
        }
    } else {
        // --- 资源包/行为包处理 (支持 i18n) ---
        let mut manifest_content = None;
        let mut root_prefix = "".to_string(); // manifest 所在的目录前缀

        // A. 定位 manifest.json
        // 优先使用 scan 中的 WorldTemplate 清单（避免误选内部包）
        if effective_type == ImportTargetType::WorldTemplate {
            if let Some(pack) = template_pack.as_ref().or_else(|| {
                scan.packs
                    .iter()
                    .find(|p| p.pack_type == ImportTargetType::WorldTemplate)
            }) {
                root_prefix = pack.root.clone();
                if let Some(s) = read_zip_text_by_name(&mut archive, &pack.manifest_path) {
                    manifest_content = Some(s);
                } else if let Some(s) =
                    read_zip_text_case_insensitive(&mut archive, &pack.manifest_path)
                {
                    manifest_content = Some(s);
                }
            }
        }

        if manifest_content.is_none() {
            // 先尝试根目录
            if archive.by_name("manifest.json").is_ok() {
                root_prefix = "".to_string();
                if let Some(s) = read_zip_text_by_name(&mut archive, "manifest.json") {
                    manifest_content = Some(s);
                }
            } else {
                // 尝试遍历查找第一层子目录下的 manifest
                for i in 0..archive.len() {
                    // 借用检查修复：直接获取 file，不提前 drop
                    if let Ok(mut file) = archive.by_index(i) {
                        let fname = file.name()?.to_string();
                        if fname.ends_with("/manifest.json") || fname.ends_with("\\manifest.json") {
                            if let Some(parent) = Path::new(&fname).parent() {
                                // 统一转为 Unix 风格路径后缀
                                root_prefix = parent.to_string_lossy().replace('\\', "/") + "/";
                            }
                            let mut buf = Vec::new();
                            if file.read_to_end(&mut buf).is_ok() {
                                manifest_content = decode_text_bytes(buf);
                            }
                            break;
                        }
                    }
                }
            }
        }

        // B. 读取语言文件 (如果找到了 manifest)
        let mut lang_map = HashMap::new();
        if manifest_content.is_some() {
            lang_map = read_lang_map_for_prefix(&mut archive, &root_prefix, preferred_lang);
        }

        // C. 解析 Manifest 并应用翻译
        if let Some(content) = manifest_content {
            let clean = strip_json_comments(content.trim_start_matches('\u{feff}'));
            if let Ok(mut manifest) = serde_json::from_str::<PartialManifest>(&clean) {
                // 应用翻译
                if let Some(header) = manifest.header.as_mut() {
                    if let Some(n) = &header.name {
                        name = lang_map.get(n).cloned().unwrap_or_else(|| n.clone());
                        header.name = Some(name.clone());
                    }
                    if let Some(d) = &header.description {
                        description = lang_map.get(d).cloned().unwrap_or_else(|| d.clone());
                        header.description = Some(description.clone());
                    }
                    if let Some(v) = &header.version {
                        version_str = Some(version_to_string(v));
                    }
                    if header.uuid.is_none() {
                        valid = false;
                        invalid_reason = Some("manifest.header.uuid 缺失".to_string());
                    }
                } else {
                    valid = false;
                    invalid_reason = Some("manifest.header 缺失".to_string());
                }
                manifest_data = Some(manifest);
            }
        }

        // D. 读取图标
        let icon_candidates: Vec<&str> = if effective_type == ImportTargetType::WorldTemplate {
            vec!["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"]
        } else {
            vec!["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"]
        };
        let mut icon_buf = None;

        if effective_type == ImportTargetType::WorldTemplate {
            icon_buf = find_world_icon_under_root(&mut archive, &root_prefix);
            if icon_buf.is_none() {
                if let Some(pack) = template_pack.as_ref().or_else(|| {
                    scan.packs
                        .iter()
                        .find(|p| p.pack_type == ImportTargetType::WorldTemplate)
                }) {
                    icon_buf = find_world_icon_near_manifest(&mut archive, &pack.manifest_path);
                }
            }
        }

        for icon_name in icon_candidates {
            let target_path = format!("{}{}", root_prefix, icon_name);
            let alt_path = target_path.replace('/', "\\");

            // [修复] 同样拆分 if let ... else if let 逻辑
            {
                if let Ok(mut f) = archive.by_name(&target_path) {
                    let mut buf = Vec::new();
                    if f.read_to_end(&mut buf).is_ok() {
                        icon_buf = Some(buf);
                    }
                }
            }

            if icon_buf.is_some() {
                break;
            }

            {
                if let Ok(mut f) = archive.by_name(&alt_path) {
                    let mut buf = Vec::new();
                    if f.read_to_end(&mut buf).is_ok() {
                        icon_buf = Some(buf);
                    }
                }
            }

            if icon_buf.is_some() {
                break;
            }
        }

        if let Some(buf) = icon_buf {
            let mime = if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
                "image/jpeg"
            } else {
                "image/png"
            };
            icon = Some(PreviewIconData {
                format: image_format_from_mime(mime),
                bytes: Arc::new(buf),
            });
        }

        if effective_type == ImportTargetType::WorldTemplate {
            let template_root = normalize_root_key(&root_prefix);
            world_versions = WorldVersions::from_zip(&mut archive, &template_root).1;
            world_pack_references = world_pack_references_from_zip(&mut archive, &template_root);
            let mut seen = std::collections::HashSet::new();
            for pack in &scan.packs {
                if pack.pack_type == ImportTargetType::WorldTemplate {
                    continue;
                }

                let pack_root = normalize_root_key(&pack.root);
                let is_internal_pack = if template_root.is_empty() {
                    pack_root.starts_with("resource_packs/")
                        || pack_root.starts_with("behavior_packs/")
                        || pack_root.starts_with("skin_packs/")
                } else {
                    pack_root.starts_with(&format!("{template_root}resource_packs/"))
                        || pack_root.starts_with(&format!("{template_root}behavior_packs/"))
                        || pack_root.starts_with(&format!("{template_root}skin_packs/"))
                };
                if !is_internal_pack || !seen.insert(pack.manifest_path.clone()) {
                    continue;
                }

                if let Ok(preview) = pack_preview_from_zip(&mut archive, pack, preferred_lang) {
                    sub_packs.push(preview);
                }
            }

            if icon.is_none() {
                icon = sub_packs.iter().find_map(|preview| preview.icon.clone());
            }
            if sub_packs.iter().any(|preview| !preview.valid) {
                valid = false;
                invalid_reason = Some("存在子包缺少 UUID".to_string());
            }

            debug!(
                "Inspect world template preview resolved: archive={:?}, root={}, sub_packs={}, refs={}",
                path,
                root_prefix,
                sub_packs.len(),
                world_pack_references.len()
            );
        }
    }

    Ok(PackagePreview {
        name,
        description,
        icon,
        kind: if effective_type == ImportTargetType::Compound && !sub_packs.is_empty() {
            let primary = sub_packs
                .iter()
                .find(|p| p.kind == ImportTargetType::WorldTemplate.label_key())
                .or_else(|| sub_packs.first());
            primary
                .map(|p| p.kind.clone())
                .unwrap_or_else(|| effective_type.label_key().to_string())
        } else {
            effective_type.label_key().to_string()
        },
        version: version_str,
        size: file_size,
        manifest: manifest_data,
        sub_packs: if sub_packs.is_empty() {
            None
        } else {
            Some(sub_packs)
        },
        world_versions,
        world_pack_references: if world_pack_references.is_empty() {
            None
        } else {
            Some(world_pack_references)
        },
        valid,
        invalid_reason,
    })
}

// [新增] 检查导入冲突
pub fn check_import_file(file_path: &Path, options: &GamePathOptions) -> Result<ImportCheckResult> {
    let file = File::open(file_path)?;
    let mut archive = ZipArchive::new(file)?;
    let (target_type, internal_name, pack_uuid, _scan) = analyze_archive(&mut archive, file_path)?;

    if target_type == ImportTargetType::Compound {
        let (key, work) = take_or_extract_compound(&mut archive, file_path)?;
        let checked = compound_conflicts(&work.pack_dirs, options);
        return_compound_work(key, work);
        let related_conflicts = checked?;
        // Keep the existing summary contract for callers such as CurseForge.
        // Any fallback conflict must remain visible to non-interactive callers.
        let first = related_conflicts.iter().find(|c| c.conflict_type.as_deref() == Some("shared_fallback"))
            .or_else(|| related_conflicts.first());
        return Ok(ImportCheckResult {
            has_conflict: first.is_some(),
            conflict_type: first.and_then(|c| c.conflict_type.clone()),
            target_name: first.map(|c| c.target_name.clone()).unwrap_or(internal_name),
            message: first.map(|c| c.message.clone()).unwrap_or_else(|| "New import".into()),
            existing_pack_info: first.and_then(|c| c.existing_pack_info.clone()),
            incoming_pack_info: None,
            related_conflicts,
        });
    }

    if let ImportTargetType::Unknown = target_type {
        return Ok(ImportCheckResult {
            has_conflict: false,
            conflict_type: None,
            target_name: internal_name,
            message: "Unknown type".into(),
            existing_pack_info: None,
            incoming_pack_info: None,
            related_conflicts: Vec::new(),
        });
    }

    if target_type == ImportTargetType::CapePack {
        let parent_dir = resolve_target_parent(options, "capes", true)
            .ok_or_else(|| anyhow::anyhow!("无法解析披风包目标路径"))?;
        let target_name = file_path
            .file_stem()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("无效的披风包文件名"))?
            .to_string();
        let has_conflict = parent_dir.join(&target_name).exists();
        return Ok(ImportCheckResult {
            has_conflict,
            conflict_type: has_conflict.then(|| "uuid_match".into()),
            target_name,
            message: if has_conflict {
                "Existing cape pack".into()
            } else {
                "New import".into()
            },
            existing_pack_info: None,
            incoming_pack_info: None,
            related_conflicts: Vec::new(),
        });
    }

    check_import_target(target_type, internal_name, pack_uuid, options)
}

fn check_import_target(
    target_type: ImportTargetType,
    internal_name: String,
    pack_uuid: Option<String>,
    options: &GamePathOptions,
) -> Result<ImportCheckResult> {
    if !matches!(target_type, ImportTargetType::World) && pack_uuid.is_none() {
        return Err(anyhow::anyhow!("manifest.header.uuid 缺失，无法导入"));
    }

    // [修改] 文件夹名称处理：优先使用 pack_<uuid>
    let base_folder_name = match &pack_uuid {
        Some(uuid) => pack_folder_name(uuid),
        None => sanitize_filename(&strip_minecraft_formatting(&internal_name)),
    };
    let target_dir_name = target_type.directory_name();
    let is_shared_preferred = is_shared_pack_type(&target_type);

    let parent_dir = match resolve_target_parent(options, target_dir_name, is_shared_preferred) {
        Some(p) => p,
        None => {
            if options.build_type == crate::core::minecraft::paths::BuildType::Gdk
                && !is_shared_preferred
                && !options.allow_shared_fallback
            {
                return Ok(ImportCheckResult {
                    has_conflict: true,
                    conflict_type: Some("shared_fallback".into()),
                    target_name: internal_name,
                    message: "目标目录不存在，是否导入到 Shared？".into(),
                    existing_pack_info: None,
                    incoming_pack_info: None,
                    related_conflicts: Vec::new(),
                });
            }
            return Err(anyhow::anyhow!("Target dir not found"));
        }
    };
    if options.build_type == crate::core::minecraft::paths::BuildType::Gdk
        && !is_shared_preferred
        && !parent_dir.exists()
        && !options.allow_shared_fallback
    {
        return Ok(ImportCheckResult {
            has_conflict: true,
            conflict_type: Some("shared_fallback".into()),
            target_name: internal_name,
            message: "目标目录不存在，是否导入到 Shared？".into(),
            existing_pack_info: None,
            incoming_pack_info: None,
            related_conflicts: Vec::new(),
        });
    }

    let dest_folder_name = base_folder_name.clone();
    let final_dest = parent_dir.join(&dest_folder_name);

    let mut current_dest = final_dest.clone();
    let mut current_name = dest_folder_name.clone();
    let mut counter = 1;

    loop {
        if !current_dest.exists() {
            return Ok(ImportCheckResult {
                has_conflict: false,
                conflict_type: None,
                target_name: current_name,
                message: "New import".into(),
                existing_pack_info: None,
                incoming_pack_info: None,
                related_conflicts: Vec::new(),
            });
        }

        if let Some(new_uuid) = &pack_uuid {
            if let Some(existing_uuid) = pack_uuid_from_dir(&current_dest) {
                if existing_uuid.eq_ignore_ascii_case(new_uuid) {
                    let existing_pack_info =
                        pack_preview_from_dir(&current_dest, &target_type, None).ok();
                    let target_name = existing_pack_info
                        .as_ref()
                        .map(|p| p.name.clone())
                        .unwrap_or(current_name);

                    return Ok(ImportCheckResult {
                        has_conflict: true,
                        conflict_type: Some("uuid_match".into()),
                        target_name,
                        message: "Existing pack with same UUID found".into(),
                        existing_pack_info,
                        incoming_pack_info: None,
                        related_conflicts: Vec::new(),
                    });
                }
            }
        }

        current_name = format!("{}_{}", base_folder_name, counter);
        current_dest = parent_dir.join(&current_name);
        counter += 1;

        if counter > 100 {
            return Ok(ImportCheckResult {
                has_conflict: false,
                conflict_type: None,
                target_name: current_name,
                message: "Renamed".into(),
                existing_pack_info: None,
                incoming_pack_info: None,
                related_conflicts: Vec::new(),
            });
        }
    }
}

// 简单的 .lang 文件解析器 (key=value)
fn parse_lang_config(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in content.lines() {
        // [关键修改] 先按 # 分割，只取前部分，用于屏蔽行尾注释 (如 "key=val #comment")
        let raw_line = if let Some((valid, _)) = line.split_once('#') {
            valid
        } else {
            line
        };

        let line_str = raw_line.trim();
        let line_str = line_str.trim_start_matches('\u{feff}');

        // 过滤无效行
        if line_str.is_empty() || line_str.starts_with("//") || line_str.starts_with('[') {
            continue;
        }

        // 解析 Key-Value
        if let Some((k, val)) = line_str.split_once('=') {
            map.insert(k.trim().to_string(), val.trim().to_string());
        } else if let Some((k, val)) = line_str.split_once(':') {
            map.insert(k.trim().to_string(), val.trim().to_string());
        } else {
            // 尝试 Tab 分割兼容
            let parts: Vec<&str> = line_str.splitn(2, '\t').collect();
            if parts.len() == 2 {
                map.insert(parts[0].trim().to_string(), parts[1].trim().to_string());
            }
        }
    }
    map
}

fn normalize_root_key(root: &str) -> String {
    let mut out = root.replace('\\', "/").to_ascii_lowercase();
    if out == "/" {
        out.clear();
    }
    if !out.is_empty() && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn normalize_lang_code(lang: &str) -> String {
    lang.trim().replace('_', "-")
}

fn filter_level_roots(
    level_roots: &[String],
    packs: &[PackEntry],
) -> Vec<String> {
    let template_roots: Vec<String> = packs
        .iter()
        .filter(|p| p.pack_type == ImportTargetType::WorldTemplate)
        .map(|p| normalize_root_key(&p.root))
        .collect();

    if template_roots.is_empty() {
        return level_roots.to_vec();
    }

    level_roots
        .iter()
        .filter(|root| {
            let normalized = normalize_root_key(root);
            template_roots.iter().all(|t| t != &normalized)
        })
        .cloned()
        .collect()
}

// --- 以下是原有的导入逻辑 (基本保持不变) ---

pub fn files_batch_cancellable(
    files: Vec<String>,
    options: &GamePathOptions,
    overwrite: bool,
    mut is_cancelled: impl FnMut() -> bool,
    installed: &mut Vec<PathBuf>,
) -> Result<(usize, usize)> {
    let mut success = 0;
    let mut fail = 0;
    let file_count = files.len();
    info!(
        target: "bmcbl::operation",
        operation = "资源包/世界批量导入",
        count = file_count,
        overwrite,
        "开始导入选中的文件"
    );

    debug!(
        "Import batch start: count={}, build={:?}, edition={:?}, version={}, isolation={}, user_id={:?}, overwrite={}",
        files.len(),
        options.build_type,
        options.edition,
        options.version_name,
        options.enable_isolation,
        options.user_id,
        overwrite
    );

    for (index, file_path) in files.into_iter().enumerate() {
        if is_cancelled() {
            info!(target: "bmcbl::operation", operation = "资源包/世界批量导入", "导入已取消");
            return Err(anyhow::anyhow!("导入已取消"));
        }

        let path = PathBuf::from(&file_path);
        let kind = match path.extension().and_then(|ext| ext.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("mcworld") => "地图",
            Some(ext) if ext.eq_ignore_ascii_case("mcpack") => "资源包",
            Some(ext) if ext.eq_ignore_ascii_case("mcaddon") => "附加包",
            Some(ext) if ext.eq_ignore_ascii_case("mctemplate") => "世界模板",
            Some(ext) if ext.eq_ignore_ascii_case("mccapes") => "披风包",
            _ => "压缩包/其他资源",
        };
        info!(
            target: "bmcbl::operation",
            operation = "资源包/世界批量导入",
            kind, item = index + 1, count = file_count,
            "正在导入文件"
        );
        if !path.exists() {
            warn!("Import skipped (file not found): {}", file_path);
            warn!(target: "bmcbl::operation", kind, item = index + 1, "跳过不存在的导入文件");
            fail += 1;
            continue;
        }

        match process_single_archive(&path, options, overwrite, installed) {
            Ok(_) => {
                debug!("Import success: {}", file_path);
                info!(target: "bmcbl::operation", kind, item = index + 1, "文件导入成功");
                success += 1;
                cleanup_compound_cache_for_file(&path);
            }
            Err(e) => {
                error!("Failed to import {}: {:?}", file_path, e);
                error!(target: "bmcbl::operation", kind, item = index + 1, "文件导入失败");
                fail += 1;
            }
        }

        // A single package commits transactionally. If cancellation arrives while that commit is
        // in progress, finish the atomic commit/rollback first, then stop before the next package.
        if is_cancelled() {
            info!(target: "bmcbl::operation", operation = "资源包/世界批量导入", "导入已取消");
            return Err(anyhow::anyhow!("导入已取消"));
        }
    }
    info!(
        target: "bmcbl::operation",
        operation = "资源包/世界批量导入",
        count = file_count, success, failed = fail,
        "批量导入结束"
    );
    debug!("Import batch done: success={}, fail={}", success, fail);
    Ok((success, fail))
}

fn process_single_archive(
    file_path: &Path,
    options: &GamePathOptions,
    overwrite: bool,
    installed: &mut Vec<PathBuf>,
) -> Result<()> {
    let file = File::open(file_path)?;
    let mut archive = ZipArchive::new(file)?;

    debug!("Import start: {:?}", file_path);

    // [修改] 递归处理：如果发现多个 manifest.json，说明是复合包，需要解压处理
    // analyze_archive 只能检测根目录或第一层，如果有多层嵌套，需要更强的检测
    let (target_type, internal_name, pack_uuid, _scan) = analyze_archive(&mut archive, file_path)?;

    if target_type == ImportTargetType::CapePack {
        let path = crate::core::minecraft::capes::import_pack(options, file_path, overwrite)
            .map_err(anyhow::Error::msg)?;
        installed.push(path);
        return Ok(());
    }

    if target_type == ImportTargetType::Compound {
        info!("Detected compound archive: {:?}", file_path);
        return process_compound_archive(&mut archive, file_path, options, overwrite, installed);
    }

    if let ImportTargetType::Unknown = target_type {
        return Err(anyhow::anyhow!(
            "无法识别包类型: 缺少 manifest.json 或 level.dat"
        ));
    }

    if !matches!(target_type, ImportTargetType::World) && pack_uuid.is_none() {
        return Err(anyhow::anyhow!("manifest.header.uuid 缺失，无法导入"));
    }

    // [修改] 文件夹名称处理：优先使用 pack_<uuid>
    let base_folder_name = match &pack_uuid {
        Some(uuid) => pack_folder_name(uuid),
        None => sanitize_filename(&strip_minecraft_formatting(&internal_name)),
    };
    let target_dir_name = target_type.directory_name();

    let is_shared_preferred = is_shared_pack_type(&target_type);

    let parent_dir = resolve_target_parent(options, target_dir_name, is_shared_preferred)
        .ok_or_else(|| anyhow::anyhow!("无法解析目标安装路径"))?;
    if options.build_type == crate::core::minecraft::paths::BuildType::Gdk
        && !is_shared_preferred
        && !parent_dir.exists()
        && !options.allow_shared_fallback
    {
        return Err(anyhow::anyhow!("目标目录不存在，需要确认后导入 Shared"));
    }

    let mut dest_folder_name = base_folder_name.clone();
    let mut final_dest = parent_dir.join(&dest_folder_name);
    let mut counter = 1;

    loop {
        if !final_dest.exists() {
            break;
        }

        let mut allow_overwrite = false;
        if let Some(new_uuid) = &pack_uuid {
            if let Some(existing_uuid) = pack_uuid_from_dir(&final_dest) {
                if existing_uuid.eq_ignore_ascii_case(new_uuid) {
                    if overwrite {
                        info!(
                            "UUID match ({}), overwriting existing pack at {:?}",
                            new_uuid, dest_folder_name
                        );
                        allow_overwrite = true;
                    } else {
                        return Err(anyhow::anyhow!(
                            "Pack with same UUID exists (overwrite denied)"
                        ));
                    }
                }
            }
        }

        if allow_overwrite {
            break;
        } else {
            dest_folder_name = format!("{}_{}", base_folder_name, counter);
            final_dest = parent_dir.join(&dest_folder_name);
            counter += 1;
        }
    }

    debug!(
        "Import resolved: type={:?}, target_dir={}, dest={:?}",
        target_type, target_dir_name, final_dest
    );
    info!("Importing {:?} to {:?}", target_type, final_dest);
    install_directory_transactionally(&final_dest, overwrite, |staging| {
        extract_archive_parallel(file_path, staging)
            .with_context(|| format!("Failed to extract {:?} into staging", file_path))
    })?;
    installed.push(final_dest);
    Ok(())
}

pub fn scan_archive<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<ArchiveScanResult> {
    use std::collections::HashSet;

    enum ScanHit {
        LevelDat { root: String },
        Manifest(PackEntry),
    }

    let mut hits: Vec<ScanHit> = Vec::new();
    let mut has_nested_archive = false;

    for i in 0..archive.len() {
        // 顺序读取每个文件条目（避免并行 mutable borrow）
        if !entries::scan_candidate(archive, i) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            let name = file.name()?.to_string();
            if name.contains("__MACOSX") {
                continue;
            }

            let path = std::path::Path::new(&name);
            let root = path
                .parent()
                .map(|p| {
                    let mut s = p.to_string_lossy().replace('\\', "/");
                    if !s.ends_with('/') {
                        s.push('/');
                    }
                    s
                })
                .unwrap_or_default();

            if path.file_name().map(|f| f == "level.dat").unwrap_or(false) {
                hits.push(ScanHit::LevelDat { root });
                continue;
            }

            if !path
                .file_name()
                .map(|f| f == "manifest.json")
                .unwrap_or(false)
            {
                if !file.is_dir() {
                    let ext = path
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(
                        ext.as_str(),
                        "mcpack" | "mcaddon" | "mcworld" | "mctemplate" | "zip"
                    ) {
                        has_nested_archive = true;
                    }
                }
                continue;
            }

            let mut json = String::new();
            if file.read_to_string(&mut json).is_err() {
                continue;
            }
            let clean = strip_json_comments(json.trim_start_matches('\u{feff}'));
            if let Ok(manifest) = serde_json::from_str::<PartialManifest>(&clean) {
                let pack_type = detect_type_from_manifest(&manifest);
                hits.push(ScanHit::Manifest(PackEntry {
                    root,
                    manifest_path: name,
                    manifest,
                    pack_type,
                }));
            }
        }
    }

    let mut level_roots = HashSet::new();
    let mut packs = Vec::new();

    for h in hits {
        match h {
            ScanHit::LevelDat { root } => {
                level_roots.insert(root);
            }
            ScanHit::Manifest(p) => packs.push(p),
        }
    }

    let unique_roots: HashSet<_> = packs.iter().map(|p| p.root.clone()).collect();
    let is_compound = unique_roots.len() > 1;

    let is_world = level_roots.contains("") && !packs.iter().any(|p| p.root.is_empty());

    Ok(ArchiveScanResult {
        is_world,
        is_compound,
        has_nested_archive,
        level_roots: level_roots.into_iter().collect(),
        packs,
    })
}

pub fn group_packs(
    scan: &ArchiveScanResult,
) -> std::collections::HashMap<ImportTargetType, Vec<PackEntry>> {
    let mut map: std::collections::HashMap<ImportTargetType, Vec<PackEntry>> =
        std::collections::HashMap::new();
    for p in &scan.packs {
        map.entry(p.pack_type.clone()).or_default().push(p.clone());
    }
    map
}

fn group_compound_packs(packs: &[PackEntry]) -> HashMap<ImportTargetType, Vec<PackEntry>> {
    let mut map: HashMap<ImportTargetType, Vec<PackEntry>> = HashMap::new();
    for p in packs {
        map.entry(p.pack_type.clone())
            .or_insert_with(Vec::new)
            .push(p.clone());
    }
    map
}

pub fn split_mcaddon_groups(scan: &ArchiveScanResult) -> HashMap<ImportTargetType, Vec<PackEntry>> {
    let mut groups: HashMap<ImportTargetType, Vec<PackEntry>> = HashMap::new();

    for pack in &scan.packs {
        match pack.pack_type {
            ImportTargetType::ResourcePack
            | ImportTargetType::BehaviorPack
            | ImportTargetType::SkinPack
            | ImportTargetType::WorldTemplate => {
                groups
                    .entry(pack.pack_type.clone())
                    .or_default()
                    .push(pack.clone());
            }
            _ => {}
        }
    }

    groups
}

pub fn analyze_archive(
    archive: &mut ZipArchive<File>,
    original_path: &Path,
) -> Result<(ImportTargetType, String, Option<String>, ArchiveScanResult)> {
    let start = std::time::Instant::now();
    let scan = scan_archive(archive)?;

    let default_name = original_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Imported_Pack".to_string());

    let ext = original_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Cape packs are BLoader extensions: `.mccapes` is authoritative, and a plain ZIP
    // is recognized when it holds a single `cape_pack` module. They install under
    // `capes/`, not as Bedrock resource/behavior packs. Mixed compound archives keep
    // their normal handling.
    let cape_pack = scan
        .packs
        .iter()
        .find(|pack| pack.pack_type == ImportTargetType::CapePack);
    let single_cape_pack = cape_pack.is_some() && scan.packs.len() == 1 && !scan.is_compound;
    if ext == "mccapes" || single_cape_pack {
        let name = cape_pack
            .and_then(|pack| pack.manifest.header.as_ref())
            .and_then(|header| header.name.clone())
            .unwrap_or(default_name.clone());
        let uuid = cape_pack
            .and_then(|pack| pack.manifest.header.as_ref())
            .and_then(|header| header.uuid.clone());
        debug!(
            "Analyze archive: {:?}, result=CapePack, packs={}, compound={}, nested={}, elapsed={} ms",
            original_path,
            scan.packs.len(),
            scan.is_compound,
            scan.has_nested_archive,
            start.elapsed().as_millis()
        );
        return Ok((ImportTargetType::CapePack, name, uuid, scan));
    }

    // mctemplate 强制按世界模板处理（优先其清单）
    if ext == "mctemplate" {
        if let Some(p) = scan
            .packs
            .iter()
            .find(|p| p.pack_type == ImportTargetType::WorldTemplate)
            .or_else(|| scan.packs.first())
        {
            let name = p
                .manifest
                .header
                .as_ref()
                .and_then(|h| h.name.clone())
                .unwrap_or(default_name.clone());
            let uuid = p.manifest.header.as_ref().and_then(|h| h.uuid.clone());
            debug!(
                "Analyze archive: {:?}, result=WorldTemplate (by ext), packs={}, compound={}, nested={}, elapsed={} ms",
                original_path,
                scan.packs.len(),
                scan.is_compound,
                scan.has_nested_archive,
                start.elapsed().as_millis()
            );
            return Ok((ImportTargetType::WorldTemplate, name, uuid, scan));
        }
    }

    // World
    if let Some(world_root) = resolve_world_archive_primary(&scan) {
        debug!(
            "Analyze archive: {:?}, result=World (with embedded packs), packs={}, compound={}, nested={}, root={}, elapsed={} ms",
            original_path,
            scan.packs.len(),
            scan.is_compound,
            scan.has_nested_archive,
            world_root,
            start.elapsed().as_millis()
        );
        return Ok((ImportTargetType::World, default_name, None, scan));
    }

    if is_world_archive(&scan) {
        debug!(
            "Analyze archive: {:?}, result=World, packs={}, compound={}, nested={}, elapsed={} ms",
            original_path,
            scan.packs.len(),
            scan.is_compound,
            scan.has_nested_archive,
            start.elapsed().as_millis()
        );
        return Ok((ImportTargetType::World, default_name, None, scan));
    }

    // World template with internal packs should not be treated as compound.
    if let Some(primary) = resolve_world_template_primary(&scan) {
        let name = primary
            .manifest
            .header
            .as_ref()
            .and_then(|h| h.name.clone())
            .unwrap_or(default_name);
        let uuid = primary
            .manifest
            .header
            .as_ref()
            .and_then(|h| h.uuid.clone());
        debug!(
            "Analyze archive: {:?}, result=WorldTemplate, packs={}, compound={}, nested={}, elapsed={} ms",
            original_path,
            scan.packs.len(),
            scan.is_compound,
            scan.has_nested_archive,
            start.elapsed().as_millis()
        );
        return Ok((ImportTargetType::WorldTemplate, name, uuid, scan));
    }

    // Compound
    if scan.is_compound || scan.has_nested_archive {
        debug!(
            "Analyze archive: {:?}, result=Compound, packs={}, compound={}, nested={}, elapsed={} ms",
            original_path,
            scan.packs.len(),
            scan.is_compound,
            scan.has_nested_archive,
            start.elapsed().as_millis()
        );
        return Ok((ImportTargetType::Compound, default_name, None, scan));
    }

    // 单包
    let pack = scan
        .packs
        .first()
        .ok_or_else(|| anyhow::anyhow!("Invalid archive: no manifest found"))?;

    let name = pack
        .manifest
        .header
        .as_ref()
        .and_then(|h| h.name.clone())
        .unwrap_or(default_name);

    let uuid = pack.manifest.header.as_ref().and_then(|h| h.uuid.clone());

    debug!(
        "Analyze archive: {:?}, result={:?}, packs={}, compound={}, nested={}, elapsed={} ms",
        original_path,
        pack.pack_type,
        scan.packs.len(),
        scan.is_compound,
        scan.has_nested_archive,
        start.elapsed().as_millis()
    );
    Ok((pack.pack_type.clone(), name, uuid, scan))
}

fn resolve_world_template_primary(scan: &ArchiveScanResult) -> Option<PackEntry> {
    let mut templates: Vec<PackEntry> = scan
        .packs
        .iter()
        .filter(|p| p.pack_type == ImportTargetType::WorldTemplate)
        .cloned()
        .collect();

    if templates.is_empty() {
        return None;
    }

    // Only accept if all templates share the same root.
    let template_root = normalize_root_key(&templates[0].root);
    if templates
        .iter()
        .any(|p| normalize_root_key(&p.root) != template_root)
    {
        return None;
    }

    // Allow internal packs under world_template root (resource_packs/behavior_packs/skin_packs).
    for p in &scan.packs {
        if p.pack_type == ImportTargetType::WorldTemplate {
            continue;
        }
        let root = normalize_root_key(&p.root);
        let ok = root.starts_with(&format!("{template_root}resource_packs/"))
            || root.starts_with(&format!("{template_root}behavior_packs/"))
            || root.starts_with(&format!("{template_root}skin_packs/"));
        if !ok {
            return None;
        }
    }

    Some(templates.remove(0))
}

fn detect_type_from_manifest(manifest: &PartialManifest) -> ImportTargetType {
    if let Some(modules) = &manifest.modules {
        for module in modules {
            match module.module_type.as_str() {
                "world_template" | "worldtemplate" => {
                    return ImportTargetType::WorldTemplate;
                }
                "resources" | "resourcepack" | "texturepack" => {
                    return ImportTargetType::ResourcePack;
                }
                "data" | "behaviorpack" | "script" | "javascript" | "client_data" | "interface" => {
                    return ImportTargetType::BehaviorPack;
                }
                "skin_pack" | "skinpack" => {
                    return ImportTargetType::SkinPack;
                }
                "cape_pack" | "capepack" => {
                    return ImportTargetType::CapePack;
                }
                _ => {}
            }
        }
    }
    ImportTargetType::Unknown
}

fn process_compound_archive(
    archive: &mut ZipArchive<File>,
    original_file_path: &Path,
    options: &GamePathOptions,
    overwrite: bool,
    installed: &mut Vec<PathBuf>,
) -> Result<()> {
    let (_key, work) = take_or_extract_compound(archive, original_file_path)?;
    let result = (|| {
        if !overwrite || !options.allow_shared_fallback {
            let unconfirmed = compound_conflicts(&work.pack_dirs, options)?
                .into_iter()
                .find(|c| if c.conflict_type.as_deref() == Some("shared_fallback") {
                    !options.allow_shared_fallback
                } else {
                    !overwrite
                });
            if let Some(conflict) = unconfirmed {
                anyhow::bail!("{}: {}", conflict.target_name, conflict.message);
            }
        }
        from_cache_dirs(&work.pack_dirs, options, overwrite, installed)
    })();
    if let Err(error) = fs::remove_dir_all(&work.dir) {
        warn!("Failed to remove compound cache dir {:?}: {error}", work.dir);
    }
    result
}

fn compound_conflicts(
    pack_dirs: &[PathBuf],
    options: &GamePathOptions,
) -> Result<Vec<ImportCheckResult>> {
    let mut conflicts = Vec::new();
    for dir in pack_dirs {
        let path = dir.join("manifest.json");
        let (kind, name, uuid) = if path.is_file() {
            let raw = fs::read_to_string(&path)?;
            let manifest = read_partial_manifest(&raw)?;
            let kind = detect_type_from_manifest(&manifest);
            let header = manifest.header.as_ref();
            (
                kind,
                header.and_then(|h| h.name.clone()).unwrap_or_else(|| dir.display().to_string()),
                header.and_then(|h| h.uuid.clone()),
            )
        } else {
            // Directory-backed worlds use unique folders; only destination
            // consent can produce a conflict (not a same-name overwrite).
            (ImportTargetType::World, dir.file_name().unwrap_or_default().to_string_lossy().into_owned(), None)
        };
        let mut check = check_import_target(kind.clone(), name, uuid, options)?;
        if check.has_conflict {
            if check.conflict_type.as_deref() == Some("uuid_match") {
                check.incoming_pack_info = pack_preview_from_dir(dir, &kind, None).ok();
                check.message = match (check.existing_pack_info.as_ref().and_then(|p| p.version.as_deref()),
                    check.incoming_pack_info.as_ref().and_then(|p| p.version.as_deref())) {
                    (Some(previous), Some(incoming)) => format!("{previous} → {incoming}"),
                    _ => check.message,
                };
            }
            conflicts.push(check);
        }
    }
    Ok(conflicts)
}

fn read_partial_manifest(raw: &str) -> Result<PartialManifest> {
    Ok(serde_json::from_str(&strip_json_comments(raw.trim_start_matches('\u{feff}')))?)
}

fn extract_subdir_from_zip(archive: &mut ZipArchive<File>, root: &str, dest: &Path) -> Result<()> {
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let name = file.name()?;

        if !name.starts_with(root) || name.contains("__MACOSX") {
            continue;
        }

        let rel = &name[root.len()..];
        let target = dest.join(rel);

        if file.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            let mut out = std::io::BufWriter::new(File::create(&target)?);
            std::io::copy(&mut file, &mut out)?;
        }
    }
    Ok(())
}

fn extract_pack_root(archive: &mut ZipArchive<File>, pack_root: &str, dest: &Path) -> Result<()> {
    let pack_root = Path::new(pack_root);
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let Some(entry_path) = file.enclosed_name() else {
            return Err(anyhow::anyhow!(
                "Unsafe archive entry path at index {}",
                index
            ));
        };

        if entry_path.to_string_lossy().contains("__MACOSX") {
            continue;
        }

        let relative = if pack_root.as_os_str().is_empty() {
            entry_path.as_path()
        } else if let Ok(stripped) = entry_path.strip_prefix(pack_root) {
            stripped
        } else {
            continue;
        };
        if relative.as_os_str().is_empty() {
            continue;
        }

        let out_path = dest.join(relative);
        if file.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = std::io::BufWriter::new(File::create(&out_path)?);
            std::io::copy(&mut file, &mut out)?;
            out.flush()?;
        }
    }
    Ok(())
}

fn extract_archive(archive: &mut ZipArchive<File>, dest_root: &Path) -> Result<()> {
    fs::create_dir_all(dest_root)?;

    let mut common_root: Option<PathBuf> = None;
    let mut is_first = true;
    let mut has_files_at_root = false;

    // 第一次遍历：检测公共根目录，同时拒绝绝对路径和 ParentDir 跳转。
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        let Some(path) = file.enclosed_name() else {
            return Err(anyhow::anyhow!(
                "Unsafe archive entry path at index {}",
                index
            ));
        };
        if path.to_string_lossy().contains("__MACOSX") || file.is_dir() {
            continue;
        }

        if let Some(parent) = path.parent() {
            if parent.as_os_str().is_empty() {
                has_files_at_root = true;
            }
            if is_first {
                if let Some(first_comp) = path.components().next() {
                    common_root = Some(PathBuf::from(first_comp.as_os_str()));
                }
                is_first = false;
            } else if let Some(ref root) = common_root
                && !path.starts_with(root)
            {
                common_root = None;
                has_files_at_root = true;
            }
        } else {
            has_files_at_root = true;
            common_root = None;
        }
    }

    if has_files_at_root {
        common_root = None;
    }

    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let Some(original_path) = file.enclosed_name() else {
            return Err(anyhow::anyhow!(
                "Unsafe archive entry path at index {}",
                index
            ));
        };
        if original_path.to_string_lossy().contains("__MACOSX") {
            continue;
        }

        let relative_path = if let Some(ref root) = common_root {
            original_path
                .strip_prefix(root)
                .unwrap_or(original_path.as_path())
                .to_path_buf()
        } else {
            original_path
        };
        if relative_path.as_os_str().is_empty() {
            continue;
        }

        let target_path = dest_root.join(&relative_path);
        if file.is_dir() {
            fs::create_dir_all(&target_path)?;
        } else {
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut outfile = std::io::BufWriter::new(File::create(&target_path)?);
            std::io::copy(&mut file, &mut outfile)?;
            outfile.flush()?;
        }
    }
    Ok(())
}

fn extract_archive_parallel(file_path: &Path, dest_root: &Path) -> Result<()> {
    fs::create_dir_all(dest_root)
        .with_context(|| format!("Failed to create extraction root {:?}", dest_root))?;

    // 第一次遍历：计算公共根目录 + 记录已验证的安全路径。
    let file = File::open(file_path)?;
    let mut archive = ZipArchive::new(file)?;

    let mut common_root: Option<PathBuf> = None;
    let mut is_first = true;
    let mut has_files_at_root = false;
    let mut entries: Vec<(usize, PathBuf, bool)> = Vec::with_capacity(archive.len());

    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        let Some(path) = file.enclosed_name() else {
            return Err(anyhow::anyhow!(
                "Unsafe archive entry path at index {} in {}",
                i,
                file_path.display()
            ));
        };
        if path.to_string_lossy().contains("__MACOSX") {
            continue;
        }

        if !file.is_dir() {
            if let Some(parent) = path.parent() {
                if parent.as_os_str().is_empty() {
                    has_files_at_root = true;
                }
                if is_first {
                    if let Some(first_comp) = path.components().next() {
                        common_root = Some(PathBuf::from(first_comp.as_os_str()));
                    }
                    is_first = false;
                } else if let Some(ref root) = common_root {
                    if !path.starts_with(root) {
                        common_root = None;
                        has_files_at_root = true;
                    }
                }
            } else {
                has_files_at_root = true;
                common_root = None;
            }
        }

        entries.push((i, path, file.is_dir()));
    }

    if has_files_at_root {
        common_root = None;
    }

    // 每个 Rayon worker/chunk 只打开一次 ZipArchive；任何 I/O/ZIP 错误都会中止安装，
    // 禁止过去“单个文件失败但最终仍返回 Ok”的半包假成功。
    let common_root_cloned = common_root.clone();
    const CHUNK_SIZE: usize = 64;

    entries
        .par_chunks(CHUNK_SIZE)
        .try_for_each(|chunk| -> Result<()> {
            let file = File::open(file_path)
                .with_context(|| format!("Failed to reopen archive {}", file_path.display()))?;
            let mut archive = ZipArchive::new(file)
                .with_context(|| format!("Failed to reopen ZIP {}", file_path.display()))?;

            for (index, original_path, is_dir) in chunk {
                let relative_path = if let Some(ref root) = common_root_cloned {
                    original_path
                        .strip_prefix(root)
                        .unwrap_or(original_path.as_path())
                        .to_path_buf()
                } else {
                    original_path.clone()
                };
                if relative_path.as_os_str().is_empty() {
                    continue;
                }

                let target_path = dest_root.join(&relative_path);
                if *is_dir {
                    fs::create_dir_all(&target_path)
                        .with_context(|| format!("Failed to create {:?}", target_path))?;
                    continue;
                }

                if let Some(parent) = target_path.parent() {
                    fs::create_dir_all(parent)
                        .with_context(|| format!("Failed to create {:?}", parent))?;
                }

                let mut entry = archive
                    .by_index(*index)
                    .with_context(|| format!("Failed to read ZIP entry {}", index))?;
                let output = File::create(&target_path)
                    .with_context(|| format!("Failed to create {:?}", target_path))?;
                let mut output = std::io::BufWriter::new(output);
                std::io::copy(&mut entry, &mut output)
                    .with_context(|| format!("Failed to extract {:?}", relative_path))?;
                output
                    .flush()
                    .with_context(|| format!("Failed to flush {:?}", target_path))?;
            }
            Ok(())
        })?;

    Ok(())
}

// ================================
// 缓存解压（系统缓存/BMCBL）相关工具
// ================================

fn bmcbl_cache_base_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        crate::utils::file_ops::cache_subdir("imports")
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::temp_dir().join("BMCBL")
    }
}

fn create_bmcbl_cache_workdir(purpose: &str) -> Result<PathBuf> {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let pid = std::process::id();
    let dir = bmcbl_cache_base_dir().join(format!("{}_{}_{}", purpose, pid, ts));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

// ================================
// 复合包缓存索引（inspect -> import 复用）
// ================================

#[derive(Debug, Clone)]
struct CompoundWork {
    dir: PathBuf,
    pack_dirs: Vec<PathBuf>,
}

struct CacheEntry {
    work: CompoundWork,
    created_at: SystemTime,
}

static COMPOUND_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, CacheEntry>>,
> = std::sync::OnceLock::new();

fn cache_map() -> &'static std::sync::Mutex<std::collections::HashMap<String, CacheEntry>> {
    COMPOUND_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn compound_cache_key(file_path: &Path) -> Result<String> {
    let meta = fs::metadata(file_path)?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    // 绝对路径 + size + mtime：足够稳定且不需要额外依赖 hash crate
    Ok(format!(
        "{}|{}|{}",
        file_path.canonicalize()?.to_string_lossy(),
        size,
        mtime
    ))
}

fn prune_compound_cache_locked(map: &mut std::collections::HashMap<String, CacheEntry>) {
    // 简单上限：最多保留 8 个；超过则按 created_at 最旧淘汰
    const MAX_ENTRIES: usize = 8;
    if map.len() <= MAX_ENTRIES {
        return;
    }

    let mut items: Vec<(String, SystemTime)> =
        map.iter().map(|(k, v)| (k.clone(), v.created_at)).collect();

    items.sort_by_key(|(_, t)| *t);

    let remove_count = map.len().saturating_sub(MAX_ENTRIES);
    for i in 0..remove_count {
        if let Some((k, _)) = items.get(i) {
            if let Some(entry) = map.remove(k) {
                let _ = fs::remove_dir_all(entry.work.dir);
            }
        }
    }
}

fn cache_put_compound(key: String, work: CompoundWork) {
    let mut map = cache_map().lock().unwrap();
    let replaced = map.insert(key, CacheEntry { work, created_at: SystemTime::now() });
    prune_compound_cache_locked(&mut map);
    drop(map);
    if let Some(entry) = replaced {
        let _ = fs::remove_dir_all(entry.work.dir);
    }
}

fn cache_take_compound(key: &str) -> Option<CompoundWork> {
    cache_map().lock().unwrap().remove(key).map(|entry| entry.work)
}

fn take_or_extract_compound(
    archive: &mut ZipArchive<File>,
    path: &Path,
) -> Result<(Option<String>, CompoundWork)> {
    let key = compound_cache_key(path).ok();
    if let Some(work) = key.as_deref().and_then(cache_take_compound)
        && work.dir.is_dir()
    {
        return Ok((key, work));
    }
    let (dir, pack_dirs) = extract_to_cache_with_nested(archive, "import")?;
    Ok((key, CompoundWork { dir, pack_dirs }))
}

fn return_compound_work(key: Option<String>, work: CompoundWork) {
    if let Some(key) = key {
        cache_put_compound(key, work);
    } else {
        let _ = fs::remove_dir_all(work.dir);
    }
}

fn cleanup_compound_cache_for_file(file_path: &Path) {
    if let Ok(key) = compound_cache_key(file_path) {
        if let Some(work) = cache_take_compound(&key) {
            let _ = fs::remove_dir_all(work.dir);
        }
    }
}

// ================================
// 复合包一次性展开（外层 + 嵌套 zip）
// ================================

fn is_nested_archive_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mcpack" | "mcaddon" | "mcworld" | "mctemplate" | "zip"
    )
}

fn extract_one_nested_archive_to_dir(nested_file: &Path, nested_root: &Path) -> Result<PathBuf> {
    // 给每个子包生成稳定但不依赖外部 crate 的“唯一目录名”
    let stem = nested_file
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let meta = fs::metadata(nested_file)?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let out_dir = nested_root.join(format!("{}_{}_{}", stem, size, mtime));
    if out_dir.exists() {
        return Ok(out_dir);
    }
    fs::create_dir_all(&out_dir)?;

    let f = File::open(nested_file)?;
    let mut z = ZipArchive::new(f)?;
    extract_archive(&mut z, &out_dir)?;
    Ok(out_dir)
}

fn extract_to_cache_with_nested(
    outer: &mut ZipArchive<File>,
    purpose: &str,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let work_dir = create_bmcbl_cache_workdir(purpose)?;
    if let Err(error) = extract_archive(outer, &work_dir)
        .with_context(|| format!("Failed to extract outer archive to {:?}", work_dir))
    {
        let _ = fs::remove_dir_all(&work_dir);
        return Err(error);
    }

    // BFS 展开嵌套包：最多 2 层（按复合包规范），防 zip 炸弹 / 恶意递归。
    // 复合包的任意子包失败都必须让整个导入失败，不能静默丢掉一个 behavior/resource pack。
    let nested_root = work_dir.join(".nested");
    if let Err(error) = fs::create_dir_all(&nested_root) {
        let _ = fs::remove_dir_all(&work_dir);
        return Err(error.into());
    }

    let mut pack_dirs: Vec<PathBuf> = Vec::new();
    let mut queue: Vec<PathBuf> = Vec::new();

    {
        let mut inner_archives = Vec::new();
        let mut dirs = Vec::new();
        if let Err(error) =
            scan_nested_packages(&work_dir, &mut inner_archives, &mut dirs, 2)
        {
            let _ = fs::remove_dir_all(&work_dir);
            return Err(error);
        }
        pack_dirs.extend(dirs);
        queue.extend(inner_archives);
    }

    queue.retain(|path| is_nested_archive_file(path));

    for depth in 0..2 {
        if queue.is_empty() {
            break;
        }

        let current = std::mem::take(&mut queue);
        let extracted_dirs = current
            .par_iter()
            .map(|path| {
                extract_one_nested_archive_to_dir(path, &nested_root).with_context(|| {
                    format!(
                        "Failed to extract nested archive {} at depth {}",
                        path.display(),
                        depth + 1
                    )
                })
            })
            .collect::<Result<Vec<PathBuf>>>();

        let extracted_dirs = match extracted_dirs {
            Ok(extracted_dirs) => extracted_dirs,
            Err(error) => {
                let _ = fs::remove_dir_all(&work_dir);
                return Err(error);
            }
        };

        for dir in extracted_dirs {
            let mut inner_archives = Vec::new();
            let mut dirs = Vec::new();
            if let Err(error) =
                scan_nested_packages(&dir, &mut inner_archives, &mut dirs, 2)
                    .with_context(|| format!("Failed to scan nested package {}", dir.display()))
            {
                let _ = fs::remove_dir_all(&work_dir);
                return Err(error);
            }
            pack_dirs.extend(dirs);
            inner_archives.retain(|path| is_nested_archive_file(path));
            queue.extend(inner_archives);
        }
    }

    pack_dirs.sort_by(|left, right| {
        left.starts_with(&nested_root).cmp(&right.starts_with(&nested_root))
            .then_with(|| left.cmp(right))
    });
    pack_dirs.dedup();
    let candidates = pack_dirs.into_iter().map(|dir| {
        let manifest = fs::read_to_string(dir.join("manifest.json"))
            .ok().and_then(|raw| read_partial_manifest(&raw).ok());
        (dir, manifest)
    });
    let pack_dirs: Vec<_> = select_compound_packs(candidates, |(_, manifest)| manifest.as_ref())
        .into_iter().map(|(dir, _)| dir).collect();

    if pack_dirs.is_empty() {
        let _ = fs::remove_dir_all(&work_dir);
        return Err(anyhow::anyhow!(
            "Compound archive did not contain an importable Bedrock package"
        ));
    }

    Ok((work_dir, pack_dirs))
}

fn from_cache_dirs(
    pack_dirs: &[PathBuf],
    options: &GamePathOptions,
    overwrite: bool,
    installed: &mut Vec<PathBuf>,
) -> Result<()> {
    let results: Vec<_> = pack_dirs
        .par_iter()
        .filter_map(|dir| {
            let result = if dir.join("manifest.json").is_file() {
                pack_dir(dir, options, overwrite)
            } else if dir.join("level.dat").is_file() {
                world_dir(dir, options, false)
            } else {
                return None;
            };
            Some((dir, result))
        })
        .collect();
    let mut failures = Vec::new();
    for (dir, result) in results {
        match result {
            Ok(path) => installed.push(path),
            Err(error) => {
                warn!("Failed to import from cache dir {:?}: {:?}", dir, error);
                failures.push(format!("{}: {error}", dir.display()));
            }
        }
    }

    if !failures.is_empty() {
        return Err(anyhow::anyhow!(
            "复合包中有 {} 个子包导入失败: {}",
            failures.len(),
            failures.join("; ")
        ));
    }
    Ok(())
}

fn world_preview_from_dir(dir: &Path) -> Result<PackagePreview> {
    let mut name = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let description = "".to_string();
    let mut icon = None;
    let mut icon_found = false;
    let mut icon_decode = false;

    debug!("Read world dir preview: dir={:?}", dir);

    let (level_name, world_versions) = WorldVersions::read(&dir.join("level.dat"));
    if let Some(level_name) = level_name {
        name = level_name;
    }

    if name.is_empty() {
        let level_name_path = dir.join("levelname.txt");
        if level_name_path.exists() {
            if let Some(level_name) = decode_text_bytes(fs::read(level_name_path)?) {
                let trimmed = level_name.trim();
                if !trimmed.is_empty() {
                    name = trimmed.to_string();
                }
            }
        }
    }

    for icon_name in ["world_icon.jpeg", "world_icon.jpg", "world_icon.png"] {
        let icon_path = dir.join(icon_name);
        if !icon_path.exists() {
            continue;
        }
        icon_found = true;
        let buf = fs::read(&icon_path)?;
        match normalize_preview_icon(buf) {
            Ok((normalized_icon, width, height)) => {
                icon_decode = true;
                info!(
                    "World preview icon normalized: world_root={} width={} height={} bytes={}",
                    dir.display(),
                    width,
                    height,
                    normalized_icon.bytes.len()
                );
                icon = Some(normalized_icon);
            }
            Err(error) => {
                warn!(
                    "World preview icon decode failed: world_root={} path={} error={error:?}",
                    dir.display(),
                    icon_path.display()
                );
            }
        }
        break;
    }

    let size = dir_size(dir).unwrap_or(0);
    let world_pack_references = world_pack_references_from_dir(dir);
    info!(
        "World preview summary: world_root={} icon_found={} icon_decode={}",
        dir.display(),
        icon_found,
        icon_decode
    );
    debug!(
        "World dir preview resolved: dir={:?}, name={}, icon={}, refs={}, size={}",
        dir,
        name,
        icon.is_some(),
        world_pack_references.len(),
        size
    );

    Ok(PackagePreview {
        name,
        description,
        icon,
        kind: ImportTargetType::World.label_key().to_string(),
        version: None,
        size,
        manifest: None,
        sub_packs: None,
        world_pack_references: (!world_pack_references.is_empty()).then_some(world_pack_references),
        world_versions,
        valid: true,
        invalid_reason: None,
    })
}

fn world_dir(dir: &Path, options: &GamePathOptions, overwrite: bool) -> Result<PathBuf> {
    let parent_dir =
        resolve_target_parent(options, ImportTargetType::World.directory_name(), false)
            .ok_or_else(|| anyhow::anyhow!("无法解析目标安装路径"))?;

    let preview = world_preview_from_dir(dir).unwrap_or(PackagePreview {
        name: dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        description: "".into(),
        icon: None,
        kind: ImportTargetType::World.label_key().to_string(),
        version: None,
        size: 0,
        manifest: None,
        sub_packs: None,
        world_pack_references: None,
        world_versions: WorldVersions::default(),
        valid: true,
        invalid_reason: None,
    });

    let clean_name = sanitize_filename(&strip_minecraft_formatting(&preview.name));
    let base_folder_name = clean_name;
    let mut dest_folder_name = base_folder_name.clone();
    let mut final_dest = parent_dir.join(&dest_folder_name);
    let mut counter = 1;

    loop {
        if !final_dest.exists() {
            break;
        }
        if overwrite {
            break;
        }
        dest_folder_name = format!("{}_{}", base_folder_name, counter);
        final_dest = parent_dir.join(&dest_folder_name);
        counter += 1;
        if counter > 100 {
            break;
        }
    }

    debug!("Import world dir: {:?} -> {:?}", dir, final_dest);
    install_directory_transactionally(&final_dest, overwrite, |staging| {
        copy_dir_recursive(dir, staging)
            .with_context(|| format!("Failed to copy world {:?} -> staging {:?}", dir, staging))
    })?;

    Ok(final_dest)
}

fn dir_size(path: &Path) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];

    while let Some(p) = stack.pop() {
        for entry in fs::read_dir(&p)? {
            let entry = entry?;
            let ep = entry.path();
            let meta = entry.metadata()?;
            if meta.is_dir() {
                stack.push(ep);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// 递归收集（带剪枝与深度限制）：
/// - 内嵌压缩包文件：.mcpack/.mcaddon/.mcworld/.mctemplate/.zip
/// - 直接解压得到的包目录：包含 manifest.json 或 level.dat 的目录
/// 规则：
/// - 如果目录已包含 manifest.json 或 level.dat，则不再深入扫描其子目录
/// - 最大扫描深度可控，避免大目录遍历
fn scan_nested_packages(
    root: &Path,
    inner_archives: &mut Vec<PathBuf>,
    pack_dirs: &mut Vec<PathBuf>,
    max_depth: usize,
) -> Result<()> {
    use std::collections::HashSet;
    use std::sync::Mutex;

    let archives_out = Mutex::new(Vec::new());
    let pack_dirs_out = Mutex::new(Vec::new());

    let walker = WalkDir::new(root)
        .follow_links(false)
        .min_depth(0)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(|e| {
            if e.file_type().is_dir() {
                if e.file_name()
                    .to_str()
                    .map(|s| s.eq_ignore_ascii_case("__MACOSX"))
                    .unwrap_or(false)
                {
                    return false;
                }
                let p = e.path();
                let has_manifest = p.join("manifest.json").is_file();
                let has_level = p.join("level.dat").is_file();
                if has_manifest || has_level {
                    let mut lock = pack_dirs_out.lock().unwrap();
                    lock.push(p.to_path_buf());
                    return false;
                }
            }
            true
        });

    walker.par_bridge().for_each(|entry| {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => return,
        };
        if !entry.file_type().is_file() {
            return;
        }
        let p = entry.path();
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_archive = matches!(
            ext.as_str(),
            "mcpack" | "mcaddon" | "mcworld" | "mctemplate" | "zip"
        );
        if is_archive {
            let mut lock = archives_out.lock().unwrap();
            lock.push(p.to_path_buf());
        }
    });

    let mut seen_archives: HashSet<PathBuf> = HashSet::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for p in archives_out.into_inner().unwrap_or_default() {
        if seen_archives.insert(p.clone()) {
            inner_archives.push(p);
        }
    }
    for p in pack_dirs_out.into_inner().unwrap_or_default() {
        if seen_dirs.insert(p.clone()) {
            pack_dirs.push(p);
        }
    }

    Ok(())
}

fn unique_install_sibling(final_dest: &Path, role: &str) -> Result<PathBuf> {
    let parent = final_dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Install target has no parent: {:?}", final_dest))?;
    fs::create_dir_all(parent)?;
    let name = final_dest
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("package");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    for attempt in 0..64_u32 {
        let candidate = parent.join(format!(
            ".{name}.bmcb-{role}-{}-{nonce}-{attempt}",
            std::process::id()
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(anyhow::anyhow!(
        "Unable to allocate staging path beside {:?}",
        final_dest
    ))
}

fn install_directory_transactionally(
    final_dest: &Path,
    overwrite: bool,
    populate: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let staging = unique_install_sibling(final_dest, "install")?;
    fs::create_dir(&staging)
        .with_context(|| format!("Failed to create install staging {:?}", staging))?;

    if let Err(error) = populate(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    let backup = if final_dest.exists() {
        if !overwrite {
            let _ = fs::remove_dir_all(&staging);
            return Err(anyhow::anyhow!(
                "Install target already exists: {}",
                final_dest.display()
            ));
        }
        let backup = unique_install_sibling(final_dest, "backup")?;
        fs::rename(final_dest, &backup).with_context(|| {
            format!(
                "Failed to move existing install {:?} to backup {:?}",
                final_dest, backup
            )
        })?;
        Some(backup)
    } else {
        None
    };

    if let Err(error) = fs::rename(&staging, final_dest) {
        if let Some(backup) = backup.as_ref() {
            if let Err(restore_error) = fs::rename(backup, final_dest) {
                return Err(anyhow::anyhow!(
                    "Install commit failed: {error}; rollback also failed: {restore_error}"
                ));
            }
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(anyhow::anyhow!(
            "Failed to commit install {:?}: {error}",
            final_dest
        ));
    }

    if let Some(backup) = backup
        && let Err(error) = fs::remove_dir_all(&backup)
    {
        warn!(
            "Installed {:?}, but failed to remove backup {:?}: {error}",
            final_dest, backup
        );
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    if !dst.exists() {
        fs::create_dir_all(dst)?;
    }

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn pack_dir(dir: &Path, options: &GamePathOptions, overwrite: bool) -> Result<PathBuf> {
    // 读取 manifest.json
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        return Err(anyhow::anyhow!("manifest.json not found in {:?}", dir));
    }
    let content = fs::read_to_string(&manifest_path)?;
    let clean = strip_json_comments(content.trim_start_matches('\u{feff}'));
    let manifest: PartialManifest = serde_json::from_str(&clean)
        .with_context(|| format!("Failed to parse manifest.json in {:?}", dir))?;

    let target_type = detect_type_from_manifest(&manifest);
    if let ImportTargetType::Unknown = target_type {
        return Err(anyhow::anyhow!("无法识别包类型: {:?}", dir));
    }

    let internal_name = manifest
        .header
        .as_ref()
        .and_then(|h| h.name.clone())
        .unwrap_or_else(|| {
            dir.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Imported_Pack".to_string())
        });

    let pack_uuid = manifest.header.as_ref().and_then(|h| h.uuid.clone());
    if !matches!(target_type, ImportTargetType::World) && pack_uuid.is_none() {
        return Err(anyhow::anyhow!("manifest.header.uuid 缺失，无法导入"));
    }

    // 文件夹名称处理：优先使用 pack_<uuid>
    let base_folder_name = match &pack_uuid {
        Some(uuid) => pack_folder_name(uuid),
        None => sanitize_filename(&strip_minecraft_formatting(&internal_name)),
    };
    let target_dir_name = target_type.directory_name();

    let is_shared_preferred = is_shared_pack_type(&target_type);

    let parent_dir = resolve_target_parent(options, target_dir_name, is_shared_preferred)
        .ok_or_else(|| anyhow::anyhow!("无法解析目标安装路径"))?;
    if options.build_type == crate::core::minecraft::paths::BuildType::Gdk
        && !is_shared_preferred
        && !parent_dir.exists()
        && !options.allow_shared_fallback
    {
        return Err(anyhow::anyhow!("目标目录不存在，需要确认后导入 Shared"));
    }

    let mut dest_folder_name = base_folder_name.clone();
    let mut final_dest = parent_dir.join(&dest_folder_name);
    let mut counter = 1;

    loop {
        if !final_dest.exists() {
            break;
        }

        let mut allow_overwrite = false;
        if let Some(new_uuid) = &pack_uuid {
            if let Some(existing_uuid) = pack_uuid_from_dir(&final_dest) {
                if existing_uuid.eq_ignore_ascii_case(new_uuid) {
                    if overwrite {
                        info!(
                            "UUID match ({}), overwriting existing pack at {:?}",
                            new_uuid, dest_folder_name
                        );
                        allow_overwrite = true;
                    } else {
                        return Err(anyhow::anyhow!(
                            "Pack with same UUID exists (overwrite denied)"
                        ));
                    }
                }
            }
        }

        if allow_overwrite {
            break;
        }

        dest_folder_name = format!("{}_{}", base_folder_name, counter);
        final_dest = parent_dir.join(&dest_folder_name);
        counter += 1;
    }

    debug!("Import pack dir: {:?} -> {:?}", dir, final_dest);
    install_directory_transactionally(&final_dest, overwrite, |staging| {
        copy_dir_recursive(dir, staging)
            .with_context(|| format!("Failed to copy {:?} -> staging {:?}", dir, staging))
    })?;

    Ok(final_dest)
}

fn pack_uuid_from_dir(dir: &Path) -> Option<String> {
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        return None;
    }
    let content = fs::read_to_string(&manifest_path).ok()?;
    let clean = strip_json_comments(content.trim_start_matches('\u{feff}'));
    let manifest: PartialManifest = serde_json::from_str(&clean).ok()?;
    manifest.header.and_then(|h| h.uuid)
}

fn pack_preview_from_dir(
    dir: &Path,
    target_type: &ImportTargetType,
    preferred_lang: Option<&str>,
) -> Result<PackagePreview> {
    let manifest_path = dir.join("manifest.json");
    let content = fs::read_to_string(&manifest_path)?;
    let clean = strip_json_comments(content.trim_start_matches('\u{feff}'));
    let mut manifest: PartialManifest = serde_json::from_str(&clean)?;

    let detected_type = if *target_type == ImportTargetType::Unknown {
        detect_type_from_manifest(&manifest)
    } else {
        target_type.clone()
    };

    let mut name = dir.file_name().unwrap().to_string_lossy().to_string();
    let mut description = "".to_string();
    let mut version_str = None;
    let mut valid = true;
    let mut invalid_reason: Option<String> = None;

    use crate::core::minecraft::resource_packs::load_lang_map_for_pack;
    let lang = preferred_lang
        .map(normalize_lang_code)
        .unwrap_or_else(|| "zh-CN".to_string());
    if let Some(lang_map) = load_lang_map_for_pack(dir, &lang) {
        if let Some(header) = manifest.header.as_mut() {
            if let Some(n) = &header.name {
                name = lang_map.get(n).cloned().unwrap_or_else(|| n.clone());
                header.name = Some(name.clone());
            }
            if let Some(d) = &header.description {
                description = lang_map.get(d).cloned().unwrap_or_else(|| d.clone());
                header.description = Some(description.clone());
            }
        }
    } else {
        if let Some(header) = &manifest.header {
            name = header.name.clone().unwrap_or(name);
            description = header.description.clone().unwrap_or_default();
        }
    }

    if let Some(header) = &manifest.header {
        if let Some(v) = &header.version {
            version_str = Some(version_to_string(v));
        }
        if header.uuid.is_none() && !matches!(detected_type, ImportTargetType::World) {
            valid = false;
            invalid_reason = Some("manifest.header.uuid 缺失".to_string());
        }
    } else {
        valid = false;
        invalid_reason = Some("manifest.header 缺失".to_string());
    }

    let icon_candidates: Vec<&str> = if detected_type == ImportTargetType::WorldTemplate {
        vec![
            "world_icon.jpeg",
            "world_icon.jpg",
            "world_icon.png",
            "pack_icon.png",
            "pack_icon.jpg",
            "pack_icon.jpeg",
        ]
    } else {
        vec!["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"]
    };

    let mut icon = None;
    for icon_name in icon_candidates {
        let icon_path = dir.join(icon_name);
        if icon_path.exists() {
            let buf = fs::read(icon_path)?;
            let mime = if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
                "image/jpeg"
            } else {
                "image/png"
            };
            icon = Some(PreviewIconData {
                format: image_format_from_mime(mime),
                bytes: Arc::new(buf),
            });
            break;
        }
    }

    let size = dir_size(dir).unwrap_or(0);

    Ok(PackagePreview {
        name,
        description,
        icon,
        kind: detected_type.label_key().to_string(),
        version: version_str,
        size,
        manifest: Some(manifest),
        sub_packs: None, // [新增] 默认为 None
        world_pack_references: None,
        world_versions: if detected_type == ImportTargetType::WorldTemplate {
            WorldVersions::read(&dir.join("level.dat")).1
        } else {
            WorldVersions::default()
        },
        valid,
        invalid_reason,
    })
}

// [修改] Windows 文件夹名规范化 + 长度限制
fn sanitize_filename(name: &str) -> String {
    const MAX_LEN: usize = 80;
    const INVALID: [char; 9] = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() || INVALID.contains(&c) {
            out.push('_');
        } else {
            out.push(c);
        }
    }

    // 去除首尾空格/点，避免 Windows 不允许的结尾
    let trimmed = out.trim().trim_end_matches('.');
    let mut out = trimmed.to_string();

    // 限制长度
    if out.chars().count() > MAX_LEN {
        out = out.chars().take(MAX_LEN).collect();
        out = out.trim().trim_end_matches('.').to_string();
    }

    // 处理保留设备名
    let upper = out.to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if reserved.contains(&upper.as_str()) {
        out = format!("{}_pack", out);
    }

    if out.is_empty() {
        "Imported_Pack".to_string()
    } else {
        out
    }
}

fn pack_folder_name(uuid: &str) -> String {
    let clean = uuid.trim();
    if clean.is_empty() {
        "pack_".to_string()
    } else {
        format!("pack_{}", clean)
    }
}

// [新增] 去除 Minecraft 格式化代码 (§x)
fn strip_minecraft_formatting(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '§' {
            // 跳过下一个字符
            chars.next();
        } else {
            output.push(c);
        }
    }
    output
}

fn strip_json_comments(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while let Some(c) = chars.next() {
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
                output.push(c);
            }
            continue;
        }
        if in_block_comment {
            if c == '*' {
                if let Some('/') = chars.peek() {
                    chars.next();
                    in_block_comment = false;
                }
            }
            continue;
        }
        if in_string {
            output.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    output.push(n);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            output.push(c);
            continue;
        }
        if c == '/' {
            if let Some(&next) = chars.peek() {
                if next == '/' {
                    chars.next();
                    in_line_comment = true;
                    continue;
                } else if next == '*' {
                    chars.next();
                    in_block_comment = true;
                    continue;
                }
            }
        }
        output.push(c);
    }
    output
}

fn read_zip_text_case_insensitive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    target_path: &str,
) -> Option<String> {
    let target = target_path.replace('\\', "/").to_ascii_lowercase();
    for i in 0..archive.len() {
        if !entries::name_matches(archive, i, |name| entries::path_eq(name, &target)) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.replace('\\', "/").to_ascii_lowercase();
            if name == target {
                let mut buf = Vec::new();
                if file.read_to_end(&mut buf).is_ok() {
                    if let Some(s) = decode_text_bytes(buf) {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

fn read_zip_text_by_name<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    path: &str,
) -> Option<String> {
    let mut file = archive.by_name(path).ok()?;
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_ok() {
        return decode_text_bytes(buf);
    }
    None
}

fn read_lang_map_for_prefix<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
    preferred_lang: Option<&str>,
) -> HashMap<String, String> {
    let mut lang_map = HashMap::new();

    let mut preferred: Vec<String> = Vec::new();
    if let Some(lang) = preferred_lang {
        let norm = normalize_lang_code(lang);
        preferred.push(norm.clone());
        if lang.contains('-') {
            preferred.push(lang.to_string());
            preferred.push(lang.replace('-', "_"));
        }
        if lang.contains('_') {
            preferred.push(lang.replace('_', "-"));
        }
    }

    let mut from_languages_json: Vec<String> = Vec::new();
    let candidates = [
        format!("{}texts/languages.json", root_prefix),
        format!("{}languages.json", root_prefix),
    ];
    for p in candidates {
        if let Some(content) = read_zip_text_case_insensitive(archive, &p) {
            if let Ok(list) = serde_json::from_str::<Vec<String>>(&content) {
                from_languages_json = list;
                break;
            }
        }
    }

    if !from_languages_json.is_empty() {
        for l in from_languages_json {
            if !preferred.iter().any(|p| p.eq_ignore_ascii_case(&l)) {
                preferred.push(l);
            }
        }
    }

    if preferred.is_empty() {
        preferred = vec!["zh-CN".into(), "zh-TW".into(), "en-US".into()];
    }

    for lang in &preferred {
        let mut variants: Vec<String> = Vec::new();
        variants.push(lang.to_string());
        variants.push(normalize_lang_code(lang));
        variants.push(lang.replace('_', "-"));
        variants.push(lang.replace('-', "_"));
        variants.sort();
        variants.dedup();

        for v in &variants {
            let rel = format!("texts/{}.lang", v);
            let target_path = format!("{}{}", root_prefix, rel);
            let alt_path = target_path.replace('/', "\\");

            let mut found_content = read_zip_text_case_insensitive(archive, &target_path);
            if found_content.is_none() {
                found_content = read_zip_text_case_insensitive(archive, &alt_path);
            }
            if found_content.is_none() {
                let rel2 = format!("{}.lang", v);
                let target2 = format!("{}{}", root_prefix, rel2);
                let alt2 = target2.replace('/', "\\");
                found_content = read_zip_text_case_insensitive(archive, &target2)
                    .or_else(|| read_zip_text_case_insensitive(archive, &alt2));
            }

            if let Some(content) = found_content {
                lang_map = parse_lang_config(&content);
                if !lang_map.is_empty() {
                    return lang_map;
                }
            }
        }
    }

    // fallback: any .lang under texts/
    if let Some(content) = find_any_lang_in_texts(archive, root_prefix) {
        lang_map = parse_lang_config(&content);
    }

    if lang_map.is_empty() && !root_prefix.is_empty() {
        return read_lang_map_for_prefix(archive, "", preferred_lang);
    }

    lang_map
}

fn decode_text_bytes(bytes: Vec<u8>) -> Option<String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some(String::from_utf8_lossy(&bytes[3..]).to_string());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let utf16: Vec<u16> = bytes[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&utf16).ok();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let utf16: Vec<u16> = bytes[2..]
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&utf16).ok();
    }
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return Some(text),
        Err(error) => error.into_bytes(),
    };
    if bytes.len() % 2 == 0 {
        let utf16: Vec<u16> = bytes
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if let Ok(s) = String::from_utf16(&utf16) {
            return Some(s);
        }
    }
    None
}

fn filter_packs_excluding_template(packs: &[PackEntry]) -> Vec<PackEntry> {
    let template_roots: Vec<String> = packs
        .iter()
        .filter(|p| p.pack_type == ImportTargetType::WorldTemplate)
        .map(|p| p.root.clone())
        .collect();

    if template_roots.is_empty() {
        return packs.to_vec();
    }

    packs
        .iter()
        .filter(|p| {
            template_roots.iter().all(|root| {
                let normalized = p.root.replace('\\', "/").to_lowercase();
                let prefix = root.replace('\\', "/").to_lowercase();
                if normalized.starts_with(&format!("{}/resource_packs", prefix)) {
                    return false;
                }
                if normalized.starts_with(&format!("{}/behavior_packs", prefix)) {
                    return false;
                }
                true
            })
        })
        .cloned()
        .collect()
}

fn read_zip_bytes_case_insensitive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    target_path: &str,
) -> Option<Vec<u8>> {
    let target = target_path.replace('\\', "/").to_ascii_lowercase();
    for i in 0..archive.len() {
        if !entries::name_matches(archive, i, |name| entries::path_eq(name, &target)) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.replace('\\', "/").to_ascii_lowercase();
            if name == target {
                let mut buf = Vec::new();
                if file.read_to_end(&mut buf).is_ok() {
                    return Some(buf);
                }
            }
        }
    }
    None
}

fn find_world_icon_under_root<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
) -> Option<Vec<u8>> {
    let root = normalize_root_key(root_prefix);
    let exts = ["world_icon.jpeg", "world_icon.jpg", "world_icon.png"];

    for ext in &exts {
        let direct = format!("{}{}", root, ext);
        if let Some(buf) = read_zip_bytes_case_insensitive(archive, &direct) {
            return Some(buf);
        }
    }

    for i in 0..archive.len() {
        if !entries::name_matches(archive, i, |name| {
            let name = name.replace('\\', "/").to_ascii_lowercase();
            (root.is_empty() || name.starts_with(&root))
                && exts.iter().any(|ext| name.ends_with(ext))
        }) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            if file.is_dir() {
                continue;
            }
            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.replace('\\', "/").to_ascii_lowercase();
            if !root.is_empty() && !name.starts_with(&root) {
                continue;
            }
            if exts.iter().any(|ext| name.ends_with(ext)) {
                let mut buf = Vec::new();
                if file.read_to_end(&mut buf).is_ok() {
                    return Some(buf);
                }
            }
        }
    }
    None
}

fn find_world_icon_near_manifest<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    manifest_path: &str,
) -> Option<Vec<u8>> {
    let parent = Path::new(manifest_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let root = normalize_root_key(&parent);
    if let Some(buf) = find_world_icon_under_root(archive, &root) {
        return Some(buf);
    }

    // Fallback: search anywhere in archive
    let exts = ["world_icon.jpeg", "world_icon.jpg", "world_icon.png"];
    for i in 0..archive.len() {
        if !entries::name_matches(archive, i, |name| {
            let name = name.replace('\\', "/").to_ascii_lowercase();
            exts.iter().any(|ext| name.ends_with(ext))
        }) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            if file.is_dir() {
                continue;
            }
            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.replace('\\', "/").to_ascii_lowercase();
            if exts.iter().any(|ext| name.ends_with(ext)) {
                let mut buf = Vec::new();
                if file.read_to_end(&mut buf).is_ok() {
                    return Some(buf);
                }
            }
        }
    }
    None
}

fn find_any_lang_in_texts<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
) -> Option<String> {
    let prefer = ["zh-cn.lang", "zh-tw.lang", "en-us.lang"];
    let base = format!("{}texts/", root_prefix)
        .replace('\\', "/")
        .to_ascii_lowercase();

    for p in &prefer {
        let target = format!("{}{}", base, p);
        let alt = target.replace('-', "_");
        let mut content = read_zip_text_case_insensitive(archive, &target);
        if content.is_none() {
            content = read_zip_text_case_insensitive(archive, &alt);
        }
        if let Some(content) = content {
            if !content.is_empty() {
                return Some(content);
            }
        }
    }

    for i in 0..archive.len() {
        if !entries::name_matches(archive, i, |name| {
            let name = name.replace('\\', "/").to_ascii_lowercase();
            name.starts_with(&base) && name.ends_with(".lang")
        }) {
            continue;
        }
        if let Ok(mut file) = archive.by_index(i) {
            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.replace('\\', "/").to_ascii_lowercase();
            if name.starts_with(&base) && name.ends_with(".lang") {
                let mut buf = Vec::new();
                if file.read_to_end(&mut buf).is_ok() {
                    if let Some(s) = decode_text_bytes(buf) {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

fn pack_preview_from_zip<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    pack: &PackEntry,
    preferred_lang: Option<&str>,
) -> Result<PackagePreview> {
    let root_prefix = pack.root.clone();
    let mut name = pack
        .manifest
        .header
        .as_ref()
        .and_then(|h| h.name.clone())
        .unwrap_or_else(|| "Imported_Pack".to_string());
    let mut description = pack
        .manifest
        .header
        .as_ref()
        .and_then(|h| h.description.clone())
        .unwrap_or_default();
    let mut version_str = None;
    let mut manifest = pack.manifest.clone();
    let mut valid = true;
    let mut invalid_reason: Option<String> = None;

    // i18n
    let lang_map = read_lang_map_for_prefix(archive, &root_prefix, preferred_lang);

    if let Some(header) = manifest.header.as_mut() {
        if let Some(n) = &header.name {
            name = lang_map.get(n).cloned().unwrap_or_else(|| n.clone());
            header.name = Some(name.clone());
        }
        if let Some(d) = &header.description {
            description = lang_map.get(d).cloned().unwrap_or_else(|| d.clone());
            header.description = Some(description.clone());
        }
        if let Some(v) = &header.version {
            version_str = Some(version_to_string(v));
        }
        if header.uuid.is_none() {
            valid = false;
            invalid_reason = Some("manifest.header.uuid 缺失".to_string());
        }
    } else {
        valid = false;
        invalid_reason = Some("manifest.header 缺失".to_string());
    }

    // icon
    let icon_candidates: Vec<&str> = if pack.pack_type == ImportTargetType::WorldTemplate {
        vec!["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"]
    } else {
        vec!["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"]
    };
    let mut icon = None;
    if pack.pack_type == ImportTargetType::WorldTemplate {
        if let Some(buf) = find_world_icon_under_root(archive, &root_prefix)
            .or_else(|| find_world_icon_near_manifest(archive, &pack.manifest_path))
        {
            let mime = if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
                "image/jpeg"
            } else {
                "image/png"
            };
            icon = Some(PreviewIconData {
                format: image_format_from_mime(mime),
                bytes: Arc::new(buf),
            });
        }
    }
    for icon_name in icon_candidates {
        if icon.is_some() {
            break;
        }
        let target_path = format!("{}{}", root_prefix, icon_name);
        if let Ok(mut f) = archive.by_name(&target_path) {
            let mut buf = Vec::new();
            if f.read_to_end(&mut buf).is_ok() {
                let mime = if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
                    "image/jpeg"
                } else {
                    "image/png"
                };
                icon = Some(PreviewIconData {
                    format: image_format_from_mime(mime),
                    bytes: Arc::new(buf),
                });
                break;
            }
        }
        if icon.is_some() {
            break;
        }
        if let Some(buf) = read_zip_bytes_case_insensitive(archive, &target_path) {
            let mime = if buf.starts_with(&[0xFF, 0xD8, 0xFF]) {
                "image/jpeg"
            } else {
                "image/png"
            };
            icon = Some(PreviewIconData {
                format: image_format_from_mime(mime),
                bytes: Arc::new(buf),
            });
            break;
        }
    }

    Ok(PackagePreview {
        name,
        description,
        icon,
        kind: pack.pack_type.label_key().to_string(),
        version: version_str,
        size: 0,
        manifest: Some(manifest),
        sub_packs: None,
        world_pack_references: None,
        world_versions: if pack.pack_type == ImportTargetType::WorldTemplate {
            WorldVersions::from_zip(archive, &root_prefix).1
        } else {
            WorldVersions::default()
        },
        valid,
        invalid_reason,
    })
}

fn world_preview_from_zip<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root_prefix: &str,
) -> Result<PackagePreview> {
    let mut name = root_prefix.trim_end_matches('/').to_string();
    let description = "".to_string();
    let mut icon = None;
    let mut icon_found = false;
    let mut icon_decode = false;

    debug!("Read world zip preview: root={}", root_prefix);

    let (level_name, world_versions) = WorldVersions::from_zip(archive, root_prefix);
    if let Some(level_name) = level_name {
        name = level_name;
    }

    if name.is_empty() {
        let level_name_path = format!("{}levelname.txt", root_prefix);
        if let Some(level_name) = read_zip_text_case_insensitive(archive, &level_name_path) {
            let trimmed = level_name.trim();
            if !trimmed.is_empty() {
                name = trimmed.to_string();
            }
        }
    }

    if let Some(buf) = find_world_icon_under_root(archive, root_prefix) {
        icon_found = true;
        match normalize_preview_icon(buf) {
            Ok((normalized_icon, width, height)) => {
                icon_decode = true;
                info!(
                    "World preview icon normalized: world_root={} width={} height={} bytes={}",
                    root_prefix,
                    width,
                    height,
                    normalized_icon.bytes.len()
                );
                icon = Some(normalized_icon);
            }
            Err(error) => {
                warn!(
                    "World preview icon decode failed: world_root={} error={error:?}",
                    root_prefix
                );
            }
        }
    }

    let world_pack_references = world_pack_references_from_zip(archive, root_prefix);
    info!(
        "World preview summary: world_root={} icon_found={} icon_decode={}",
        root_prefix, icon_found, icon_decode
    );
    debug!(
        "World zip preview resolved: root={}, name={}, icon={}, refs={}",
        root_prefix,
        name,
        icon.is_some(),
        world_pack_references.len()
    );

    Ok(PackagePreview {
        name,
        description,
        icon,
        kind: ImportTargetType::World.label_key().to_string(),
        version: None,
        size: 0,
        manifest: None,
        sub_packs: None,
        world_pack_references: (!world_pack_references.is_empty()).then_some(world_pack_references),
        world_versions,
        valid: true,
        invalid_reason: None,
    })
}

pub fn archive_optimized(
    file_path: &Path,
    options: &GamePathOptions,
    overwrite: bool,
) -> Result<()> {
    let file = File::open(file_path)?;
    let mut archive = ZipArchive::new(file)?;

    let scan = scan_archive(&mut archive)?;

    // World
    if resolve_world_archive_primary(&scan).is_some() || is_world_archive(&scan) {
        let dest = resolve_target_parent(options, "minecraftWorlds", false)
            .ok_or_else(|| anyhow::anyhow!("World path not found"))?
            .join(file_path.file_stem().unwrap());

        extract_pack_root(&mut archive, "", &dest)?;
        return Ok(());
    }

    let groups = group_packs(&scan);

    for (pack_type, packs) in groups {
        let dir_name = pack_type.directory_name();
        let is_shared = is_shared_pack_type(&pack_type);

        let parent = resolve_target_parent(options, dir_name, is_shared)
            .ok_or_else(|| anyhow::anyhow!("Target dir not found"))?;

        for pack in packs {
            let name = pack
                .manifest
                .header
                .as_ref()
                .and_then(|h| h.name.clone())
                .unwrap_or_else(|| "Imported_Pack".into());
            let pack_uuid = pack.manifest.header.as_ref().and_then(|h| h.uuid.clone());
            if pack_uuid.is_none() {
                return Err(anyhow::anyhow!("manifest.header.uuid 缺失，无法导入"));
            }

            let folder_name = match &pack_uuid {
                Some(uuid) => pack_folder_name(uuid),
                None => sanitize_filename(&strip_minecraft_formatting(&name)),
            };
            let dest = parent.join(&folder_name);

            if dest.exists() && !overwrite {
                return Err(anyhow::anyhow!("Pack exists: {}", folder_name));
            }

            extract_pack_root(&mut archive, &pack.root, &dest)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bedrock_nbt::NbtTag;
    use bedrock_world::LevelDatDocument;
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn compound_import_prompts_before_writing_and_never_installs_the_nested_older_copy() -> Result<()> {
        use crate::core::minecraft::paths::{BuildType, Edition};
        const BP: &str = "9c49a642-c83e-477b-825a-bd27e3249ac6";
        const RP: &str = "c62bb4f5-d44c-401e-af4d-77b74585e030";
        let fixture = tempfile::tempdir()?;
        let instance = fixture.path().join("isolated-instance");
        fs::create_dir(&instance)?;
        let options = GamePathOptions {
            build_type: BuildType::Gdk,
            edition: Edition::Preview,
            version_name: instance.to_string_lossy().into_owned(),
            enable_isolation: true,
            user_id: None,
            allow_shared_fallback: false,
        };
        let target = resolve_target_parent(&options, "behavior_packs", true).unwrap();
        assert!(target.starts_with(&instance), "never use real game data for the fixture");
        let installed_bp = target.join(pack_folder_name(BP));
        fs::create_dir_all(&installed_bp)?;

        fn manifest(name: &str, id: &str, kind: &str, patch: u32) -> Vec<u8> {
            serde_json::to_vec(&serde_json::json!({
                "format_version": 2,
                "header": { "name": name, "uuid": id, "version": [1, 2, patch] },
                "modules": [{"type": kind}],
            })).unwrap()
        }
        fn nested(folder: &str, raw: &[u8]) -> Result<Vec<u8>> {
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(format!("{folder}/manifest.json"), SimpleFileOptions::default())?;
            zip.write_all(raw)?;
            Ok(zip.finish()?.into_inner())
        }

        let old_bp = manifest("Behavior old", BP, "data", 1);
        let new_bp = manifest("Behavior new", BP, "data", 2);
        let resources = manifest("Companion resources", RP, "resources", 1);
        fs::write(installed_bp.join("manifest.json"), &old_bp)?;
        let rp_parent = resolve_target_parent(&options, "resource_packs", true).unwrap();
        assert!(rp_parent.starts_with(&instance));
        let installed_rp = rp_parent.join(pack_folder_name(RP));

        let archive_path = fixture.path().join("explorer.mcaddon");
        let mut zip = ZipWriter::new(File::create(&archive_path)?);
        zip.start_file("BP/manifest.json", SimpleFileOptions::default())?;
        zip.write_all(&new_bp)?;
        zip.start_file("old-behavior.mcpack", SimpleFileOptions::default())?;
        zip.write_all(&nested("BP", &old_bp)?)?;
        zip.start_file("companion.mcpack", SimpleFileOptions::default())?;
        zip.write_all(&nested("RP", &resources)?)?;
        zip.finish()?;

        let preview = inspect_archive(&archive_path, None)?;
        let children = preview.sub_packs.unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].version.as_deref(), Some("1.2.2"));
        let check = check_import_file(&archive_path, &options)?;
        assert_eq!(check.conflict_type.as_deref(), Some("uuid_match"));
        assert_eq!(check.related_conflicts.len(), 1);
        assert_eq!(check.related_conflicts[0].message, "1.2.1 → 1.2.2");
        assert_eq!(fs::read(installed_bp.join("manifest.json"))?, old_bp);
        assert!(!installed_rp.exists(), "preflight must not install the non-conflicting child");

        let mut installed = Vec::new();
        assert!(process_single_archive(&archive_path, &options, false, &mut installed).is_err());
        assert!(installed.is_empty());
        assert_eq!(fs::read(installed_bp.join("manifest.json"))?, old_bp);
        assert!(!installed_rp.exists(), "unconfirmed conflict must block before writing any child");

        process_single_archive(&archive_path, &options, true, &mut installed)?;
        assert_eq!(installed.len(), 2);
        assert_eq!(fs::read(installed_bp.join("manifest.json"))?, new_bp);
        assert_eq!(fs::read(installed_rp.join("manifest.json"))?, resources);
        Ok(())
    }

    fn write_cape_pack_archive(path: &Path, extension_type: &str) -> Result<()> {
        let cape = RgbaImage::from_pixel(64, 32, Rgba([0, 200, 0, 255]));
        let mut png = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(cape).write_to(&mut png, ImageFormat::Png)?;
        let mut zip = ZipWriter::new(File::create(path)?);
        let options = SimpleFileOptions::default();
        zip.start_file("manifest.json", options)?;
        zip.write_all(
            format!(
                r#"{{"format_version":1,"header":{{"name":"Sulfur","uuid":"331ea693-4c4a-51a8-9f34-4740c19d8d5b","version":[1,0,2]}},"modules":[{{"type":"{extension_type}","uuid":"dff5d29a-022b-56f6-b3d9-409b90fac32a","version":[1,0,2]}}]}}"#
            )
            .as_bytes(),
        )?;
        zip.start_file("cape.json", options)?;
        zip.write_all(
            br#"{"localization_name":"sulfur","capes":[{"localization_name":"face","texture":"cape.png"}]}"#,
        )?;
        zip.start_file("cape.png", options)?;
        zip.write_all(png.get_ref())?;
        zip.finish()?;
        Ok(())
    }

    #[test]
    fn mccapes_and_cape_pack_zips_inspect_as_cape_packs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, extension_type) in [("sulfur.mccapes", "cape_pack"), ("sulfur.zip", "cape_pack")]
        {
            let path = dir.path().join(name);
            write_cape_pack_archive(&path, extension_type)?;
            let preview = inspect_archive(&path, Some("en_US"))?;
            assert_eq!(preview.kind, ImportTargetType::CapePack.label_key());
            assert_eq!(preview.name, "Sulfur");
            assert!(preview.valid);
        }
        Ok(())
    }

    #[test]
    fn world_archive_inspection_reads_level_dat_and_embedded_pack_requirements() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("world.mcworld");
        let mut zip = ZipWriter::new(File::create(&path)?);
        let options = SimpleFileOptions::default();
        let version = |parts: [i32; 5]| NbtTag::List(parts.into_iter().map(NbtTag::Int).collect());
        let root = NbtTag::Compound(indexmap::IndexMap::from([
            (
                "LevelName".to_string(),
                NbtTag::String("Test World".to_string()),
            ),
            (
                "lastOpenedWithVersion".to_string(),
                version([1, 26, 65, 1, 0]),
            ),
            (
                "MinimumCompatibleClientVersion".to_string(),
                version([1, 26, 60, 0, 0]),
            ),
        ]));
        zip.start_file("world/level.dat", options)?;
        zip.write_all(&bedrock_world::level::encode(&LevelDatDocument::new(
            10, root,
        ))?)?;
        zip.start_file("world/behavior_packs/demo/manifest.json", options)?;
        zip.write_all(br#"{"format_version":2,"header":{"name":"Demo","uuid":"f7fecf88-9938-d80a-fd99-65a825564e85","version":[2,0,0],"min_engine_version":"1.26.70"},"modules":[{"type":"data"}]}"#)?;
        zip.finish()?;

        let preview = inspect_archive(&path, None)?;
        assert_eq!(preview.name, "Test World");
        let mut requirements = compatibility::Requirements::default();
        requirements.include(&preview);
        assert_eq!(
            requirements.last_opened.map(|v| v.to_string()).as_deref(),
            Some("1.26.65.1")
        );
        assert_eq!(
            requirements
                .minimum_client
                .map(|v| v.to_string())
                .as_deref(),
            Some("1.26.60")
        );
        assert_eq!(
            requirements
                .minimum_engine
                .map(|v| v.to_string())
                .as_deref(),
            Some("1.26.70")
        );
        Ok(())
    }
}
