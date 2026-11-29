//! Plugin-owned game mods and per-version approval of their exact payload.
//!
//! Payloads are content-addressed under `plugins/<plugin_id>/game-mods/<module>/<sha>.dll`
//! so an update never overwrites a DLL a running game may still have mapped.
//! Approvals live in the owning plugin's `data/approvals/game-mods.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context as _, Result as AnyResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::manifest::PluginManifest;
use super::paths::{self, PathKind, PluginRoot, ReparsePolicy};

const MAX_MODULE_BYTES: u64 = 32 * 1024 * 1024;
static SETTINGS: Mutex<()> = Mutex::new(());
// Publication is owned by the active GPUI PluginRegistry, not by scanning
// arbitrary plugin directories from the game-launch worker.
static ACTIVE: OnceLock<Mutex<Vec<(GameMod, u64)>>> = OnceLock::new();

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declaration {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) platform: Platform,
    pub(crate) phase: Phase,
    pub(crate) game_versions: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Platform {
    #[serde(rename = "windows-x86_64")]
    WindowsX64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Phase {
    Preload,
    Ready,
}

impl Declaration {
    pub(super) fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && self.name.len() <= 128
            && self.path.starts_with("game-mods/")
            && self.path.to_ascii_lowercase().ends_with(".dll")
            && !self.game_versions.is_empty()
            && self.game_versions.len() <= 32
            && self.game_versions.iter().all(|version| {
                version.len() <= 32
                    && version
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
    }
}

/// Installed payload mapping written by the package installer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct GameModIndex {
    #[serde(default)]
    pub(crate) modules: BTreeMap<String, GameModInstall>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct GameModInstall {
    /// Manifest `[[game_mods]].path` this payload was built from.
    pub(crate) declaration_path: String,
    pub(crate) sha256: String,
    /// Package-relative installed path (`game-mods/<module>/<sha>.dll`).
    pub(crate) file: String,
}

#[derive(Default, Serialize, Deserialize)]
struct ApprovalFile {
    #[serde(default)]
    versions: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GameMod {
    pub(crate) key: String,
    pub(crate) plugin: String,
    pub(crate) declaration: Declaration,
    pub(crate) sha256: String,
    pub(crate) payload: PathBuf,
    /// Installed path relative to the plugin root (`game-mods/...`).
    pub(crate) installed_relative: PathBuf,
    /// Owning plugin root; approvals and launch ownership are derived from it.
    pub(crate) root: PathBuf,
    /// Plugin icon shown in the manage-page Mod list, when the package ships one.
    pub(crate) icon_path: Option<PathBuf>,
}

impl GameMod {
    pub(crate) fn supports(&self, version: &str) -> bool {
        cfg!(target_arch = "x86_64")
            && self.declaration.game_versions.iter().any(|prefix| {
                version == prefix
                    || version
                        .strip_prefix(prefix)
                        .is_some_and(|suffix| suffix.starts_with('.'))
            })
    }

    pub(crate) fn enabled(&self, approvals: &BTreeMap<String, String>) -> bool {
        approvals.get(&self.key) == Some(&self.sha256)
    }
}

pub(super) fn prepare(manifest: &PluginManifest) -> Vec<GameMod> {
    if manifest.game_mods.is_empty() {
        return Vec::new();
    }
    let root = PluginRoot::from_manifest(manifest);
    let index = read_index(&root).unwrap_or_else(|error| {
        tracing::warn!(plugin = %manifest.id, %error, "invalid game Mod index");
        GameModIndex::default()
    });
    manifest.game_mods.iter().filter_map(|declaration| {
        let result = (|| -> AnyResult<GameMod> {
            let install = index
                .modules
                .get(&declaration.id)
                .filter(|install| install.declaration_path == declaration.path);
            let (payload, installed_relative) = if let Some(install) = install {
                let relative = paths::validate_relative_path(&install.file, PathKind::File)?;
                let payload = root.resolve_existing(&relative, PathKind::File, ReparsePolicy::Reject)?;
                (payload, relative)
            } else {
                // Legacy or development install: payload still sits at its declared path.
                let payload = root.resolve_existing(
                    &declaration.path,
                    PathKind::File,
                    ReparsePolicy::Contain,
                )?;
                (payload, PathBuf::from(&declaration.path))
            };
            let mut bytes = Vec::new();
            fs::File::open(&payload)?
                .take(MAX_MODULE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() as u64 <= MAX_MODULE_BYTES && is_x64_dll(&bytes),
                "expected an x64 PE DLL under 32 MiB"
            );
            let sha256 = bmcbl_plugin_runtime::engine::wasm_sha256_hex(&bytes);
            if let Some(install) = install {
                anyhow::ensure!(
                    install.sha256 == sha256,
                    "installed game Mod payload does not match its index"
                );
            }
            Ok(GameMod {
                key: format!("{}/{}", manifest.id, declaration.id),
                plugin: manifest.name.clone(),
                declaration: declaration.clone(),
                sha256,
                payload,
                installed_relative,
                root: root.root().to_path_buf(),
                icon_path: manifest.icon_path().filter(|path| path.exists()),
            })
        })();
        match result {
            Ok(game_mod) => Some(game_mod),
            Err(error) => {
                tracing::warn!(plugin = %manifest.id, module = %declaration.id, %error, "invalid plugin game mod");
                None
            }
        }
    }).collect()
}

fn is_x64_dll(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"MZ") {
        return false;
    }
    let Some(offset) = bytes
        .get(60..64)
        .and_then(|value| value.try_into().ok())
        .map(u32::from_le_bytes)
    else {
        return false;
    };
    let start = offset as usize;
    let Some(header) = bytes.get(start..start.saturating_add(24)) else {
        return false;
    };
    header.starts_with(b"PE\0\0\x64\x86") && (header[23] & 0x20) != 0
}

/// Immutable, per-launch description of a verified DLL already installed under
/// `plugins/<plugin_id>/game-mods`. This is *not* a staging path.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct LaunchModule {
    pub plugin_id: String,
    pub module_id: String,
    pub plugin_generation: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub platform: &'static str,
    pub phase: &'static str,
    pub relative_path: String,
}

#[derive(Clone, Debug)]
pub(crate) struct LaunchPlan {
    pub plugins_root: PathBuf,
    pub modules: Vec<LaunchModule>,
    /// Host-only runtime generation; never sent over the wire.
    pub runtime_generations: BTreeMap<String, u64>,
}

/// Refresh on registry activation/reload/shutdown. Only enabled, successfully
/// activated WASM plugins may request an associated native DLL.
pub(crate) fn publish_active(mods: Vec<(GameMod, u64)>) {
    *ACTIVE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = mods;
}

/// version_id is the launcher installation folder, whereas game_version is
/// the Minecraft executable version. Approval keys use version_id; runtime
/// compatibility matching uses game_version.
pub(crate) fn launch_plan(version_id: &str, game_version: &str) -> Result<Option<LaunchPlan>, String> {
    let live = ACTIVE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if live.is_empty() {
        return Ok(None);
    }
    let plugins_root = live
        .iter()
        .find_map(|(game_mod, _)| game_mod.root.parent().map(Path::to_path_buf))
        .ok_or_else(|| "plugin root has no parent".to_string())?
        .canonicalize()
        .map_err(|error| format!("cannot resolve installed plugin root: {error}"))?;
    let disabled = super::state::disabled(&plugins_root);
    let mut approvals = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut generations = BTreeMap::<String, Uuid>::new();
    let mut runtime_generations = BTreeMap::<String, u64>::new();
    let mut modules = Vec::new();
    for (game_mod, runtime_generation) in &live {
        if !game_mod.supports(game_version) {
            continue;
        }
        let Some((plugin_id, module_id)) = game_mod.key.split_once('/') else {
            continue;
        };
        let expected_plugin_root = plugins_root.join(plugin_id);
        let Ok(canonical_root) = game_mod.root.canonicalize() else {
            continue;
        };
        if canonical_root != expected_plugin_root
            || disabled.contains(plugin_id)
            || !valid_module_id(plugin_id)
            || !valid_module_id(module_id)
        {
            continue;
        }
        if !approvals.contains_key(plugin_id) {
            let root = match PluginRoot::at(game_mod.root.clone(), plugin_id) {
                Ok(root) => root,
                Err(_) => continue,
            };
            match read_approvals(&root, version_id) {
                Ok(entries) => {
                    approvals.insert(plugin_id.to_string(), entries);
                }
                Err(error) => return Err(error),
            }
        }
        let approved = approvals
            .get(plugin_id)
            .and_then(|entries| entries.get(module_id))
            == Some(&game_mod.sha256);
        if !approved {
            continue;
        }
        let path = game_mod.payload.canonicalize();
        let Ok(path) = path else { continue };
        if !path.starts_with(&canonical_root)
            || !path.is_file()
            || !game_mod.installed_relative.starts_with("game-mods/")
            || !game_mod.declaration.path.starts_with("game-mods/")
        {
            continue;
        }
        let bytes = match verified_payload(&path, &game_mod.sha256) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(plugin_id, module_id, %error, "approved game Mod changed before launch; refusing load");
                continue;
            }
        };
        let generation = generations
            .entry(plugin_id.to_string())
            .or_insert_with(Uuid::new_v4);
        runtime_generations.insert(plugin_id.to_string(), *runtime_generation);
        modules.push(LaunchModule {
            plugin_id: plugin_id.to_string(),
            module_id: module_id.to_string(),
            plugin_generation: generation.to_string(),
            sha256: game_mod.sha256.clone(),
            size_bytes: bytes.len() as u64,
            platform: "windows-x86_64",
            phase: match game_mod.declaration.phase {
                Phase::Preload => "preload",
                Phase::Ready => "ready",
            },
            relative_path: game_mod.installed_relative.to_string_lossy().replace('\\', "/"),
        });
    }
    if modules.is_empty() {
        return Ok(None);
    }
    // A launch_plan is a single <=64 KiB frame; enforce its limit when serializing.
    modules.sort_by(|a, b| (&a.plugin_id, &a.module_id).cmp(&(&b.plugin_id, &b.module_id)));
    if modules.len() > 256 {
        return Err("virtual Mod launch plan contains more than 256 modules".to_string());
    }
    Ok(Some(LaunchPlan { plugins_root, modules, runtime_generations }))
}

