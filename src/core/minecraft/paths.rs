// src-tauri/src/core/minecraft/paths.rs
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
#[cfg(target_os = "linux")]
mod wine;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] // 前端传 'uwp' 或 'gdk'
pub enum BuildType {
    Uwp,
    Gdk,
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] // 前端传 'release', 'preview' 等
pub enum Edition {
    Release,
    Preview,
    Education,        // 预留
    EducationPreview, // 预留
}

impl Edition {
    pub(crate) fn data_folder(self) -> &'static str {
        match self {
            Self::Release => "Minecraft Bedrock",
            Self::Preview => "Minecraft Bedrock Preview",
            Self::Education => "Minecraft Education Edition",
            Self::EducationPreview => "Minecraft Education Edition Preview",
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn prime_wine_folders(instance: &str) {
    wine::folders(&compatibility_prefix_dir(instance).join("pfx"));
}

#[cfg(target_os = "linux")]
pub(crate) fn wine_roaming_directory(prefix: &Path) -> Option<PathBuf> {
    wine::folders(prefix).roaming
}

/// 标准化的请求参数结构
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct GamePathOptions {
    pub build_type: BuildType,
    pub edition: Edition,
    pub version_name: String,        // 版本文件夹名 (isolation_id)
    pub enable_isolation: bool,      // 是否开启隔离
    pub user_id: Option<String>,     // GDK 用户 ID (可选)
    pub allow_shared_fallback: bool, // 允许回退到 Shared
}

/// The root and layout of a read-only game data snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GameDataRoot {
    pub path: Arc<Path>,
    pub build_type: BuildType,
    pub edition: Edition,
}

impl GameDataRoot {
    pub(crate) fn scan_dirs(&self, target: GameTargetDir, user: Option<&str>) -> Vec<PathBuf> {
        scan_target_dirs(&self.path, self.build_type, user, target.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameTargetDir {
    MinecraftWorlds,
    ResourcePacks,
    BehaviorPacks,
    SkinPacks,
    Capes,
    Screenshots,
    MinecraftPe,
}

impl GameTargetDir {
    pub const fn name(self) -> &'static str {
        match self {
            Self::MinecraftWorlds => "minecraftWorlds",
            Self::ResourcePacks => "resource_packs",
            Self::BehaviorPacks => "behavior_packs",
            Self::SkinPacks => "skin_packs",
            Self::Capes => "capes",
            Self::Screenshots => "Screenshots",
            Self::MinecraftPe => "minecraftpe",
        }
    }

    pub const fn should_include_shared(self) -> bool {
        matches!(
            self,
            Self::ResourcePacks | Self::BehaviorPacks | Self::SkinPacks | Self::Capes
        )
    }
}

pub fn com_mojang_dir(root: &Path) -> PathBuf {
    root.join("games").join("com.mojang")
}

pub(crate) fn player_component(id: &str) -> bool {
    !id.contains(['/', '\\', ':'])
        && !id.ends_with([' ', '.'])
        && !id.eq_ignore_ascii_case("public")
        && matches!(Path::new(id).components().next(), Some(std::path::Component::Normal(part)) if part == std::ffi::OsStr::new(id))
}

pub fn user_com_mojang_dir(root: &Path, user_id: &str) -> PathBuf {
    root.join("Users")
        .join(user_id)
        .join("games")
        .join("com.mojang")
}

pub(crate) fn compatibility_prefix_dir(version_name: &str) -> PathBuf {
    crate::utils::file_ops::prefixes_dir().join(sanitize_compatibility_prefix_name(version_name))
}

pub(crate) fn sanitize_compatibility_prefix_name(version_name: &str) -> String {
    let safe_name = version_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();

    if safe_name.is_empty() || matches!(safe_name.as_str(), "." | "..") {
        "default".to_string()
    } else {
        safe_name
    }
}

pub fn game_target_dirs(options: &GamePathOptions, target: GameTargetDir) -> Vec<PathBuf> {
    scan_game_dirs(options, target.name())
}

pub fn has_vanilla_resource_pack(package_path: &Path) -> bool {
    bedrock_block_model::resource_pack::vanilla_roots(package_path)
        .into_iter()
        .any(|root| root.join("textures").is_dir())
}

pub fn discover_local_package_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for path in crate::core::version::locations::instance_directories() {
        push_package_root(&mut roots, path);
    }

    if let Ok(appdata) = env::var("APPDATA") {
        let appdata = PathBuf::from(appdata);
        push_package_root(&mut roots, appdata.join("Minecraft Bedrock"));
        push_package_root(&mut roots, appdata.join("Minecraft Bedrock Preview"));
        push_child_package_roots(
            appdata.join("LeviLauncher.exe").join("versions").as_path(),
            &mut roots,
        );
    }

    if let Ok(local_appdata) = env::var("LOCALAPPDATA") {
        let packages = PathBuf::from(local_appdata).join("Packages");
        for package_name in [
            "Microsoft.MinecraftUWP_8wekyb3d8bbwe",
            "Microsoft.MinecraftWindowsBeta_8wekyb3d8bbwe",
            "Microsoft.MinecraftEducationEdition_8wekyb3d8bbwe",
            "Microsoft.MinecraftEducationEditionBeta_8wekyb3d8bbwe",
        ] {
            push_package_root(&mut roots, packages.join(package_name));
            push_package_root(&mut roots, packages.join(package_name).join("LocalState"));
        }
    }

    roots
}

fn push_package_root(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if has_vanilla_resource_pack(&path) {
        push_unique_path(paths, path);
    }
}

fn push_child_package_roots(parent: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            push_package_root(paths, path.clone());
            push_package_root(paths, path.join("Minecraft Bedrock"));
        }
    }
}

