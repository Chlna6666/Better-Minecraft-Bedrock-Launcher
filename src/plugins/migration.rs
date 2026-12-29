//! 一次性插件布局迁移。
//!
//! 旧版本把原生库、游戏 Mod 批准和 KV 数据放在全局目录；新布局把它们收进
//! `plugins/<plugin_id>/`。迁移只在启动时执行一次（由状态文件的
//! `layout_version` 标记），失败时保留旧数据并在下次启动重试，不做周期扫描。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::manifest::PluginManifest;
use super::paths::{self, PluginRoot};

const LAYOUT_VERSION: u32 = 2;

pub(crate) fn migrate_once(plugins_dir: &Path, package_cache_dir: &Path) {
    if plugins_dir != crate::utils::file_ops::bmcbl_subdir("plugins") {
        // Test or portable registries must never touch the process-wide legacy
        // state directories.
        return;
    }
    if super::state::layout_version(plugins_dir) >= LAYOUT_VERSION {
        return;
    }
    match migrate(
        plugins_dir,
        &crate::utils::file_ops::state_subdir("plugin-native"),
        &crate::utils::file_ops::state_subdir("plugin-game-mods"),
        &package_cache_dir.join("storage"),
    ) {
        Ok(()) => {
            if let Err(error) = super::state::set_layout_version(plugins_dir, LAYOUT_VERSION) {
                warn!(%error, "failed to record plugin layout version");
                return;
            }
            super::cleanup::cleanup_pending_once();
            info!("plugin layout migrated to v{LAYOUT_VERSION}");
        }
        Err(error) => {
            warn!(error = %format!("{error:#}"), "plugin layout migration is incomplete; retrying next start");
        }
    }
}

fn migrate(
    plugins_dir: &Path,
    legacy_native: &Path,
    legacy_game_mods: &Path,
    legacy_storage: &Path,
) -> Result<()> {
    let installed = installed_plugins(plugins_dir);
    migrate_native(&installed, legacy_native)?;
    migrate_game_mod_approvals(&installed, legacy_game_mods)?;
    migrate_storage(&installed, legacy_storage)?;
    Ok(())
}

pub(crate) fn installed_plugins(plugins_dir: &Path) -> BTreeMap<String, PluginManifest> {
    let pending = super::state::pending_remove(plugins_dir);
    let mut installed = BTreeMap::new();
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return installed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".bmcbl-plugin-") || pending.contains(name.as_ref()) {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match PluginManifest::load_from_dir(&path) {
            Ok(manifest) if manifest.id == name => {
                installed.insert(manifest.id.clone(), manifest);
            }
            Ok(manifest) => warn!(
                directory = %name,
                plugin_id = %manifest.id,
                "skip plugin whose directory name does not match its id"
            ),
            Err(_) => {}
        }
    }
    installed
}

fn migrate_native(installed: &BTreeMap<String, PluginManifest>, legacy_root: &Path) -> Result<()> {
    if !legacy_root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(legacy_root)
        .with_context(|| format!("read {}", legacy_root.display()))?
        .flatten()
    {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        if name.ends_with(".removed") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        let Some(manifest) = installed.get(name.as_ref()) else {
            // No installed plugin owns this native state; drop the orphan.
            let _ = fs::remove_dir_all(&path);
            continue;
        };
        let root = PluginRoot::from_manifest(manifest);
        if let Err(error) = migrate_native_plugin(&root, &path) {
            warn!(plugin_id = %manifest.id, error = %format!("{error:#}"), "native state migration is incomplete");
            continue;
        }
        let _ = fs::remove_dir(&path);
    }
    let _ = fs::remove_dir(legacy_root);
    Ok(())
}