fn valid_module_id(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.bytes().next().is_some_and(|ch| ch.is_ascii_lowercase())
        && !value.ends_with('-')
        && !value.contains("--")
        && value.bytes().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
}

fn verified_payload(path: &std::path::Path, expected_hash: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|error| format!("open Mod payload: {error}"))?
        .take(MAX_MODULE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read Mod payload: {error}"))?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_MODULE_BYTES || !is_x64_dll(&bytes) {
        return Err("invalid or oversized Windows x64 DLL".into());
    }
    if bmcbl_plugin_runtime::engine::wasm_sha256_hex(&bytes) != expected_hash {
        return Err("HASH_MISMATCH: approved DLL bytes changed".into());
    }
    Ok(bytes)
}

fn version_key(version: &str) -> String {
    paths::sha256_text(version)
}

pub(super) fn read_index(root: &PluginRoot) -> AnyResult<GameModIndex> {
    match fs::read(root.game_mod_index()) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("parse {}", root.game_mod_index().display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(GameModIndex::default()),
        Err(error) => Err(error).with_context(|| format!("read {}", root.game_mod_index().display())),
    }
}

pub(super) fn write_index(root: &PluginRoot, index: &GameModIndex) -> Result<(), String> {
    crate::core::version::game_info::write_json_atomically(&root.game_mod_index(), index)
}

