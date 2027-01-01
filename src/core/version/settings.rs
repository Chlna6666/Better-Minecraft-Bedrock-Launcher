pub(crate) mod preferences;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::info;

use super::game_info::write_json_atomically;

pub const VANILLA_SKIN_PACK_REDIRECTION_SOURCE: &str = r"data\skin_packs\vanilla";

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct FileRedirectionConfig {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LoaderMode {
    #[default]
    BLoader,
    PreLoader,
    Vanilla,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct VersionConfig {
    #[serde(default)]
    pub loader_mode: LoaderMode,
    #[serde(default)]
    pub enable_debug_console: bool,
    #[serde(default)]
    pub enable_redirection: bool,
    #[serde(default)]
    pub game_data_directory: Option<PathBuf>,
    #[serde(default)]
    pub editor_mode: bool,

    // Disable mod loading/injection (managed by BLoader.dll). Default: false (load mods).
    #[serde(default)]
    pub disable_mod_loading: bool,
    #[serde(default = "default_true")]
    pub enable_cosmetics: bool,
    #[serde(default)]
    pub lock_mouse_on_launch: bool,
    #[serde(default = "default_unlock_hotkey")]
    pub unlock_mouse_hotkey: String,
    #[serde(default = "default_reduce_pixels")]
    pub reduce_pixels: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vanilla_skin_pack_redirect: Option<String>,
    #[serde(default)]
    pub file_redirections: Vec<FileRedirectionConfig>,
    #[serde(default = "default_true")]
    pub shortcut_silent_launch: bool,
    #[serde(default, flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct BmcblInstanceConfig {
    #[serde(default)]
    loader_mode: LoaderMode,
    #[serde(default)]
    editor_mode: bool,
    #[serde(default)]
    lock_mouse_on_launch: bool,
    #[serde(default = "default_unlock_hotkey")]
    unlock_mouse_hotkey: String,
    #[serde(default = "default_reduce_pixels")]
    reduce_pixels: i32,
    #[serde(default = "default_true")]
    shortcut_silent_launch: bool,
    #[serde(default, flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for BmcblInstanceConfig {
    fn default() -> Self {
        Self {
            loader_mode: LoaderMode::default(),
            editor_mode: false,
            lock_mouse_on_launch: false,
            unlock_mouse_hotkey: default_unlock_hotkey(),
            reduce_pixels: default_reduce_pixels(),
            shortcut_silent_launch: true,
            extra: serde_json::Map::new(),
        }
    }
}

const BMCBL_CONFIG_KEYS: [&str; 6] = [
    "loader_mode",
    "editor_mode",
    "lock_mouse_on_launch",
    "unlock_mouse_hotkey",
    "reduce_pixels",
    "shortcut_silent_launch",
];

fn default_true() -> bool {
    true
}

fn default_unlock_hotkey() -> String {
    "ALT".to_string()
}

fn default_reduce_pixels() -> i32 {
    20
}

impl Default for VersionConfig {
    fn default() -> Self {
        Self {
            enable_debug_console: false,
            enable_redirection: false,
            game_data_directory: None,
            loader_mode: LoaderMode::default(),
            editor_mode: false,
            disable_mod_loading: false,
            enable_cosmetics: true,
            lock_mouse_on_launch: false,
            unlock_mouse_hotkey: "ALT".to_string(),
            reduce_pixels: 20,
            vanilla_skin_pack_redirect: None,
            file_redirections: Vec::new(),
            shortcut_silent_launch: true,
            extra: serde_json::Map::new(),
        }
    }
}

impl VersionConfig {
    pub fn set_vanilla_skin_pack_redirect(&mut self, target: Option<String>) {
        self.file_redirections
            .retain(|redirection| !is_vanilla_skin_pack_redirection_source(&redirection.source));
        self.vanilla_skin_pack_redirect = target
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);

        if let Some(target) = self.vanilla_skin_pack_redirect.clone() {
            self.file_redirections.push(FileRedirectionConfig {
                source: VANILLA_SKIN_PACK_REDIRECTION_SOURCE.to_string(),
                target,
                kind: Some("directory".to_string()),
            });
        }
    }

    pub fn normalize_managed_redirections(&mut self) {
        if self.vanilla_skin_pack_redirect.is_none() {
            self.vanilla_skin_pack_redirect = self
                .file_redirections
                .iter()
                .find(|redirection| {
                    is_vanilla_skin_pack_redirection_source(&redirection.source)
                        && !redirection.target.trim().is_empty()
                })
                .map(|redirection| redirection.target.clone());
        }

        if let Some(target) = self.vanilla_skin_pack_redirect.clone() {
            self.set_vanilla_skin_pack_redirect(Some(target));
        }
    }

    pub fn effective_file_redirections(&self, package_folder: &Path) -> Vec<FileRedirectionConfig> {
        self.file_redirections
            .iter()
            .filter(|redirection| !redirection.source.trim().is_empty())
            .filter(|redirection| !redirection.target.trim().is_empty())
            .filter(|rule| skin_target_available(rule, package_folder))
            .map(|redirection| FileRedirectionConfig {
                source: resolve_redirection_source(package_folder, &redirection.source),
                target: redirection.target.clone(),
                kind: redirection.kind.clone(),
            })
            .collect()
    }
}

// The loader creates directories for active rules. A skin pack is an input,
// not a destination to create after the pack was removed.
fn skin_target_available(rule: &FileRedirectionConfig, package: &Path) -> bool {
    if !is_vanilla_skin_pack_redirection_source(&rule.source) {
        return true;
    }
    let target = package.join(rule.target.trim());
    match crate::core::minecraft::skin_packs::read_manifest(&target) {
        Ok(Some(_)) => true,
        Ok(None) => {
            info!("默认皮肤包缺失或为空，使用原版皮肤: {}", target.display());
            false
        }
        Err(error) => {
            tracing::warn!("默认皮肤包不可用，使用原版皮肤: {error:#}");
            false
        }
    }
}

fn resolve_redirection_source(package_folder: &Path, source: &str) -> String {
    let source_path = Path::new(source);
    if source_path.is_absolute() {
        return source.to_string();
    }

    package_folder
        .join(source.replace('/', r"\"))
        .to_string_lossy()
        .to_string()
}

fn is_vanilla_skin_pack_redirection_source(source: &str) -> bool {
    let normalized = normalize_redirection_source(source);
    let expected = normalize_redirection_source(VANILLA_SKIN_PACK_REDIRECTION_SOURCE);
    normalized == expected || normalized.ends_with(&format!(r"\{expected}"))
}

fn normalize_redirection_source(source: &str) -> String {
    source
        .trim()
        .trim_matches(['\\', '/'])
        .replace('/', r"\")
        .to_ascii_lowercase()
}

fn parse_version_config(content: &str) -> VersionConfig {
    let mut config: VersionConfig = match serde_json::from_str::<serde_json::Value>(content) {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                let has_disable = object
                    .get("disable_mod_loading")
                    .and_then(serde_json::Value::as_bool)
                    .is_some();
                if !has_disable
                    && let Some(inject) = object
                        .get("inject_on_launch")
                        .and_then(serde_json::Value::as_bool)
                {
                    object.insert(
                        "disable_mod_loading".to_string(),
                        serde_json::Value::Bool(!inject),
                    );
                }
            }
            serde_json::from_value(value).unwrap_or_default()
        }
        Err(_) => serde_json::from_str(content).unwrap_or_default(),
    };
    config.normalize_managed_redirections();
    config
}

fn instance_directory(folder_name: &str) -> PathBuf {
    super::locations::directory(folder_name)
}

fn bmcbl_config_path(instance_directory: &Path) -> PathBuf {
    instance_directory.join("config/BMCBL/config.json")
}

pub(crate) fn read_json_object(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::Map::new());
        }
        Err(error) => return Err(format!("无法读取配置文件 {}：{error}", path.display())),
    };
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    if contents.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    serde_json::from_str::<serde_json::Value>(contents)
        .map_err(|error| format!("无法解析配置文件 {}：{error}", path.display()))?
        .as_object()
        .cloned()
        .ok_or_else(|| format!("配置文件根节点不是对象：{}", path.display()))
}

