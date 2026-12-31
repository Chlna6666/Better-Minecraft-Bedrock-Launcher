//! Minecraft Bedrock world discovery and summary metadata.
use crate::core::minecraft::paths::{GameDataRoot, GameTargetDir};
use anyhow::Result;
use bedrock_world::discover::{WorldDetail, entries, entry};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};
use tracing::debug;
#[cfg(test)]
use walkdir::WalkDir;

const WORLD_SIZE_SCAN_FILE_LIMIT: usize = 512;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub(crate) struct WorldSummary {
    pub folder_name: String,
    pub folder_path: String,
    pub level_name: Option<String>, // 从 levelname.txt 读取
    pub icon_path: Option<String>,  // 绝对路径
    #[serde(skip)]
    pub icon_digest: Option<u128>,
    pub modified: Option<String>, // ISO 时间字符串
    pub last_played: Option<String>,
    #[serde(skip)]
    pub revision: bedrock_world::discover::WorldRevision,
    pub size_bytes: Option<u64>,
    pub size_readable: Option<String>,

    // 资源包/行为包引用信息 (简单解析 world_behavior_packs.json)
    pub behavior_packs: Option<Value>,
    pub resource_packs: Option<Value>,
    pub behavior_packs_count: Option<usize>,
    pub resource_packs_count: Option<usize>,

    // 来源元数据
    pub source: Option<String>,  // "UWP", "GDK", "GDK-Isolated"
    pub edition: Option<String>, // "正式版", "预览版", "隔离版"
    pub source_root: Option<String>,
    pub gdk_user: Option<String>, // 所属用户目录名
}

// ==================================================================================
// 3. 核心逻辑
// ==================================================================================

pub(crate) fn list(
    root: &GameDataRoot,
    user: Option<&str>,
    size: bool,
) -> Result<Vec<WorldSummary>> {
    let start = Instant::now();
    let world_dirs = root.scan_dirs(GameTargetDir::MinecraftWorlds, user);

    if world_dirs.is_empty() {
        debug!("No world roots found for root: {:?}", root);
        return Ok(Vec::new());
    }

    let results = entries(&world_dirs, detail(size))
        .into_iter()
        .map(|world| summary(world, root))
        .collect::<Vec<_>>();

    debug!("Scanned {} worlds in {:?}", results.len(), start.elapsed());
    Ok(results)
}

fn detail(size: bool) -> WorldDetail {
    if size {
        WorldDetail::Size(WORLD_SIZE_SCAN_FILE_LIMIT)
    } else {
        WorldDetail::List
    }
}

pub(crate) fn summarize(path: &Path, root: &GameDataRoot, size: bool) -> Option<WorldSummary> {
    entry(path, path.parent()?, detail(size)).map(|world| summary(world, root))
}

fn summary(world: bedrock_world::discover::WorldSummary, root: &GameDataRoot) -> WorldSummary {
    let gdk_user = if world.folder_path.to_string_lossy().contains("Users") {
        world
            .folder_path
            .parent()
            .and_then(|path| path.parent())
            .and_then(|path| path.parent())
            .and_then(|path| path.parent())
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
    } else {
        None
    };
    let size_readable = world.size_bytes.map(bytes_to_human);
    let icon_digest = world
        .icon_path
        .as_deref()
        .and_then(super::assets::image_content_revision);
    WorldSummary {
        folder_name: world.folder_name,
        folder_path: world.folder_path.to_string_lossy().to_string(),
        level_name: world.level_name,
        icon_path: world
            .icon_path
            .map(|path| path.to_string_lossy().to_string()),
        icon_digest,
        modified: world.modified.map(systemtime_to_iso),
        last_played: world.last_played.map(systemtime_to_iso),
        revision: world.revision,
        size_bytes: world.size_bytes,
        size_readable,
        behavior_packs: world.behavior_packs,
        resource_packs: world.resource_packs,
        behavior_packs_count: world.behavior_packs_count,
        resource_packs_count: world.resource_packs_count,
        source: Some(format!("{:?}", root.build_type)),
        edition: Some(format!("{:?}", root.edition)),
        source_root: Some(world.source_root.to_string_lossy().to_string()),
        gdk_user,
    }
}