fn migrate_native_plugin(root: &PluginRoot, legacy: &Path) -> Result<()> {
    let library = paths::native_library_name();
    let mut approvals = Vec::new();
    // Libraries first so approval markers only reference verified payloads.
    for entry in fs::read_dir(legacy)
        .with_context(|| format!("read {}", legacy.display()))?
        .flatten()
    {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        if name == "approved" {
            approvals = fs::read_dir(&path)
                .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
                .unwrap_or_default();
            continue;
        }
        if name.len() != 64 || !path.is_dir() {
            continue;
        }
        let source = path.join(&library);
        let digest = paths::sha256_file(&source, paths::MAX_NATIVE_MODULE_BYTES)
            .with_context(|| format!("verify {}", source.display()))?;
        if digest != name {
            bail!(
                "native payload {} does not match its digest",
                source.display()
            );
        }
        let target = root.native_module(&name)?;
        if !target.exists() {
            if let Some(parent) = target.parent() {
                root.ensure_dir(
                    parent
                        .strip_prefix(root.root())
                        .context("native target outside plugin root")?,
                )?;
            }
            move_file(&source, &target)?;
        }
        let _ = fs::remove_dir_all(&path);
    }
    for marker in approvals {
        let sha = marker.to_string_lossy();
        let Ok(module) = root.native_module(&sha) else {
            continue;
        };
        if !module.is_file() {
            continue;
        }
        if paths::sha256_file(&module, paths::MAX_NATIVE_MODULE_BYTES)? != sha {
            continue;
        }
        let directory = root.ensure_dir(
            Path::new(paths::DATA_DIR)
                .join(paths::APPROVALS_DIR)
                .join(paths::NATIVE_APPROVALS_DIR),
        )?;
        fs::write(directory.join(sha.as_ref()), [])
            .with_context(|| format!("write native approval for {sha}"))?;
    }
    let _ = fs::remove_dir_all(legacy.join("approved"));
    Ok(())
}

fn migrate_game_mod_approvals(
    installed: &BTreeMap<String, PluginManifest>,
    legacy_root: &Path,
) -> Result<()> {
    if !legacy_root.is_dir() {
        return Ok(());
    }
    let mut prepared = BTreeMap::<String, Vec<super::game_mods::GameMod>>::new();
    for entry in fs::read_dir(legacy_root)
        .with_context(|| format!("read {}", legacy_root.display()))?
        .flatten()
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let version_hash = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        if version_hash.len() != 64 {
            let _ = fs::remove_file(&path);
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(approvals) = serde_json::from_slice::<BTreeMap<String, String>>(&bytes) else {
            warn!(path = %path.display(), "drop unreadable legacy game Mod approvals");
            let _ = fs::remove_file(&path);
            continue;
        };
        for (key, sha) in approvals {
            let Some((plugin_id, module_id)) = key.split_once('/') else {
                continue;
            };
            let Some(manifest) = installed.get(plugin_id) else {
                continue;
            };
            let game_mods = prepared
                .entry(plugin_id.to_string())
                .or_insert_with(|| super::game_mods::prepare(manifest));
            let Some(game_mod) = game_mods
                .iter()
                .find(|game_mod| game_mod.declaration.id == module_id)
            else {
                continue;
            };
            if game_mod.sha256 != sha {
                continue;
            }
            let root = PluginRoot::from_manifest(manifest);
            if let Err(error) =
                super::game_mods::merge_approval(&root, &version_hash, module_id, &sha)
            {
                warn!(plugin_id, module_id, %error, "merge legacy game Mod approval");
            }
        }
        let _ = fs::remove_file(&path);
    }
    let _ = fs::remove_dir(legacy_root);
    Ok(())
}

fn migrate_storage(installed: &BTreeMap<String, PluginManifest>, legacy_root: &Path) -> Result<()> {
    if !legacy_root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(legacy_root)
        .with_context(|| format!("read {}", legacy_root.display()))?
        .flatten()
    {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((_, manifest)) = installed
            .iter()
            .find(|(plugin_id, _)| super::runtime::sanitize_storage_segment(plugin_id) == name)
        else {
            let _ = fs::remove_dir_all(&path);
            continue;
        };
        if !path.is_dir() {
            continue;
        }
        let root = PluginRoot::from_manifest(manifest);
        let target = root.ensure_dir(Path::new(paths::DATA_DIR).join(paths::KV_DIR))?;
        for file in fs::read_dir(&path)
            .with_context(|| format!("read {}", path.display()))?
            .flatten()
        {
            let source = file.path();
            if !source.is_file() {
                continue;
            }
            let destination = target.join(file.file_name());
            if destination.exists() {
                let _ = fs::remove_file(&source);
                continue;
            }
            move_file(&source, &destination)?;
        }
        let _ = fs::remove_dir_all(&path);
    }
    let _ = fs::remove_dir(&legacy_root);
    Ok(())
}