fn normalized_bmcbl_object(
    mut object: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    if let Some(config) = object
        .remove("config")
        .and_then(|value| value.as_object().cloned())
    {
        for (key, value) in config {
            object.entry(key).or_insert(value);
        }
    }
    if !object.contains_key("editor_mode")
        && let Some(value) = object.remove("isEditModel")
    {
        object.insert("editor_mode".to_string(), value);
    }
    object
}

/// Inspect the selected loader without migrating or writing any instance data.
/// Malformed settings must not trigger a speculative background download.
pub(crate) fn read_loader_mode_at(instance_directory: &Path) -> Result<LoaderMode, String> {
    let root = read_json_object(&instance_directory.join("config.json"))?;
    let bmcbl = normalized_bmcbl_object(read_json_object(&bmcbl_config_path(instance_directory))?);
    bmcbl.get("loader_mode").or_else(|| root.get("loader_mode"))
        .map(|value| serde_json::from_value(value.clone()).map_err(|error| error.to_string()))
        .unwrap_or(Ok(LoaderMode::default()))
}

fn load_version_config_from_directory(instance_directory: &Path) -> Result<VersionConfig, String> {
    let root_path = instance_directory.join("config.json");
    let mut root = read_json_object(&root_path)?;
    let bmcbl_path = bmcbl_config_path(instance_directory);
    let bmcbl_exists = bmcbl_path.exists();
    let mut bmcbl = normalized_bmcbl_object(read_json_object(&bmcbl_path)?);
    let bmcbl_incomplete = BMCBL_CONFIG_KEYS
        .iter()
        .any(|key| !bmcbl.contains_key(*key));
    let mut migrated = false;
    for key in BMCBL_CONFIG_KEYS {
        if !bmcbl.contains_key(key)
            && let Some(value) = root.get(key).cloned()
        {
            bmcbl.insert(key.to_string(), value);
            migrated = true;
        }
    }

    if migrated || !bmcbl_exists || bmcbl_incomplete {
        let parsed: BmcblInstanceConfig =
            serde_json::from_value(serde_json::Value::Object(bmcbl.clone()))
                .map_err(|error| format!("无法解析 BMCBL 实例配置：{error}"))?;
        write_json_atomically(&bmcbl_path, &parsed)?;
    }
    let mut removed = false;
    for key in BMCBL_CONFIG_KEYS {
        removed |= root.remove(key).is_some();
    }
    if removed {
        write_json_atomically(&root_path, &serde_json::Value::Object(root.clone()))?;
    }

    let mut merged = root;
    for (key, value) in bmcbl {
        merged.insert(key, value);
    }
    Ok(parse_version_config(
        &serde_json::Value::Object(merged).to_string(),
    ))
}

