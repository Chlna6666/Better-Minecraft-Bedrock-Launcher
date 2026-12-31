use anyhow::{Context as _, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tracing::{debug, warn};

use crate::core::minecraft::paths::{GameDataRoot, GameTargetDir};
use crate::core::minecraft::resource_packs::{Header, Module, load_lang_map_for_pack};
use crate::core::minecraft::skin_pack_preview::{ArmModel, generate};

mod fallback;
pub(crate) mod pose;

const PARALLEL_SKIN_PREVIEW_THRESHOLD: usize = 12;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SkinsJson {
    pub serialize_name: Option<String>,
    pub localization_name: Option<String>,
    #[serde(default)]
    pub skins: Vec<SkinJsonEntry>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SkinJsonEntry {
    pub localization_name: Option<String>,
    pub geometry: Option<String>,
    pub texture: Option<String>,
    #[serde(rename = "type")]
    pub skin_type: Option<String>,
    #[serde(default)]
    pub cape: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SkinPackManifest {
    pub format_version: Option<u32>,
    pub header: Option<Header>,
    pub modules: Option<Vec<Module>>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct McSkinPackSkinInfo {
    pub display_name: String,
    pub localization_name: Option<String>,
    pub full_texture_path: Option<String>,
    pub preview_path: Option<String>,
    pub model_label: String,
    pub geometry_path: Option<String>,
    pub geometry_identifier: Option<String>,
    pub base_pose_animation: Option<String>,
}

impl McSkinPackSkinInfo {
    pub fn full_texture_path(&self) -> Option<&str> {
        self.full_texture_path.as_deref()
    }
}

#[derive(Debug, Clone)]
pub struct McSkinPackInfo {
    pub folder_name: String,
    pub folder_path: String,
    pub display_name: String,
    pub description: Option<String>,
    pub version: Option<String>,
    pub icon_path: Option<String>,
    pub preview_path: Option<String>,
    pub first_full_skin_texture_path: Option<String>,
    pub skin_count: usize,
    pub slim_skin_count: usize,
    pub source: Option<String>,
    pub edition: Option<String>,
    pub source_root: Option<String>,
    pub gdk_user: Option<String>,
    pub skins: Vec<McSkinPackSkinInfo>,
}

impl McSkinPackInfo {
    pub fn first_full_skin_texture_path(&self) -> Option<&str> {
        self.first_full_skin_texture_path.as_deref().or_else(|| {
            self.skins
                .iter()
                .find_map(McSkinPackSkinInfo::full_texture_path)
        })
    }
}

pub(crate) fn read_skin_packs_standard(
    lang: &str,
    root: &GameDataRoot,
    user: Option<&str>,
) -> Result<Vec<McSkinPackInfo>> {
    let pack_roots = root.scan_dirs(GameTargetDir::SkinPacks, user);
    if pack_roots.is_empty() {
        return Ok(Vec::new());
    }

    let mut pack_folders = Vec::new();
    for root in pack_roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pack_folders.push((path, root.clone()));
            }
        }
    }

    let results = pack_folders
        .into_par_iter()
        .filter_map(|(folder_path, base_path)| {
            match read_skin_pack_folder(&folder_path, &base_path, lang, root) {
                Ok(pack) => pack,
                Err(error) => {
                    warn!("Skipping invalid skin pack: {error:#}");
                    None
                }
            }
        })
        .collect::<Vec<_>>();

    debug!("Finished reading skin_packs ({})", results.len());
    Ok(results)
}

pub(crate) fn read_skin_pack_folder(
    folder_path: &Path,
    base_path: &Path,
    lang: &str,
    root: &GameDataRoot,
) -> Result<Option<McSkinPackInfo>> {
    let Some(mut manifest_value) = read_manifest(folder_path)? else {
        return Ok(None);
    };
    let folder_name = folder_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("skin_pack")
        .to_string();
    let skins_path = folder_path.join("skins.json");
    let manifest_parsed = serde_json::from_value::<SkinPackManifest>(manifest_value.clone()).ok();
    let skins_json = match read_optional_text(&skins_path).and_then(|raw| {
        raw.filter(|text| !text.trim_start_matches('\u{feff}').trim().is_empty())
            .map(|text| parse_skins_json(&text, &skins_path))
            .transpose()
    }) {
        Ok(skins) => skins.unwrap_or_else(empty_skins_json),
        Err(error) => {
            debug!("Using PNG fallback: {error:#}");
            empty_skins_json()
        }
    };

    let lang_map = load_lang_map_for_pack(folder_path, lang).unwrap_or_default();
    localize_manifest_header(&mut manifest_value, &lang_map);

    let manifest_header = manifest_parsed
        .as_ref()
        .and_then(|manifest| manifest.header.as_ref());
    let display_name = pack_display_name(
        &skins_json,
        manifest_header,
        &manifest_value,
        &lang_map,
        &folder_name,
    );
    let description = manifest_header.and_then(|_| {
        manifest_value
            .get("header")?
            .get("description")?
            .as_str()
            .map(ToString::to_string)
    });
    let version = manifest_header.and_then(|header| version_label(header.version.as_deref()));
    let icon_path = first_existing_file(
        folder_path,
        &["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"],
    );
    let mut skins = skin_infos_from_json(folder_path, &skins_json, &lang_map);
    if skins.is_empty() {
        skins = fallback::skin_infos_from_pngs(folder_path);
    }
    let first_skin = skins.iter().find(|skin| skin.full_texture_path.is_some());
    let first_full_skin_texture_path = first_skin.and_then(|skin| skin.full_texture_path.clone());
    let preview_path = first_skin.and_then(|skin| skin.preview_path.clone());
    let slim_skin_count = skins
        .iter()
        .filter(|skin| skin.model_label.eq_ignore_ascii_case("Alex"))
        .count();

    Ok(Some(McSkinPackInfo {
        folder_name,
        folder_path: folder_path.to_string_lossy().to_string(),
        display_name,
        description,
        version,
        icon_path,
        preview_path,
        first_full_skin_texture_path,
        skin_count: skins.len(),
        slim_skin_count,
        source: Some(format!("{:?}", root.build_type)),
        edition: Some(format!("{:?}", root.edition)),
        source_root: Some(base_path.to_string_lossy().to_string()),
        gdk_user: gdk_user_from_base_path(base_path),
        skins,
    }))
}

fn skin_infos_from_json(
    folder_path: &Path,
    skins_json: &SkinsJson,
    lang_map: &HashMap<String, String>,
) -> Vec<McSkinPackSkinInfo> {
    if skins_json.skins.len() < PARALLEL_SKIN_PREVIEW_THRESHOLD {
        return skins_json
            .skins
            .iter()
            .map(|skin| skin_info_from_json(folder_path, skins_json, skin, lang_map))
            .collect();
    }

    skins_json
        .skins
        .par_iter()
        .map(|skin| skin_info_from_json(folder_path, skins_json, skin, lang_map))
        .collect()
}

fn parse_skins_json(raw: &str, skins_path: &Path) -> Result<SkinsJson> {
    serde_json::from_str(&normalize_json(raw))
        .with_context(|| format!("解析 skins.json 失败: {}", skins_path.display()))
}

fn empty_skins_json() -> SkinsJson {
    SkinsJson {
        serialize_name: None,
        localization_name: None,
        skins: Vec::new(),
    }
}

fn skin_info_from_json(
    folder_path: &Path,
    skins_json: &SkinsJson,
    skin: &SkinJsonEntry,
    lang_map: &HashMap<String, String>,
) -> McSkinPackSkinInfo {
    let display_name = skin_display_name(skins_json, skin, lang_map);
    let texture_path = skin
        .texture
        .as_ref()
        .map(|texture| folder_path.join(texture))
        .filter(|path| path.is_file());
    let geometry_identifier = skin
        .geometry
        .as_deref()
        .map(str::trim)
        .filter(|geometry| !geometry.is_empty())
        .map(ToString::to_string);
    let geometry_path = geometry_identifier
        .as_ref()
        .and_then(|_| skin_geometry_path(folder_path));
    let (preview_path, model_label) =
        preview_info(texture_path.as_deref(), geometry_identifier.as_deref());

    McSkinPackSkinInfo {
        display_name,
        localization_name: skin.localization_name.clone(),
        full_texture_path: texture_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        preview_path,
        model_label,
        geometry_path,
        geometry_identifier,
        base_pose_animation: skin.extra.get("animations")
            .and_then(|a| a.get("humanoid_base_pose")).and_then(Value::as_str)
            .filter(|id| id.len() <= 256 && id.starts_with("animation."))
            .map(str::to_owned),
    }
}

fn pack_display_name(
    skins_json: &SkinsJson,
    manifest_header: Option<&Header>,
    manifest_value: &Value,
    lang_map: &HashMap<String, String>,
    folder_name: &str,
) -> String {
    manifest_value
        .get("header")
        .and_then(|header| header.get("name"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            skins_json
                .localization_name
                .as_deref()
                .and_then(|name| lang_map.get(&format!("skinpack.{name}")).cloned())
        })
        .or_else(|| manifest_header.and_then(|header| header.name.clone()))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| folder_name.to_string())
}

