use std::collections::HashMap;

use serde::Deserialize;

use super::{
    AssetKind, AssetPlacement, PackageAsset, PackageInfo, PackageManifest, PackageScripts,
    PackageVariant, PlacementKind,
};

#[derive(Deserialize)]
struct Manifest {
    format: u32,
    id: String,
    version: String,
    #[serde(default)]
    info: PackageInfo,
    variants: HashMap<String, Vec<Entry>>,
}

#[derive(Deserialize)]
struct Entry {
    side: String,
    platform: String,
    #[serde(default)]
    deps: HashMap<String, String>,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    preserve: Vec<String>,
    #[serde(default)]
    purge: Vec<String>,
    #[serde(default)]
    hooks: PackageScripts,
}

#[derive(Deserialize)]
struct Asset {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    place: Vec<Place>,
}

#[derive(Deserialize)]
struct Place {
    src: String,
    dest: String,
}

pub(super) fn parse(body: &str) -> Result<PackageManifest, String> {
    let raw: Manifest = toml::from_str(body)
        .map_err(|error| format!("解析 Lip TOML 清单失败: {error}"))?;
    if raw.format != 4 {
        return Err(format!("不支持的 Lip TOML 格式: {}", raw.format));
    }
    let mut manifest = PackageManifest {
        format_version: raw.format,
        format_uuid: String::new(),
        source_commit: None,
        tooth: raw.id,
        version: raw.version,
        info: raw.info,
        variants: Vec::new(),
    };
    for (label, entries) in raw.variants {
        let mut matching = entries
            .into_iter()
            .filter(|entry| entry.side == "client" && entry.platform == "win-x64");
        let Some(entry) = matching.next() else {
            continue;
        };
        if matching.next().is_some() {
            return Err(format!("重复 Lip client/win-x64 变体: {label}"));
        }
        let assets = entry
            .assets
            .into_iter()
            .map(|asset| asset.convert(&manifest))
            .collect::<Result<Vec<_>, _>>()?;
        if assets.iter().filter(|asset| asset.kind == AssetKind::Mcmod).count() > 1 {
            return Err("Lip 变体包含多个 mcmod 资产".to_string());
        }
        let dependencies = entry
            .deps
            .into_iter()
            .map(|(id, range)| Ok((id, render(&range, &manifest)?)))
            .collect::<Result<HashMap<_, _>, String>>()?;
        let preserve_files = entry.preserve.into_iter()
            .map(|path| render(&path, &manifest).and_then(|path| {
                validate_path(&path)?;
                if path.is_empty() {
                    return Err("Lip preserve glob 不能为空".to_string());
                }
                crate::core::levilamina::archive::validate_glob(&path)?;
                Ok(path)
            }))
            .collect::<Result<Vec<_>, String>>()?;
        // Purge may include unowned game files. BMCBL only removes lock-owned files.
        if !entry.purge.is_empty() {
            tracing::warn!(package = %manifest.tooth, "忽略 Lip purge；仅清理 BMCBL 安装记录拥有的文件");
        }
        manifest.variants.push(PackageVariant {
            label,
            platform: entry.platform,
            dependencies,
            assets,
            preserve_files,
            scripts: entry.hooks,
            ..PackageVariant::default()
        });
    }
    manifest.validate()?;
    Ok(manifest)
}

impl Asset {
    fn convert(self, manifest: &PackageManifest) -> Result<PackageAsset, String> {
        let kind = match self.kind.as_str() {
            "self" => AssetKind::Self_,
            "zip" => AssetKind::Zip,
            "mcmod" => AssetKind::Mcmod,
            other => return Err(format!("不支持的 Lip v4 资产类型: {other}")),
        };
        if kind == AssetKind::Mcmod && !self.place.is_empty() {
            return Err("Lip mcmod 不允许指定 place".to_string());
        }
        let urls = self.urls.into_iter().map(|url| {
            let url = render(&url, manifest)?;
            if !url.starts_with("https://") {
                return Err(format!("Lip v4 资产必须使用 HTTPS: {url}"));
            }
            Ok(url)
        }).collect::<Result<Vec<_>, String>>()?;
        if kind != AssetKind::Self_ && urls.is_empty() {
            return Err("Lip v4 资产缺少 URL".to_string());
        }
        let placements = self.place.into_iter().map(|place| {
            let src = render(&place.src, manifest)?;
            let destination = render(&place.dest, manifest)?;
            validate_path(&src)?;
            validate_path(&destination)?;
            let kind = if src.contains(['*', '?', '[']) {
                crate::core::levilamina::archive::validate_glob(&src)?;
                PlacementKind::Glob
            } else if src.is_empty() || src.ends_with('/') {
                PlacementKind::Dir
            } else {
                PlacementKind::File
            };
            let directory = destination.is_empty() || destination.ends_with('/');
            if (kind != PlacementKind::File) != directory || destination.contains(['*', '?', '[']) {
                return Err(format!("无效 Lip place: {src} -> {destination}"));
            }
            Ok(AssetPlacement { kind, src, destination })
        }).collect::<Result<Vec<_>, String>>()?;
        Ok(PackageAsset { kind, urls, placements })
    }
}

fn render(value: &str, manifest: &PackageManifest) -> Result<String, String> {
    // Deliberately restrict Scriban to pure field interpolation. Never evaluate
    // functions, loops, includes, or arbitrary lifecycle commands.
    let mut remaining = value;
    let mut result = String::with_capacity(value.len());
    while let Some((prefix, template)) = remaining.split_once("{{") {
        if prefix.contains("}}") {
            return Err("无效 Lip 模板结束标记".to_string());
        }
        let (field, suffix) = template.split_once("}}")
            .ok_or_else(|| "Lip 模板缺少结束标记".to_string())?;
        result.push_str(prefix);
        result.push_str(match field.trim() {
            "id" | "tooth" => &manifest.tooth,
            "version" => &manifest.version,
            "info.name" => &manifest.info.name,
            "info.description" => &manifest.info.description,
            _ => return Err(format!("不支持的 Lip 模板表达式: {field}")),
        });
        remaining = suffix;
    }
    if remaining.contains("}}") {
        return Err("无效 Lip 模板结束标记".to_string());
    }
    result.push_str(remaining);
    Ok(result)
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.starts_with('/') || path.contains(['\\', ':']) || path.contains("//")
        || path.split('/').any(|segment| {
            segment == "." || segment == ".." || segment.ends_with(' ') || segment.ends_with('.')
        })
        || path.split('/').next().is_some_and(|segment| {
            segment.eq_ignore_ascii_case(".lip") || segment.eq_ignore_ascii_case(".bmcbl-levilamina-lock.json")
        })
    {
        return Err(format!("Lip v4 路径不安全: {path}"));
    }
    Ok(())
}