fn save_version_config_to_directory(
    instance_directory: &Path,
    config: &VersionConfig,
) -> Result<(), String> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("settings::save_version_config");
    let root_path = instance_directory.join("config.json");
    let mut root = read_json_object(&root_path)?;
    let serialized =
        serde_json::to_value(config).map_err(|error| format!("无法序列化实例配置：{error}"))?;
    let serialized = serialized
        .as_object()
        .ok_or_else(|| "实例配置序列化结果不是对象".to_string())?;
    let mut previous_bmcbl =
        normalized_bmcbl_object(read_json_object(&bmcbl_config_path(instance_directory))?);
    // The skin redirect is an owned root setting, not an unknown field. It is
    // omitted when None, so merging the serialized object alone would revive
    // the removed redirect on the next load.
    previous_bmcbl.remove("vanilla_skin_pack_redirect");
    if config.vanilla_skin_pack_redirect.is_none() {
        root.remove("vanilla_skin_pack_redirect");
    }
    for (key, value) in serialized {
        if !BMCBL_CONFIG_KEYS.contains(&key.as_str()) && !previous_bmcbl.contains_key(key) {
            root.insert(key.clone(), value.clone());
        }
    }
    // config.json is consumed by the loader even when launching the EXE directly.
    // Keep the selection above, but do not reactivate a stale rule on settings save.
    root.insert(
        "file_redirections".into(),
        serde_json::json!(config.file_redirections.iter()
            .filter(|rule| skin_target_available(rule, instance_directory))
            .collect::<Vec<_>>()),
    );
    for key in BMCBL_CONFIG_KEYS {
        root.remove(key);
    }

    let settings = BmcblInstanceConfig {
        loader_mode: config.loader_mode,
        editor_mode: config.editor_mode,
        lock_mouse_on_launch: config.lock_mouse_on_launch,
        unlock_mouse_hotkey: config.unlock_mouse_hotkey.clone(),
        reduce_pixels: config.reduce_pixels,
        shortcut_silent_launch: config.shortcut_silent_launch,
        extra: previous_bmcbl
            .into_iter()
            .filter(|(key, _)| !BMCBL_CONFIG_KEYS.contains(&key.as_str()))
            .collect(),
    };
    write_json_atomically(&bmcbl_config_path(instance_directory), &settings)?;
    write_json_atomically(&root_path, &serde_json::Value::Object(root))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn initialize_gdk_data_location(
    directory: &Path,
    location: crate::core::minecraft::paths::GameDataLocation,
) -> Result<(), String> {
    let root = directory.join("config.json");
    let mut config = read_json_object(&root)?;
    let (enabled, custom) = location.into_redirection();
    config.insert(
        "enable_redirection".into(),
        serde_json::Value::Bool(enabled),
    );
    config.insert("game_data_directory".into(), serde_json::json!(custom));
    write_json_atomically(&root, &config)
}