fn skin_display_name(
    skins_json: &SkinsJson,
    skin: &SkinJsonEntry,
    lang_map: &HashMap<String, String>,
) -> String {
    let pack_name = skins_json.localization_name.as_deref();
    let skin_name = skin.localization_name.as_deref();

    pack_name
        .zip(skin_name)
        .and_then(|(pack, skin)| lang_map.get(&format!("skin.{pack}.{skin}")).cloned())
        .or_else(|| skin_name.and_then(|skin| lang_map.get(&format!("skin.{skin}")).cloned()))
        .or_else(|| skin_name.map(ToString::to_string))
        .unwrap_or_else(|| "Skin".to_string())
}

/// Stock arm width is a fallback only. The preview still tries the authored
/// geometry first if the pack contains a matching rig.
fn preview_info(texture: Option<&Path>, geometry: Option<&str>) -> (Option<String>, String) {
    let declared = geometry.and_then(ArmModel::declared);
    if let Some(path) = texture {
        match generate(path, declared) {
            Ok((preview, model)) => {
                return (
                    Some(preview.to_string_lossy().into_owned()),
                    model.label().into(),
                );
            }
            Err(error) => warn!("generate skin preview failed {}: {error:#}", path.display()),
        }
    }
    (None, declared.unwrap_or_default().label().into())
}