pub fn infer_package_roots(world_path: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for ancestor in world_path.ancestors() {
        if !path_file_name_eq(ancestor, "minecraftWorlds") {
            continue;
        }
        let Some(com_mojang_dir) = ancestor.parent() else {
            continue;
        };
        if !path_file_name_eq(com_mojang_dir, "com.mojang") {
            continue;
        }
        let Some(games_dir) = com_mojang_dir.parent() else {
            continue;
        };
        if !path_file_name_eq(games_dir, "games") {
            continue;
        }
        if let Some(root) = games_dir.parent() {
            push_unique_path(&mut roots, root.to_path_buf());
            if let Some(users_dir) = root
                .parent()
                .filter(|path| path_file_name_eq(path, "Users"))
            {
                if let Some(package_root) = users_dir.parent() {
                    push_unique_path(&mut roots, package_root.to_path_buf());
                }
            }
        }
    }
    roots
}

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

fn path_file_name_eq(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

pub fn resolve_game_target_parent(
    options: &GamePathOptions,
    target: GameTargetDir,
    is_shared_preferred: bool,
) -> Option<PathBuf> {
    resolve_target_parent(options, target.name(), is_shared_preferred)
}

pub(crate) const INSTANCE_DATA_DIRECTORY: &str = "Minecraft Bedrock";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum GameDataLocation {
    System,
    #[default]
    Instance,
    Custom(PathBuf),
}

impl GameDataLocation {
    pub(crate) fn from_redirection(enabled: bool, directory: Option<PathBuf>) -> Self {
        if enabled {
            directory.map_or(Self::Instance, Self::Custom)
        } else {
            Self::System
        }
    }

    pub(crate) fn into_redirection(self) -> (bool, Option<PathBuf>) {
        match self {
            Self::System => (false, None),
            Self::Instance => (true, None),
            Self::Custom(path) => (true, Some(path)),
        }
    }
}

pub(crate) fn redirected_data_directory(instance: &Path, custom: Option<&Path>) -> Option<PathBuf> {
    match custom {
        Some(path) if path.is_absolute() => Some(path.to_path_buf()),
        Some(_) => None,
        None => Some(instance.join(INSTANCE_DATA_DIRECTORY)),
    }
}

pub(crate) fn read_data_redirection(instance_directory: &Path) -> Option<(bool, Option<PathBuf>)> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("paths::read_data_redirection");
    let content = fs::read_to_string(instance_directory.join("config.json")).ok()?;
    let value = serde_json::from_str::<Value>(&content).ok()?;
    let enabled = value.get("enable_redirection")?.as_bool()?;
    let custom = value
        .get("game_data_directory")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    Some((enabled, custom))
}

