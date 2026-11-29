use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const PLUGIN_STATE_FILE: &str = ".bmcbl-plugin-state.toml";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PluginStateFile {
    #[serde(default)]
    layout_version: u32,
    #[serde(default)]
    plugins: BTreeMap<String, PluginStateEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PluginStateEntry {
    #[serde(default = "default_enabled")]
    enabled: bool,
    /// Uninstall was requested but the plugin root could not be removed yet
    /// (loaded native libraries or game Mods). Startup and lifecycle events
    /// retry this record instead of scanning plugin directories.
    #[serde(default)]
    pending_remove: bool,
}

fn default_enabled() -> bool {
    true
}

pub fn path(plugins_dir: &Path) -> PathBuf {
    plugins_dir.join(PLUGIN_STATE_FILE)
}

pub fn disabled(plugins_dir: &Path) -> BTreeSet<String> {
    read(plugins_dir)
        .map(|state| {
            state
                .plugins
                .into_iter()
                .filter_map(|(plugin_id, entry)| (!entry.enabled).then_some(plugin_id))
                .collect()
        })
        .unwrap_or_default()
}

pub fn pending_remove(plugins_dir: &Path) -> BTreeSet<String> {
    read(plugins_dir)
        .map(|state| {
            state
                .plugins
                .into_iter()
                .filter_map(|(plugin_id, entry)| entry.pending_remove.then_some(plugin_id))
                .collect()
        })
        .unwrap_or_default()
}

pub fn is_pending_remove(plugins_dir: &Path, plugin_id: &str) -> bool {
    read(plugins_dir)
        .ok()
        .and_then(|state| {
            state
                .plugins
                .get(plugin_id)
                .map(|entry| entry.pending_remove)
        })
        .unwrap_or(false)
}

pub fn set_enabled(plugins_dir: &Path, plugin_id: &str, enabled: bool) -> Result<()> {
    let mut state = read(plugins_dir)?;
    let pending_remove = {
        let entry = state
            .plugins
            .entry(plugin_id.to_string())
            .or_insert_with(|| PluginStateEntry {
                enabled: true,
                pending_remove: false,
            });
        entry.enabled = enabled;
        entry.pending_remove
    };
    if enabled && !pending_remove {
        state.plugins.remove(plugin_id);
    }
    write(plugins_dir, &state)
}

pub fn mark_pending_remove(plugins_dir: &Path, plugin_id: &str) -> Result<()> {
    let mut state = read(plugins_dir)?;
    let entry = state
        .plugins
        .entry(plugin_id.to_string())
        .or_insert_with(|| PluginStateEntry {
            enabled: true,
            pending_remove: false,
        });
    entry.enabled = false;
    entry.pending_remove = true;
    write(plugins_dir, &state)
}

pub fn clear_pending_remove(plugins_dir: &Path, plugin_id: &str) -> Result<()> {
    let mut state = read(plugins_dir)?;
    let remove = match state.plugins.get_mut(plugin_id) {
        Some(entry) => {
            entry.pending_remove = false;
            entry.enabled
        }
        None => false,
    };
    if remove {
        state.plugins.remove(plugin_id);
    }
    write(plugins_dir, &state)
}

pub fn remove(plugins_dir: &Path, plugin_id: &str) -> Result<()> {
    let mut state = read(plugins_dir)?;
    state.plugins.remove(plugin_id);
    write(plugins_dir, &state)
}

pub fn layout_version(plugins_dir: &Path) -> u32 {
    read(plugins_dir)
        .map(|state| state.layout_version)
        .unwrap_or(0)
}

pub fn set_layout_version(plugins_dir: &Path, version: u32) -> Result<()> {
    let mut state = read(plugins_dir)?;
    state.layout_version = version;
    write(plugins_dir, &state)
}

fn read(plugins_dir: &Path) -> Result<PluginStateFile> {
    let path = path(plugins_dir);
    if !path.exists() {
        return Ok(PluginStateFile::default());
    }
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

fn write(plugins_dir: &Path, state: &PluginStateFile) -> Result<()> {
    fs::create_dir_all(plugins_dir)
        .with_context(|| format!("create plugin state dir {}", plugins_dir.display()))?;
    let path = path(plugins_dir);
    let text = toml::to_string_pretty(state).context("serialize plugin state")?;
    let temp_path = path.with_extension("tmp");
    fs::write(&temp_path, text).with_context(|| format!("write {}", temp_path.display()))?;
    fs::rename(&temp_path, &path)
        .with_context(|| format!("replace {} with {}", path.display(), temp_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_state_roundtrips() {
        let root = unique_temp_dir("bmcbl-plugin-state");
        set_enabled(&root, "hello-plugin", false).expect("disable should persist");

        let disabled_plugins = disabled(&root);
        assert!(disabled_plugins.contains("hello-plugin"));

        set_enabled(&root, "hello-plugin", true).expect("enable should persist");
        assert!(!disabled(&root).contains("hello-plugin"));
    }

    #[test]
    fn pending_removal_survives_disable_and_layout_upgrades() {
        let root = unique_temp_dir("bmcbl-plugin-state");
        mark_pending_remove(&root, "hello-plugin").expect("mark pending");
        assert!(is_pending_remove(&root, "hello-plugin"));
        assert!(pending_remove(&root).contains("hello-plugin"));

        set_enabled(&root, "hello-plugin", true).expect("enable should not clear pending");
        assert!(is_pending_remove(&root, "hello-plugin"));

        clear_pending_remove(&root, "hello-plugin").expect("clear pending");
        assert!(!is_pending_remove(&root, "hello-plugin"));
        assert!(disabled(&root).is_empty());

        assert_eq!(layout_version(&root), 0);
        set_layout_version(&root, 2).expect("set layout");
        assert_eq!(layout_version(&root), 2);
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }
}