pub mod blocking {
    use super::{VersionConfig, instance_directory, load_version_config_from_directory};

    pub fn read_version_config(folder_name: &str) -> Result<VersionConfig, String> {
        let _ui_io = crate::utils::ui_thread::blocking_scope("settings::read_version_config");
        load_version_config_from_directory(&instance_directory(folder_name))
    }
}

pub async fn read_version_config(folder_name: String) -> Result<VersionConfig, String> {
    crate::tasks::runtime::blocking::run_io(move || blocking::read_version_config(&folder_name))
        .await
        .map_err(|error| format!("读取实例配置任务失败：{error}"))?
}

pub async fn save_version_config(folder_name: String, config: VersionConfig) -> Result<(), String> {
    let folder_name_for_log = folder_name.clone();
    crate::tasks::runtime::blocking::run_io(move || {
        let directory = instance_directory(&folder_name);
        if !directory.exists() {
            return Err("版本目录不存在".to_string());
        }
        save_version_config_to_directory(&directory, &config)
    })
    .await
    .map_err(|error| format!("保存实例配置任务失败：{error}"))??;
    info!("版本配置已保存: {}", folder_name_for_log);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn changing_gdk_data_location_keeps_existing_worlds_and_round_trips() {
        use crate::core::minecraft::paths::{GameDataLocation, read_data_redirection};

        let sandbox = tempfile::tempdir().unwrap();
        let instance = sandbox.path().join("instance");
        let previous =
            instance.join("Minecraft Bedrock/Users/Shared/games/com.mojang/minecraftWorlds/World");
        std::fs::create_dir_all(&previous).unwrap();
        let level = previous.join("level.dat");
        std::fs::write(&level, b"world").unwrap();
        initialize_gdk_data_location(&instance, GameDataLocation::Instance).unwrap();
        let mut config = load_version_config_from_directory(&instance).unwrap();
        let custom = sandbox.path().join("Shared data");
        for location in [
            GameDataLocation::Custom(custom),
            GameDataLocation::System,
            GameDataLocation::Instance,
        ] {
            (config.enable_redirection, config.game_data_directory) =
                location.clone().into_redirection();
            save_version_config_to_directory(&instance, &config).unwrap();
            let (enabled, path) = read_data_redirection(&instance).unwrap();
            assert_eq!(GameDataLocation::from_redirection(enabled, path), location);
            assert_eq!(std::fs::read(&level).unwrap(), b"world");
        }
    }

    #[test]
    fn parse_version_config_migrates_legacy_inject_setting() {
        let config = parse_version_config(r#"{"inject_on_launch":false}"#);

        assert!(config.disable_mod_loading);
    }

    #[test]
    fn instance_directory_uses_application_versions_root() {
        assert_eq!(
            instance_directory("26.20"),
            crate::utils::file_ops::bmcbl_subdir("versions").join("26.20")
        );
    }

    #[test]
    fn vanilla_skin_pack_redirect_updates_managed_file_redirection() {
        let mut config = VersionConfig::default();

        config.set_vanilla_skin_pack_redirect(Some(r"C:\packs\skin".to_string()));

        assert_eq!(
            config.vanilla_skin_pack_redirect.as_deref(),
            Some(r"C:\packs\skin")
        );
        assert_eq!(config.file_redirections.len(), 1);
        assert_eq!(
            config.file_redirections[0].source,
            VANILLA_SKIN_PACK_REDIRECTION_SOURCE
        );
        assert_eq!(config.file_redirections[0].target, r"C:\packs\skin");

        config.set_vanilla_skin_pack_redirect(None);

        assert!(config.vanilla_skin_pack_redirect.is_none());
        assert!(config.file_redirections.is_empty());
    }

    #[test]
    fn effective_file_redirections_resolve_relative_sources_from_package_folder() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("pack");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("manifest.json"), r#"{"format_version":1}"#).unwrap();
        let mut config = VersionConfig::default();
        config.set_vanilla_skin_pack_redirect(Some("pack".to_string()));

        let redirections = config.effective_file_redirections(directory.path());

        assert_eq!(redirections.len(), 1);
        assert_eq!(
            redirections[0].source,
            directory.path().join(VANILLA_SKIN_PACK_REDIRECTION_SOURCE)
                .to_string_lossy()
                .to_string()
        );
    }

    #[test]
    fn empty_instance_config_is_unset_but_corruption_is_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("config.json");
        let local = bmcbl_config_path(tmp.path());
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, "").unwrap();
        std::fs::write(&root, "\u{feff} \r\n").unwrap();
        let loaded = load_version_config_from_directory(tmp.path()).unwrap();
        assert!(loaded.vanilla_skin_pack_redirect.is_none());
        std::fs::write(&root, "{broken").unwrap();
        assert!(load_version_config_from_directory(tmp.path()).is_err());
        assert_eq!(std::fs::read(root).unwrap(), b"{broken");
    }

    #[test]
    fn migration_moves_launcher_fields_without_touching_bloader_fields() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::write(
            directory.path().join("config.json"),
            r#"{
                "editor_mode": true,
                "lock_mouse_on_launch": true,
                "unlock_mouse_hotkey": "CTRL",
                "reduce_pixels": 32,
                "shortcut_silent_launch": false,
                "enable_network_hook": true,
                "panel_ui": {"enabled": true},
                "future_bloader_field": 17
            }"#,
        )
        .map_err(|error| error.to_string())?;

        let config = load_version_config_from_directory(directory.path())?;
        assert!(config.editor_mode);
        assert!(config.lock_mouse_on_launch);
        assert_eq!(config.unlock_mouse_hotkey, "CTRL");
        assert_eq!(config.reduce_pixels, 32);
        assert!(!config.shortcut_silent_launch);

        let root = read_json_object(&directory.path().join("config.json"))?;
        for key in BMCBL_CONFIG_KEYS {
            assert!(!root.contains_key(key));
        }
        assert_eq!(
            root.get("enable_network_hook"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(
            root.get("panel_ui"),
            Some(&serde_json::json!({"enabled": true}))
        );
        assert_eq!(
            root.get("future_bloader_field"),
            Some(&serde_json::json!(17))
        );

        let bmcbl = read_json_object(&bmcbl_config_path(directory.path()))?;
        assert_eq!(bmcbl.get("editor_mode"), Some(&serde_json::json!(true)));
        assert_eq!(bmcbl.get("reduce_pixels"), Some(&serde_json::json!(32)));
        Ok(())
    }

    #[test]
    fn saving_preserves_unknown_fields_in_both_files() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(directory.path().join("config/BMCBL"))
            .map_err(|error| error.to_string())?;
        std::fs::write(
            directory.path().join("config.json"),
            r#"{"network_hook":{"enabled":true},"unknown_root":"keep"}"#,
        )
        .map_err(|error| error.to_string())?;
        std::fs::write(
            bmcbl_config_path(directory.path()),
            r#"{"editor_mode":false,"unknown_bmcbl":"keep"}"#,
        )
        .map_err(|error| error.to_string())?;

        let mut config = load_version_config_from_directory(directory.path())?;
        assert_eq!(config.loader_mode, LoaderMode::BLoader);
        config.loader_mode = LoaderMode::PreLoader;
        config.editor_mode = true;
        config.enable_debug_console = true;
        save_version_config_to_directory(directory.path(), &config)?;

        let root = read_json_object(&directory.path().join("config.json"))?;
        assert_eq!(root.get("unknown_root"), Some(&serde_json::json!("keep")));
        assert_eq!(
            root.get("network_hook"),
            Some(&serde_json::json!({"enabled": true}))
        );
        assert!(!root.contains_key("loader_mode"));
        assert_eq!(load_version_config_from_directory(directory.path())?.loader_mode, LoaderMode::PreLoader);
        assert!(!root.contains_key("editor_mode"));
        let bmcbl = read_json_object(&bmcbl_config_path(directory.path()))?;
        assert_eq!(bmcbl.get("editor_mode"), Some(&serde_json::json!(true)));
        assert_eq!(bmcbl.get("unknown_bmcbl"), Some(&serde_json::json!("keep")));
        Ok(())
    }

    #[test]
    fn clearing_skin_redirect_removes_the_persisted_field() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = directory.path();
        std::fs::write(
            path.join("config.json"),
            r#"{"network_hook":{"enabled":true}}"#,
        )
        .map_err(|error| error.to_string())?;
        let mut config = load_version_config_from_directory(path)?;
        config.set_vanilla_skin_pack_redirect(Some(path.join("missing-skin").to_string_lossy().into_owned()));
        save_version_config_to_directory(path, &config)?;
        let raw = read_json_object(&path.join("config.json"))?;
        assert_eq!(raw["file_redirections"], serde_json::json!([]));
        let mut reloaded = load_version_config_from_directory(path)?;
        assert_eq!(
            reloaded.vanilla_skin_pack_redirect,
            config.vanilla_skin_pack_redirect
        );
        reloaded.set_vanilla_skin_pack_redirect(None);
        save_version_config_to_directory(path, &reloaded)?;
        let cleared = load_version_config_from_directory(path)?;
        assert!(cleared.vanilla_skin_pack_redirect.is_none());
        assert!(
            cleared
                .file_redirections
                .iter()
                .all(|r| r.source != VANILLA_SKIN_PACK_REDIRECTION_SOURCE)
        );
        let raw = read_json_object(&path.join("config.json"))?;
        assert!(!raw.contains_key("vanilla_skin_pack_redirect"));
        assert_eq!(
            raw.get("network_hook"),
            Some(&serde_json::json!({"enabled":true}))
        );
        Ok(())
    }

    #[test]
    fn malformed_root_config_is_not_migrated_or_rewritten() -> Result<(), String> {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root_path = directory.path().join("config.json");
        std::fs::write(&root_path, "not-json").map_err(|error| error.to_string())?;

        assert!(load_version_config_from_directory(directory.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(root_path).map_err(|error| error.to_string())?,
            "not-json"
        );
        assert!(!bmcbl_config_path(directory.path()).exists());
        Ok(())
    }
}