fn read_approvals(root: &PluginRoot, version: &str) -> Result<BTreeMap<String, String>, String> {
    Ok(read_approval_file(root)?
        .versions
        .get(&version_key(version))
        .cloned()
        .unwrap_or_default())
}

fn read_approval_file(root: &PluginRoot) -> Result<ApprovalFile, String> {
    let path = root.game_mod_approvals();
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ApprovalFile::default()),
        Err(error) => Err(error.to_string()),
    }
}

/// Legacy migration: merge an approval that was already keyed by version hash.
pub(super) fn merge_approval(
    root: &PluginRoot,
    version_hash: &str,
    module_id: &str,
    sha256: &str,
) -> Result<(), String> {
    let path = root.game_mod_approvals();
    let mut file = read_approval_file(root)?;
    file.versions
        .entry(version_hash.to_string())
        .or_default()
        .insert(module_id.to_string(), sha256.to_string());
    crate::core::version::game_info::write_json_atomically(&path, &file)
}

fn write_approvals(
    root: &PluginRoot,
    version: &str,
    approvals: &BTreeMap<String, String>,
) -> Result<(), String> {
    let path = root.game_mod_approvals();
    let mut file: ApprovalFile = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ApprovalFile::default(),
        Err(error) => return Err(error.to_string()),
    };
    let key = version_key(version);
    if approvals.is_empty() {
        file.versions.remove(&key);
    } else {
        file.versions.insert(key, approvals.clone());
    }
    crate::core::version::game_info::write_json_atomically(&path, &file)
}

/// Merged `plugin/module -> sha` map for one installed game version.
pub(crate) fn approvals(version: &str) -> Result<BTreeMap<String, String>, String> {
    approvals_for_version(version)
}

pub(crate) fn approvals_for_version(version: &str) -> Result<BTreeMap<String, String>, String> {
    let live = ACTIVE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut merged = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (game_mod, _) in &live {
        let Some((plugin_id, _)) = game_mod.key.split_once('/') else {
            continue;
        };
        if !seen.insert(plugin_id.to_string()) {
            continue;
        }
        let Ok(root) = PluginRoot::at(game_mod.root.clone(), plugin_id) else {
            continue;
        };
        for (module_id, sha) in read_approvals(&root, version)? {
            merged.insert(format!("{plugin_id}/{module_id}"), sha);
        }
    }
    Ok(merged)
}