/// 路径收集器：返回 (minecraftWorlds_Path, Source_Label, Edition, Source_Root_Path, GDK_User_Label)
fn collect_world_roots_filtered(
    source: &str,
    isolation_id: Option<&str>,
    gdk_user_filter: Option<&str>,
) -> Vec<(PathBuf, String, String, String, Option<String>)> {
    let mut roots = Vec::new();
    let is_gdk = source.eq_ignore_ascii_case("gdk");
    let is_uwp = source.eq_ignore_ascii_case("uwp");

    // =========================================================
    // 1. 隔离模式 (Isolation Mode)
    // =========================================================
    if let Some(iso_id) = isolation_id {
        let versions_root = Path::new("./BMCBL/versions");
        // 基础路径: ./BMCBL/versions/<id>/Minecraft Bedrock
        let version_base = versions_root.join(iso_id).join("Minecraft Bedrock");

        if is_gdk {
            // GDK 隔离: Minecraft Bedrock/Users/<ID>/games/com.mojang/minecraftWorlds
            let users_dir = version_base.join("Users");
            if users_dir.exists() {
                if let Ok(entries) = fs::read_dir(&users_dir) {
                    for entry in entries.flatten() {
                        let user_path = entry.path();
                        if !user_path.is_dir() {
                            continue;
                        }

                        let dir_name = user_path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();

                        // GDK 特性：Shared 文件夹通常不放存档，且不是用户ID
                        if dir_name.eq_ignore_ascii_case("Shared") {
                            continue;
                        }

                        let worlds_dir = user_path
                            .join("games")
                            .join("com.mojang")
                            .join("minecraftWorlds");
                        if worlds_dir.exists() {
                            roots.push((
                                worlds_dir,
                                "GDK-Isolated".into(),
                                iso_id.to_string(), // Edition 显示为版本名
                                user_path.to_string_lossy().to_string(), // Root 指向用户层级
                                Some(dir_name),     // 用户 ID
                            ));
                        }
                    }
                }
            }
        } else if is_uwp {
            // UWP 隔离: Minecraft Bedrock/games/com.mojang/minecraftWorlds (无 Users 层级)
            let worlds_dir = version_base
                .join("games")
                .join("com.mojang")
                .join("minecraftWorlds");
            if worlds_dir.exists() {
                roots.push((
                    worlds_dir,
                    "UWP-Isolated".into(),
                    iso_id.to_string(),
                    version_base.to_string_lossy().to_string(),
                    None,
                ));
            }
        }

        // 如果开启了隔离模式，我们只扫描隔离目录，不混合系统目录
        return roots;
    }

    // =========================================================
    // 2. 系统默认模式 (System Mode)
    // =========================================================

    // GDK 系统逻辑
    if is_gdk {
        let mut scan_users_dir = |users_dir: PathBuf, edition_lbl: &str| {
            if !users_dir.exists() {
                return;
            }

            // 如果指定了 gdk_user，只扫描该用户
            if let Some(target_user) = gdk_user_filter {
                let user_folder = users_dir.join(target_user);
                let worlds_dir = user_folder
                    .join("games")
                    .join("com.mojang")
                    .join("minecraftWorlds");
                if worlds_dir.exists() {
                    roots.push((
                        worlds_dir,
                        "GDK".into(),
                        edition_lbl.to_string(),
                        user_folder.to_string_lossy().to_string(),
                        Some(target_user.to_string()),
                    ));
                }
            } else if let Ok(entries) = fs::read_dir(&users_dir) {
                // 未指定用户，扫描所有
                for e in entries.flatten() {
                    let user_folder = e.path();
                    if !user_folder.is_dir() {
                        continue;
                    }
                    let worlds_dir = user_folder
                        .join("games")
                        .join("com.mojang")
                        .join("minecraftWorlds");
                    let user_name = user_folder
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string());
                    if worlds_dir.exists() {
                        roots.push((
                            worlds_dir,
                            "GDK".into(),
                            edition_lbl.to_string(),
                            user_folder.to_string_lossy().to_string(),
                            user_name,
                        ));
                    }
                }
            }
        };

        if let Ok(roaming) = std::env::var("APPDATA") {
            // 正式版
            scan_users_dir(
                PathBuf::from(&roaming)
                    .join("Minecraft Bedrock")
                    .join("Users"),
                "正式版",
            );
            // 预览版
            scan_users_dir(
                PathBuf::from(&roaming)
                    .join("Minecraft Bedrock Preview")
                    .join("Users"),
                "预览版",
            );
        }
    }
    // UWP 系统逻辑
    else if is_uwp {
        if let Ok(local_appdata) = std::env::var("LOCALAPPDATA") {
            // 正式版
            let uwp_root = PathBuf::from(&local_appdata)
                .join("Packages")
                .join("Microsoft.MinecraftUWP_8wekyb3d8bbwe")
                .join("LocalState");
            let uwp_worlds = uwp_root
                .join("games")
                .join("com.mojang")
                .join("minecraftWorlds");

            if uwp_worlds.exists() {
                roots.push((
                    uwp_worlds,
                    "UWP".into(),
                    "正式版".into(),
                    uwp_root.to_string_lossy().into(),
                    None,
                ));
            }

            // 预览版
            let uwp_preview_root = PathBuf::from(&local_appdata)
                .join("Packages")
                .join("Microsoft.MinecraftWindowsBeta_8wekyb3d8bbwe")
                .join("LocalState");
            let uwp_preview_worlds = uwp_preview_root
                .join("games")
                .join("com.mojang")
                .join("minecraftWorlds");

            if uwp_preview_worlds.exists() {
                roots.push((
                    uwp_preview_worlds,
                    "UWP".into(),
                    "预览版".into(),
                    uwp_preview_root.to_string_lossy().into(),
                    None,
                ));
            }
        }
    }

    // 去重 (防止重复扫描)
    let mut seen = HashSet::new();
    roots.retain(|(p, _, _, _, _)| {
        let k = p.to_string_lossy().to_lowercase();
        if seen.contains(&k) {
            false
        } else {
            seen.insert(k);
            true
        }
    });

    roots
}