pub fn normalize_game_path_options(options: &GamePathOptions) -> GamePathOptions {
    let mut normalized = options.clone();
    let instance_directory = crate::core::version::locations::directory(&options.version_name);
    if let Some((enable_redirection, _)) = read_data_redirection(&instance_directory) {
        normalized.enable_isolation = enable_redirection;
    }
    normalized
}

/// 获取游戏的根目录，并以磁盘上的实例配置为准。
///
/// 会在解析前重新读取实例 `config.json`，`options.enable_isolation` 可能被覆盖。
/// 渲染、输入回调应使用在后台预读的实例根目录。
///
/// UWP: .../LocalState
/// GDK: edition root (the parent of Users); select a player only when resolving content.
/// Linux: use the instance prefix’s active Windows shell folders, not the Unix account or a fixed Proton username.
/// Isolation: .../versions/<ver>/Minecraft Bedrock/...
pub fn resolve_game_root(options: &GamePathOptions) -> Option<PathBuf> {
    let instance = crate::core::version::locations::directory(&options.version_name);
    let mut normalized = options.clone();
    let custom = read_data_redirection(&instance).and_then(|(enabled, custom)| {
        normalized.enable_isolation = enabled;
        custom
    });
    game_root_at(&normalized, &instance, custom.as_deref())
}

/// 按 `options` 中已给出的字段直接推导游戏根目录，不读取实例配置。
pub fn game_root(options: &GamePathOptions) -> Option<PathBuf> {
    let instance = crate::core::version::locations::directory(&options.version_name);
    game_root_at(options, &instance, None)
}

pub(crate) fn game_root_at(
    options: &GamePathOptions,
    instance_directory: &Path,
    custom_directory: Option<&Path>,
) -> Option<PathBuf> {
    if options.enable_isolation {
        return redirected_data_directory(instance_directory, custom_directory);
    }

    #[cfg(target_os = "linux")]
    let appdata = {
        let prefix = compatibility_prefix_dir(&options.version_name).join("pfx");
        let folders = wine::folders(&prefix);
        match options.build_type {
            BuildType::Gdk => folders.roaming,
            BuildType::Uwp => folders.local,
        }?
    };
    #[cfg(not(target_os = "linux"))]
    let appdata = PathBuf::from(env::var_os(match options.build_type {
        BuildType::Gdk => "APPDATA",
        BuildType::Uwp => "LOCALAPPDATA",
    })?);
    Some(system_data_directory(
        &appdata,
        options.build_type,
        options.edition,
    ))
}

// Wine and native Windows only differ in how AppData is obtained.
fn system_data_directory(appdata: &Path, build_type: BuildType, edition: Edition) -> PathBuf {
    match build_type {
        BuildType::Gdk => appdata.join(edition.data_folder()),
        BuildType::Uwp => appdata
            .join("Packages")
            .join(match edition {
                Edition::Release => "Microsoft.MinecraftUWP_8wekyb3d8bbwe",
                Edition::Preview => "Microsoft.MinecraftWindowsBeta_8wekyb3d8bbwe",
                Edition::Education => "Microsoft.MinecraftEducationEdition_8wekyb3d8bbwe",
                Edition::EducationPreview => {
                    "Microsoft.MinecraftEducationEditionBeta_8wekyb3d8bbwe"
                }
            })
            .join("LocalState"),
    }
}

/// 扫描目标的具体路径 (返回列表，用于读取)
/// resource_sub_path 例如: "games/com.mojang/minecraftWorlds" (注意不要带 games/com.mojang 前缀，函数内部处理结构差异)
/// 实际上我们传入 "minecraftWorlds", "resource_packs" 这种顶层名称
pub fn scan_game_dirs(options: &GamePathOptions, target_dir_name: &str) -> Vec<PathBuf> {
    let root = match resolve_game_root(options) {
        Some(p) => p,
        None => return vec![],
    };
    scan_target_dirs(
        &root,
        options.build_type,
        options.user_id.as_deref(),
        target_dir_name,
    )
}