pub(crate) fn set_enabled(
    version: &str,
    game_mod: &GameMod,
    enabled: bool,
) -> Result<BTreeMap<String, String>, String> {
    let _guard = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let (plugin_id, module_id) = game_mod
        .key
        .split_once('/')
        .ok_or_else(|| "invalid game Mod key".to_string())?;
    let root = PluginRoot::at(game_mod.root.clone(), plugin_id)
        .map_err(|error| error.to_string())?;
    let mut approvals = read_approvals(&root, version)?;
    if enabled {
        verified_payload(&game_mod.payload, &game_mod.sha256)?;
        approvals.insert(module_id.to_string(), game_mod.sha256.clone());
    } else {
        approvals.remove(module_id);
    }
    write_approvals(&root, version, &approvals)?;
    approvals_for_version(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(index: &mut GameModIndex, id: &str, path: &str, sha: &str) {
        index.modules.insert(
            id.to_string(),
            GameModInstall {
                declaration_path: path.to_string(),
                sha256: sha.to_string(),
                file: format!("game-mods/{id}/{sha}.dll"),
            },
        );
    }

    #[test]
    fn index_roundtrips_and_rejects_invalid_paths() {
        let mut index = GameModIndex::default();
        install(&mut index, "hello-mod", "game-mods/hello.dll", "a".repeat(64).as_str());
        let text = serde_json::to_string(&index).unwrap();
        let parsed: GameModIndex = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed.modules["hello-mod"].file,
            format!("game-mods/hello-mod/{}.dll", "a".repeat(64))
        );
        assert!(paths::validate_relative_path("../escape.dll", PathKind::File).is_err());
    }

    #[test]
    fn approvals_are_scoped_to_one_plugin_root() {
        let base = std::env::temp_dir().join(format!(
            "bmcbl-game-mod-approvals-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let root = PluginRoot::new(&base, "hello-plugin").expect("root");
        root.ensure_root().expect("create root");
        let sha = "a".repeat(64);
        let mut entries = BTreeMap::new();
        entries.insert("hello-mod".to_string(), sha.clone());
        write_approvals(&root, "/worlds/one", &entries).expect("write approvals");
        assert_eq!(read_approvals(&root, "/worlds/one").unwrap()["hello-mod"], sha);
        assert!(read_approvals(&root, "/worlds/two").unwrap().is_empty());
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn prepare_prefers_the_content_addressed_index() {
        let base = std::env::temp_dir().join(format!(
            "bmcbl-game-mod-index-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let root = PluginRoot::new(&base, "hello-plugin").expect("root");
        root.ensure_root().expect("create root");
        let dll = fake_x64_dll();
        let sha = paths::sha256_bytes(&dll);
        let installed = root
            .ensure_dir(Path::new("game-mods/hello-mod"))
            .expect("game mod dir")
            .join(format!("{sha}.dll"));
        std::fs::write(&installed, &dll).expect("dll");
        let mut index = GameModIndex::default();
        install(&mut index, "hello-mod", "game-mods/hello.dll", &sha);
        write_index(&root, &index).expect("index");

        let manifest_text = format!(
            r#"
schema_version = 1
id = "hello-plugin"
name = "Hello"
version = "0.1.0"
api_version = "{}"
entry = "plugin.wasm"
[[game_mods]]
id = "hello-mod"
name = "Hello"
path = "game-mods/hello.dll"
platform = "windows-x86_64"
phase = "preload"
game_versions = ["1.26.60"]
"#,
            bmcbl_plugin_api::API_VERSION
        );
        let manifest = PluginManifest::parse(root.root(), &manifest_text).expect("manifest");
        assert_eq!(manifest.game_mods.len(), 1, "declaration should parse");
        let index = read_index(&root).expect("index read");
        assert!(index.modules.contains_key("hello-mod"), "index entry");
        let relative = paths::validate_relative_path(
            &index.modules["hello-mod"].file,
            PathKind::File,
        )
        .expect("index path");
        assert!(
            root.resolve_existing(&relative, PathKind::File, ReparsePolicy::Reject)
                .is_ok(),
            "index payload resolves"
        );
        let mods = prepare(&manifest);
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].sha256, sha);
        assert_eq!(
            mods[0].installed_relative,
            PathBuf::from(format!("game-mods/hello-mod/{sha}.dll"))
        );
        assert_eq!(mods[0].payload, installed.canonicalize().expect("canonical payload"));
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    fn fake_x64_dll() -> Vec<u8> {
        let mut dll = vec![0_u8; 0x100];
        dll[0..2].copy_from_slice(b"MZ");
        dll[60..64].copy_from_slice(&0x80_u32.to_le_bytes());
        dll[0x80..0x84].copy_from_slice(b"PE\0\0");
        dll[0x84..0x86].copy_from_slice(&[0x64, 0x86]);
        dll[0x80 + 23] = 0x20;
        dll
    }
}