// ==================================================================================
// 4. 辅助函数
// ==================================================================================

fn systemtime_to_iso(t: SystemTime) -> String {
    let dt: DateTime<Utc> = t.into();
    dt.to_rfc3339()
}

fn bytes_to_human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut b = bytes as f64;
    let mut i = 0usize;
    while b >= 1024.0 && i < UNITS.len() - 1 {
        b /= 1024.0;
        i += 1;
    }
    format!("{:.2} {}", b, UNITS[i])
}

#[cfg(test)]
fn directory_size(path: &Path, file_limit: usize) -> Option<u64> {
    let mut total: u64 = 0;
    let mut files_seen = 0usize;
    for entry in WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if let Ok(md) = entry.metadata() {
            if md.is_file() {
                files_seen = files_seen.saturating_add(1);
                if files_seen > file_limit {
                    return None;
                }
                total = total.saturating_add(md.len());
            }
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn limited_size_scan_stops_before_large_world_walk() {
        let test_dir = std::env::temp_dir().join(format!(
            "bmcbl-world-size-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time should be after unix epoch")
                .as_nanos()
        ));
        fs::create_dir_all(&test_dir).expect("create test dir");

        for index in 0..3 {
            let mut file =
                fs::File::create(test_dir.join(format!("{index}.dat"))).expect("create test file");
            file.write_all(&[1, 2, 3, 4]).expect("write test file");
        }

        assert_eq!(directory_size(&test_dir, 4), Some(12));
        assert_eq!(directory_size(&test_dir, 2), None);

        fs::remove_dir_all(&test_dir).expect("remove test dir");
    }
}