fn scan_target_dirs(
    root: &Path,
    build_type: BuildType,
    user: Option<&str>,
    target_dir_name: &str,
) -> Vec<PathBuf> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("paths::scan_target_dirs");
    let mut paths = Vec::new();

    match build_type {
        BuildType::Uwp => {
            // UWP 结构 (扁平): root/games/com.mojang/<target>
            let p = com_mojang_dir(root).join(target_dir_name);
            if p.exists() && p.is_dir() {
                paths.push(p);
            }
        }
        BuildType::Gdk => {
            // GDK 结构 (用户层级): root/Users/<id>/games/com.mojang/<target>
            // 或者是 root/Users/Shared/...
            let users_base = root.join("Users");

            if !users_base.exists() {
                return vec![];
            }

            // 1. 如果指定了 user_id，优先检查该用户
            if let Some(uid) = user {
                if !player_component(uid) {
                    return Vec::new();
                }
                let p = users_base
                    .join(uid)
                    .join("games")
                    .join("com.mojang")
                    .join(target_dir_name);
                if p.exists() {
                    paths.push(p);
                }

                // 如果是查找资源包，通常也要包含 Shared
                if matches!(
                    target_dir_name,
                    "resource_packs" | "behavior_packs" | "skin_packs" | "capes"
                ) {
                    let shared = user_com_mojang_dir(root, "Shared").join(target_dir_name);
                    if shared.exists() && !paths.contains(&shared) {
                        paths.push(shared);
                    }
                }
            } else {
                // 2. 如果没指定 user_id，扫描所有用户 (包括 Shared)
                if let Ok(entries) = std::fs::read_dir(&users_base) {
                    for entry in entries.flatten() {
                        if !entry.file_type().is_ok_and(|t| t.is_dir())
                            || !entry.file_name().to_str().is_some_and(player_component)
                        {
                            continue;
                        }
                        let p = entry
                            .path()
                            .join("games")
                            .join("com.mojang")
                            .join(target_dir_name);
                        if p.exists() {
                            paths.push(p);
                        }
                    }
                }
            }
        }
    }
    paths
}

/// 获取单个目标的父目录 (用于删除/写入操作)
/// 返回: (父目录路径, 是否是 GDK Shared 目录)
pub fn resolve_target_parent(
    options: &GamePathOptions,
    target_dir_name: &str,
    is_shared_preferred: bool,
) -> Option<PathBuf> {
    let root = resolve_game_root(options)?;

    target_parent_at(&root, options, target_dir_name, is_shared_preferred)
}