fn skin_geometry_path(folder_path: &Path) -> Option<String> {
    let geometry_path = folder_path.join("geometry.json");
    geometry_path
        .is_file()
        .then(|| geometry_path.to_string_lossy().to_string())
}

fn version_label(version: Option<&[u32]>) -> Option<String> {
    let version = version?;
    (!version.is_empty()).then(|| {
        version
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(".")
    })
}

fn localize_manifest_header(manifest_value: &mut Value, lang_map: &HashMap<String, String>) {
    let Some(header) = manifest_value
        .get_mut("header")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };

    for key in ["name", "description"] {
        let Some(value) = header.get_mut(key) else {
            continue;
        };
        let Some(raw) = value.as_str() else {
            continue;
        };
        if let Some(translated) = lang_map.get(raw) {
            *value = Value::String(translated.clone());
        }
    }
}

fn first_existing_file(folder_path: &Path, file_names: &[&str]) -> Option<String> {
    file_names
        .iter()
        .map(|file_name| folder_path.join(file_name))
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().to_string())
}

/// Missing/blank manifests are normal when a pack is removed during discovery.
pub(crate) fn read_manifest(folder: &Path) -> Result<Option<Value>> {
    let path = folder.join("manifest.json");
    let Some(raw) = read_optional_text(&path)? else {
        return Ok(None);
    };
    let clean = normalize_json(&raw);
    if clean.trim().is_empty() {
        return Ok(None);
    }
    let manifest: Value = serde_json::from_str(&clean)
        .with_context(|| format!("解析皮肤包 manifest 失败: {}", path.display()))?;
    let fields = manifest
        .as_object()
        .with_context(|| format!("皮肤包 manifest 根节点不是对象: {}", path.display()))?;
    Ok((!fields.is_empty()).then_some(manifest))
}

fn read_optional_text(path: &Path) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(lossy_text(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("读取失败: {}", path.display())),
    }
}

fn lossy_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn gdk_user_from_base_path(base_path: &Path) -> Option<String> {
    base_path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|value| value.to_string_lossy().to_string())
}

pub(crate) fn parse_geometry(raw: &str) -> serde_json::Result<Value> {
    let raw = raw.trim_start_matches('\u{feff}');
    // Avoid copying large geometry files that already parse as standard JSON.
    if let Ok(root) = serde_json::from_str(raw) {
        return Ok(root);
    }
    let mut json = normalize_json(raw);
    match serde_json::from_str(&json) {
        // Some legacy packs close the last model but omit the enclosing object's brace.
        Err(error) if error.is_eof() && json.trim_end().ends_with('}') => {
            json.push('}');
            serde_json::from_str(&json).map_err(|_| error)
        }
        result => result,
    }
}

fn normalize_json(input: &str) -> String {
    let input = input.trim_start_matches('\u{feff}');
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while let Some(character) = chars.next() {
        if in_line_comment {
            if character == '\n' {
                in_line_comment = false;
                output.push(character);
            }
            continue;
        }
        if in_block_comment {
            if character == '*' && chars.peek().is_some_and(|next| *next == '/') {
                chars.next();
                in_block_comment = false;
            } else if character == '\n' {
                output.push(character);
            }
            continue;
        }
        if in_string {
            output.push(character);
            if character == '\\' {
                if let Some(next) = chars.next() {
                    output.push(next);
                }
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }

        if character == '"' {
            in_string = true;
            output.push(character);
            continue;
        }
        if character == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    chars.next();
                    in_line_comment = true;
                    continue;
                }
                Some('*') => {
                    chars.next();
                    output.push(' ');
                    in_block_comment = true;
                    continue;
                }
                _ => {}
            }
        }
        if matches!(character, ']' | '}')
            && let Some(prefix) = output.trim_end().strip_suffix(',')
            && !prefix.trim_end().ends_with(['[', '{', ','])
        {
            output.remove(prefix.len());
        }
        output.push(character);
    }

    output
}

#[cfg(test)]
mod tests;