fn move_file(source: &Path, target: &Path) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(source, target)
                .with_context(|| format!("copy {} to {}", source.display(), target.display()))?;
            fs::remove_file(source).with_context(|| format!("remove {}", source.display()))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }

    fn manifest_text(id: &str, game_mod: bool) -> String {
        let mut manifest = format!(
            r#"
schema_version = 1
id = "{id}"
name = "Fixture"
version = "0.1.0"
api_version = "{}"
entry = "plugin.wasm"
"#,
            bmcbl_plugin_api::API_VERSION
        );
        if game_mod {
            manifest.push_str(
                r#"
[[game_mods]]
id = "hello-mod"
name = "Hello"
path = "game-mods/hello.dll"
platform = "windows-x86_64"
phase = "preload"
game_versions = ["1.26.60"]
"#,
            );
        }
        manifest
    }

    fn write_manifest(root: &Path, id: &str, game_mod: bool) {
        fs::write(root.join("plugin.toml"), manifest_text(id, game_mod)).expect("write manifest");
        fs::write(root.join("plugin.wasm"), b"wasm").expect("write wasm");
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

    #[test]
    fn migrates_legacy_native_approvals_game_mods_and_storage_once() {
        let base = unique_temp_dir("bmcbl-plugin-migration");
        let plugins_dir = base.join("plugins");
        let plugin_dir = plugins_dir.join("hello-plugin");
        fs::create_dir_all(&plugin_dir).expect("plugin dir");
        write_manifest(&plugin_dir, "hello-plugin", true);

        let native = b"native-bytes";
        let native_sha = paths::sha256_bytes(native);
        let legacy_native = base.join("plugin-native");
        let legacy_plugin_native = legacy_native.join("hello-plugin");
        fs::create_dir_all(legacy_plugin_native.join(&native_sha)).expect("legacy native");
        fs::write(
            legacy_plugin_native
                .join(&native_sha)
                .join(paths::native_library_name()),
            native,
        )
        .expect("native payload");
        fs::create_dir_all(legacy_plugin_native.join("approved")).expect("approved");
        fs::write(legacy_plugin_native.join("approved").join(&native_sha), []).expect("approval");

        let dll = fake_x64_dll();
        let mod_sha = paths::sha256_bytes(&dll);
        fs::create_dir_all(plugin_dir.join("game-mods")).expect("game mods");
        fs::write(plugin_dir.join("game-mods/hello.dll"), &dll).expect("game mod payload");
        let version = "/versions/hello";
        let version_hash = paths::sha256_text(version);
        let legacy_game_mods = base.join("plugin-game-mods");
        fs::create_dir_all(&legacy_game_mods).expect("legacy game mods");
        fs::write(
            legacy_game_mods.join(format!("{version_hash}.json")),
            serde_json::to_vec(&BTreeMap::from([(
                "hello-plugin/hello-mod".to_string(),
                mod_sha.clone(),
            )]))
            .expect("approval json"),
        )
        .expect("legacy approval");

        let legacy_storage = base.join("cache/plugins/storage");
        fs::create_dir_all(legacy_storage.join("hello-plugin")).expect("legacy storage");
        fs::write(legacy_storage.join("hello-plugin/kv-abc"), b"value").expect("kv");

        migrate(
            &plugins_dir,
            &legacy_native,
            &legacy_game_mods,
            &legacy_storage,
        )
        .expect("migration");

        assert_eq!(
            fs::read(
                plugin_dir
                    .join("native")
                    .join(&native_sha)
                    .join(paths::native_library_name())
            )
            .expect("migrated native"),
            native
        );
        assert!(
            plugin_dir
                .join("data/approvals/native")
                .join(&native_sha)
                .is_file()
        );
        let approvals: serde_json::Value = serde_json::from_slice(
            &fs::read(plugin_dir.join("data/approvals/game-mods.json")).expect("approvals"),
        )
        .expect("approvals json");
        assert_eq!(approvals["versions"][&version_hash]["hello-mod"], mod_sha);
        assert_eq!(
            fs::read(plugin_dir.join("data/kv/kv-abc")).expect("migrated kv"),
            b"value"
        );
        assert!(!legacy_native.exists());
        assert!(!legacy_game_mods.exists());
        assert!(!legacy_storage.exists());

        // Idempotent: the legacy roots are gone and the new layout is untouched.
        migrate(
            &plugins_dir,
            &legacy_native,
            &legacy_game_mods,
            &legacy_storage,
        )
        .expect("second migration");
        fs::remove_dir_all(&base).expect("cleanup");
    }
}