fn target_parent_at(
    root: &Path,
    options: &GamePathOptions,
    target: &str,
    prefer_shared: bool,
) -> Option<PathBuf> {
    if options.build_type == BuildType::Uwp {
        return Some(com_mojang_dir(root).join(target));
    }
    let user = options.user_id.as_deref();
    if user.is_some_and(|uid| !player_component(uid)) {
        return None;
    }
    let shared = || user_com_mojang_dir(root, "Shared").join(target);
    if prefer_shared {
        return Some(shared());
    }
    if let Some(uid) = user {
        return Some(user_com_mojang_dir(root, uid).join(target));
    }
    if options.allow_shared_fallback {
        return Some(shared());
    }

    // A single local player is unambiguous. When two players exist, directory
    // enumeration order is not evidence of ownership for an import or deletion.
    let mut players = fs::read_dir(root.join("Users"))
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir())
                && e.file_name()
                    .to_str()
                    .is_some_and(|id| player_component(id) && !id.eq_ignore_ascii_case("shared"))
        });
    let player = players.next()?;
    if players.next().is_some() {
        return None;
    }
    Some(com_mojang_dir(&player.path()).join(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_target_dir_names_match_bedrock_folder_names() {
        assert_eq!(GameTargetDir::MinecraftWorlds.name(), "minecraftWorlds");
        assert_eq!(GameTargetDir::ResourcePacks.name(), "resource_packs");
        assert_eq!(GameTargetDir::BehaviorPacks.name(), "behavior_packs");
        assert_eq!(GameTargetDir::SkinPacks.name(), "skin_packs");
        assert_eq!(GameTargetDir::Screenshots.name(), "Screenshots");
        assert_eq!(GameTargetDir::MinecraftPe.name(), "minecraftpe");
    }

    #[test]
    fn gdk_private_writes_never_guess_between_accounts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut options = GamePathOptions {
            build_type: BuildType::Gdk,
            edition: Edition::Release,
            version_name: "test".into(),
            enable_isolation: true,
            user_id: None,
            allow_shared_fallback: false,
        };
        let target = GameTargetDir::MinecraftWorlds.name();
        let player = |id| user_com_mojang_dir(root, id).join(target);
        for id in ["Public", "Shared", "1001"] {
            fs::create_dir_all(player(id)).unwrap();
        }
        assert_eq!(
            target_parent_at(root, &options, target, false),
            Some(player("1001"))
        );
        fs::create_dir_all(player("1002")).unwrap();
        assert_eq!(target_parent_at(root, &options, target, false), None);
        options.allow_shared_fallback = true;
        assert_eq!(
            target_parent_at(root, &options, target, false),
            Some(player("Shared"))
        );
        options.user_id = Some("1002".into());
        assert_eq!(
            target_parent_at(root, &options, target, false),
            Some(player("1002"))
        );
        options.user_id = Some("Public".into());
        assert_eq!(target_parent_at(root, &options, target, true), None);
        assert!(scan_target_dirs(root, BuildType::Gdk, Some("Public"), target).is_empty());
    }

    #[test]
    fn version_redirection_reads_instance_config_before_resolving() {
        let directory = unique_temp_dir("bmcbl-version-redirection");
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("create instance directory: {error}"));
        let write_config = |content: &str| {
            std::fs::write(directory.join("config.json"), content)
                .unwrap_or_else(|error| panic!("write instance config: {error}"));
        };

        write_config(r#"{"enable_redirection": true}"#);
        assert_eq!(read_data_redirection(&directory), Some((true, None)));

        write_config(r#"{"enable_redirection": false}"#);
        assert_eq!(read_data_redirection(&directory), Some((false, None)));

        write_config(r#"{"enable_redirection": "false"}"#);
        assert_eq!(read_data_redirection(&directory), None);

        if let Err(error) = std::fs::remove_dir_all(&directory) {
            eprintln!("cleanup test instance {}: {error}", directory.display());
        }
    }

    #[test]
    fn game_root_applies_only_the_supplied_isolation_flag() {
        let version_name = "bmcbl-games-root-purity";
        let isolated = crate::utils::file_ops::bmcbl_subdir("versions")
            .join(version_name)
            .join("Minecraft Bedrock");
        let options = |enable_isolation| GamePathOptions {
            build_type: BuildType::Uwp,
            edition: Edition::Release,
            version_name: version_name.to_string(),
            enable_isolation,
            user_id: None,
            allow_shared_fallback: false,
        };

        assert_eq!(game_root(&options(true)), Some(isolated.clone()));
        // 该实例没有 config.json，归一化不会改变隔离标记。
        assert_eq!(resolve_game_root(&options(true)), Some(isolated.clone()));
        assert_ne!(game_root(&options(false)), Some(isolated));
    }

    #[test]
    fn common_game_path_helpers_build_canonical_com_mojang_paths() {
        let root = PathBuf::from(r"C:\Minecraft Bedrock");

        assert_eq!(
            com_mojang_dir(&root),
            PathBuf::from(r"C:\Minecraft Bedrock")
                .join("games")
                .join("com.mojang")
        );
        assert_eq!(
            user_com_mojang_dir(&root, "4173542688423936997"),
            PathBuf::from(r"C:\Minecraft Bedrock")
                .join("Users")
                .join("4173542688423936997")
                .join("games")
                .join("com.mojang")
        );
    }

    #[test]
    fn compatibility_prefix_name_matches_linux_launcher_sanitization() {
        assert_eq!(
            compatibility_prefix_dir("Preview 1.21/unsafe"),
            crate::utils::file_ops::prefixes_dir().join("Preview_1.21_unsafe")
        );
        assert_eq!(
            compatibility_prefix_dir(".."),
            crate::utils::file_ops::prefixes_dir().join("default")
        );
    }

    #[test]
    fn installed_package_finds_vanilla_overlay_textures() {
        let root = unique_temp_dir("bmcbl-paths-vanilla-roots");
        let overlay_textures = root
            .join("data")
            .join("resource_packs")
            .join("vanilla_1.21.90")
            .join("textures");
        std::fs::create_dir_all(&overlay_textures)
            .unwrap_or_else(|error| panic!("create vanilla overlay textures: {error}"));

        assert!(has_vanilla_resource_pack(&root));

        if let Err(error) = std::fs::remove_dir_all(&root) {
            eprintln!("cleanup test package root {}: {error}", root.display());
        }
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_else(|error| panic!("system clock before unix epoch: {error}"))
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }
}
