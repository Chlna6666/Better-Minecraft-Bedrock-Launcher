use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use toml_edit::{DocumentMut, Entry};
use tracing::warn;

use super::paths::{self, PathKind, PluginRoot};

pub const CURRENT_API_VERSION: &str = bmcbl_plugin_api::API_VERSION;
pub const PLUGIN_MANIFEST_FILE: &str = "plugin.toml";
pub const DEFAULT_ENTRY: &str = "plugin.wasm";
pub const PLUGIN_PACKAGE_EXTENSION: &str = "bmcblx";
pub const PLUGIN_USER_CONFIG_FILE: &str = "config.toml";
pub const CURRENT_SCHEMA_VERSION: u32 = bmcbl_plugin_api::MANIFEST_SCHEMA_VERSION;
pub const DEFAULT_HTTP_LIMIT_BYTES: u64 = 512 * 1024;
pub const DEFAULT_RESOURCE_LIMIT_BYTES: u64 = 1024 * 1024;
pub const DEFAULT_STORAGE_LIMIT_BYTES: u64 = 1024 * 1024;
pub const HARD_HTTP_LIMIT_BYTES: u64 = 1024 * 1024;
pub const HARD_RESOURCE_LIMIT_BYTES: u64 = 4 * 1024 * 1024;
pub const HARD_STORAGE_LIMIT_BYTES: u64 = 8 * 1024 * 1024;
const PENDING_BACKUP_FILE: &str = ".bmcbl-plugin-backup";
const TRANSACTION_PREFIX: &str = ".bmcbl-plugin-transaction-";
const MAX_VERIFIED_PACKAGE: u64 = 256 * 1024 * 1024;
const MAX_PACKAGE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_GAME_MOD_BYTES: u64 = 32 * 1024 * 1024;
const SHA256_PREFIX: &str = "sha256:";
static PACKAGE_INSTALL: Mutex<()> = Mutex::new(());

#[derive(Debug, Serialize, Deserialize)]
struct InstallTransaction {
    plugin_id: String,
    staged_dir: PathBuf,
    backup_dir: PathBuf,
    /// SHA-256 of the new `plugin.toml`; its presence in the root is the commit point.
    manifest_hash: String,
    /// Relative paths whose previous file was moved into `backup_dir`.
    replacements: Vec<String>,
    /// Relative paths that did not exist before this update.
    installed: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum PluginCapability {
    UiPage,
    UiWindow,
    UiHook,
    EventGlobal,
    Toast,
    NetworkHttp,
    ClipboardRead,
    ClipboardWrite,
    ExternalOpen,
    ResourceRead,
    StorageKv,
    TaskProgress,
    ConfigRead,
    ConfigWrite,
    DownloadStart,
    GameModCall,
}

impl PluginCapability {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ui.page" => Some(Self::UiPage),
            "ui.window" => Some(Self::UiWindow),
            "ui.hook" => Some(Self::UiHook),
            "event.global" => Some(Self::EventGlobal),
            "toast" => Some(Self::Toast),
            "network.http" => Some(Self::NetworkHttp),
            "clipboard.read" => Some(Self::ClipboardRead),
            "clipboard.write" => Some(Self::ClipboardWrite),
            "external.open" => Some(Self::ExternalOpen),
            "resource.read" => Some(Self::ResourceRead),
            "storage.kv" => Some(Self::StorageKv),
            "task.progress" => Some(Self::TaskProgress),
            "config.read" => Some(Self::ConfigRead),
            "config.write" => Some(Self::ConfigWrite),
            "download.start" => Some(Self::DownloadStart),
            "game-mod.call" => Some(Self::GameModCall),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UiPage => "ui.page",
            Self::UiWindow => "ui.window",
            Self::UiHook => "ui.hook",
            Self::EventGlobal => "event.global",
            Self::Toast => "toast",
            Self::NetworkHttp => "network.http",
            Self::ClipboardRead => "clipboard.read",
            Self::ClipboardWrite => "clipboard.write",
            Self::ExternalOpen => "external.open",
            Self::ResourceRead => "resource.read",
            Self::StorageKv => "storage.kv",
            Self::TaskProgress => "task.progress",
            Self::ConfigRead => "config.read",
            Self::ConfigWrite => "config.write",
            Self::DownloadStart => "download.start",
            Self::GameModCall => "game-mod.call",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PluginLoadOrder {
    Startup,
}

impl Default for PluginLoadOrder {
    fn default() -> Self {
        Self::Startup
    }
}

/// Opt-in desktop workspace presentation. This extension is package metadata,
/// so older 1.0.0 component binaries retain their existing ABI and form layout.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceLayout {
    /// Input action prefixes whose controls use the shared plain-text editor.
    #[serde(default)]
    pub multiline_inputs: Vec<String>,
    /// Optional column descriptions enable a compact desktop table pane.
    #[serde(default)]
    pub table_columns: Vec<WorkspaceTableColumn>,
    /// Center a single-pane document-open or empty state within available height.
    #[serde(default)]
    pub centered_when_empty: bool,
    /// Stack a full-width results table above a two-column comparison editor.
    #[serde(default)]
    pub stacked_table: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTableColumn {
    pub title: String,
    /// Fixed-width semantic columns (for example status); otherwise share remaining width.
    #[serde(default)]
    pub width: Option<u16>,
    /// Optional minimum pane width before showing a nonessential column.
    #[serde(default)]
    pub hide_below: Option<u16>,
}

#[derive(Clone, Debug, Deserialize)]
struct RawPluginManifest {
    schema_version: u32,
    id: String,
    name: String,
    version: String,
    api_version: String,
    #[serde(default = "default_entry")]
    entry: String,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    load_order: PluginLoadOrder,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    readme: Option<String>,
    #[serde(default)]
    readme_locales: BTreeMap<String, String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    lang_dir: Option<String>,
    #[serde(default)]
    config_default: Option<String>,
    #[serde(default)]
    config_schema: Option<String>,
    #[serde(default)]
    package_hash: Option<String>,
    #[serde(default)]
    permissions: RawPluginPermissions,
    #[serde(default)]
    limits: RawPluginLimits,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    game_mods: Vec<super::game_mods::Declaration>,
    #[serde(default)]
    workspaces: BTreeMap<String, WorkspaceLayout>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RawPluginPermissions {
    #[serde(default)]
    network: RawAllowList,
    #[serde(default)]
    resource: RawAllowList,
    #[serde(default)]
    external: RawAllowList,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RawAllowList {
    #[serde(default)]
    allow: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RawPluginLimits {
    #[serde(default)]
    max_http_bytes: Option<u64>,
    #[serde(default)]
    max_resource_bytes: Option<u64>,
    #[serde(default)]
    max_storage_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginPermissions {
    pub network_allow: Vec<String>,
    pub resource_allow: Vec<String>,
    pub external_allow: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginLimits {
    pub max_http_bytes: u64,
    pub max_resource_bytes: u64,
    pub max_storage_bytes: u64,
}

impl Default for PluginLimits {
    fn default() -> Self {
        Self {
            max_http_bytes: DEFAULT_HTTP_LIMIT_BYTES,
            max_resource_bytes: DEFAULT_RESOURCE_LIMIT_BYTES,
            max_storage_bytes: DEFAULT_STORAGE_LIMIT_BYTES,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    pub entry: String,
    pub authors: Vec<String>,
    pub description: Option<String>,
    pub website: Option<String>,
    pub license: Option<String>,
    pub load_order: PluginLoadOrder,
    pub tags: Vec<String>,
    pub readme: Option<String>,
    pub readme_locales: BTreeMap<String, String>,
    pub icon: Option<String>,
    pub lang_dir: Option<String>,
    pub config_default: Option<String>,
    pub config_schema: Option<String>,
    pub package_hash: Option<String>,
    pub network_allowlist: Vec<String>,
    pub permissions: PluginPermissions,
    pub limits: PluginLimits,
    pub dependencies: BTreeMap<String, String>,
    pub capabilities: BTreeSet<PluginCapability>,
    pub workspaces: BTreeMap<String, WorkspaceLayout>,
    pub(crate) game_mods: Vec<super::game_mods::Declaration>,
    pub root_dir: PathBuf,
    pub pending_backup_dir: Option<PathBuf>,
}

impl PluginManifest {
    pub fn load_from_dir(root_dir: impl AsRef<Path>) -> Result<Self> {
        let root_dir = root_dir.as_ref();
        let manifest_path = root_dir.join(PLUGIN_MANIFEST_FILE);
        let content = fs::read_to_string(&manifest_path)
            .with_context(|| format!("read plugin manifest {}", manifest_path.display()))?;
        Self::parse(root_dir, &content)
            .with_context(|| format!("parse plugin manifest {}", manifest_path.display()))
    }

    pub fn parse(root_dir: impl AsRef<Path>, content: &str) -> Result<Self> {
        let raw: RawPluginManifest = toml::from_str(content)?;
        validate_plugin_id(&raw.id)?;

        if raw.api_version != CURRENT_API_VERSION {
            bail!(
                "unsupported plugin api_version {}, expected {}; rebuild the component and package",
                raw.api_version,
                CURRENT_API_VERSION
            );
        }

        if raw.schema_version != CURRENT_SCHEMA_VERSION {
            bail!(
                "unsupported plugin schema_version {}, expected {}; rebuild the package",
                raw.schema_version,
                CURRENT_SCHEMA_VERSION
            );
        }

        if raw.name.trim().is_empty() {
            bail!("plugin name must not be empty");
        }

        if raw.version.trim().is_empty() {
            bail!("plugin version must not be empty");
        }

        if let Some(website) = &raw.website {
            if website.trim().is_empty() {
                bail!("plugin website must not be empty when present");
            }
        }

        if let Some(license) = &raw.license {
            if license.trim().is_empty() {
                bail!("plugin license must not be empty when present");
            }
        }

        if raw.entry.trim().is_empty() {
            bail!("plugin entry must not be empty");
        }

        let entry = paths::validate_relative_path(&raw.entry, PathKind::File)
            .context("plugin entry must be a relative file inside the plugin directory")?;
        if entry.components().count() != 1 {
            bail!("plugin entry must be a file name inside the plugin directory");
        }
        let entry = entry.to_string_lossy().into_owned();
        validate_optional_package_path(raw.readme.as_deref(), PackagePathKind::File)?;
        validate_optional_package_paths(
            raw.readme_locales.values().map(String::as_str),
            PackagePathKind::File,
        )?;
        validate_optional_package_path(raw.icon.as_deref(), PackagePathKind::File)?;
        validate_optional_package_path(raw.lang_dir.as_deref(), PackagePathKind::Directory)?;
        validate_optional_package_path(raw.config_default.as_deref(), PackagePathKind::File)?;
        validate_optional_package_path(raw.config_schema.as_deref(), PackagePathKind::File)?;
        let mut mod_ids = BTreeSet::new();
        if raw.game_mods.len() > 32 {
            bail!("a plugin package may declare at most 32 game mods");
        }
        for game_mod in &raw.game_mods {
            validate_plugin_id(&game_mod.id)?;
            validate_package_owned_path(&game_mod.path, PackagePathKind::File)?;
            if !mod_ids.insert(game_mod.id.as_str()) || !game_mod.valid() {
                bail!("invalid or duplicate game mod {}", game_mod.id);
            }
        }
        let mut game_mods = raw.game_mods;
        for game_mod in &mut game_mods {
            game_mod.path = validate_package_owned_path(&game_mod.path, PackagePathKind::File)?
                .to_string_lossy()
                .replace('\\', "/");
        }
        let permissions = plugin_permissions_from_raw(raw.permissions)?;
        let limits = plugin_limits_from_raw(raw.limits);

        let mut capabilities = BTreeSet::new();
        for capability in &raw.capabilities {
            let Some(parsed) = PluginCapability::parse(capability) else {
                bail!("unsupported plugin capability {capability}");
            };
            capabilities.insert(parsed);
        }
        if raw.workspaces.len() > 32 {
            bail!("too many plugin workspace pages");
        }
        for (page, layout) in &raw.workspaces {
            if page.is_empty() || page.len() > 128 ||
                !page.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-. ".contains(&c)) ||
                layout.multiline_inputs.len() > 32 ||
                layout.multiline_inputs.iter().any(|p| p.is_empty() || p.len() > 128 || p.chars().any(char::is_control)) {
                bail!("invalid plugin workspace page or input prefix: {page}");
            }
            if layout.table_columns.len() > 8 || layout.table_columns.iter().any(|column|
                column.title.trim().is_empty() || column.title.len() > 128 ||
                column.title.chars().any(char::is_control) ||
                column.width.is_some_and(|w| !(48..=400).contains(&w)) ||
                column.hide_below.is_some_and(|w| !(200..=1200).contains(&w))
            ) {
                bail!("invalid workspace table columns: {page}");
            }
        }
        let mut tags = Vec::new();
        for tag in raw.tags {
            let tag = tag.trim();
            if tag.is_empty() {
                bail!("plugin tags must not contain empty values");
            }
            tags.push(tag.to_string());
        }

        if let Some(package_hash) = &raw.package_hash {
            validate_package_hash(package_hash)?;
        }

        let root_dir = root_dir.as_ref().to_path_buf();
        let pending_backup_dir = pending_backup_dir_for(&root_dir);

        Ok(Self {
            schema_version: raw.schema_version,
            id: raw.id,
            name: raw.name,
            version: raw.version,
            api_version: raw.api_version,
            entry,
            authors: raw.authors,
            description: raw.description,
            website: raw.website,
            license: raw.license,
            load_order: raw.load_order,
            tags,
            readme: raw.readme,
            readme_locales: raw.readme_locales,
            icon: raw.icon,
            lang_dir: raw.lang_dir,
            config_default: raw.config_default,
            config_schema: raw.config_schema,
            package_hash: raw.package_hash,
            network_allowlist: permissions.network_allow.clone(),
            permissions,
            limits,
            dependencies: raw.dependencies,
            capabilities,
            workspaces: raw.workspaces,
            game_mods,
            root_dir,
            pending_backup_dir,
        })
    }

    pub fn wasm_path(&self) -> PathBuf {
        self.root_dir.join(&self.entry)
    }

    pub fn readme_path(&self, locale: Option<&str>) -> Option<PathBuf> {
        self.readme_entry(locale).map(|path| self.root_dir.join(path))
    }

    fn readme_entry(&self, locale: Option<&str>) -> Option<&str> {
        if let Some(locale) = locale {
            for candidate in readme_locale_candidates(locale) {
                if let Some(path) = self.readme_locales.get(&candidate) {
                    return Some(path);
                }
            }
        }

        self.readme.as_deref().or_else(|| {
            locale.and_then(|_| self.readme_locales.values().next()).map(String::as_str)
        })
    }

    pub fn icon_path(&self) -> Option<PathBuf> {
        self.icon.as_ref().map(|path| self.root_dir.join(path))
    }

    pub fn lang_dir_path(&self) -> Option<PathBuf> {
        self.lang_dir.as_ref().map(|path| self.root_dir.join(path))
    }

    pub fn config_default_path(&self) -> Option<PathBuf> {
        self.config_default
            .as_ref()
            .map(|path| self.root_dir.join(path))
    }

    pub fn config_schema_path(&self) -> Option<PathBuf> {
        self.config_schema
            .as_ref()
            .map(|path| self.root_dir.join(path))
    }

    pub fn user_config_path(&self) -> PathBuf {
        self.root_dir.join(PLUGIN_USER_CONFIG_FILE)
    }

    pub fn has_capability(&self, capability: &PluginCapability) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn require_capability(&self, capability: PluginCapability) -> Result<()> {
        if self.has_capability(&capability) {
            return Ok(());
        }

        Err(anyhow!(
            "plugin {} missing required capability {}",
            self.id,
            capability.as_str()
        ))
    }

    pub fn allows_network_url(&self, url: &str) -> bool {
        allowlist_contains_url(&self.permissions.network_allow, url)
    }

    pub fn allows_external_url(&self, url: &str) -> bool {
        allowlist_contains_url(&self.permissions.external_allow, url)
    }

    pub fn resource_path(&self, path: &str) -> Result<PathBuf> {
        let relative_path = validate_package_owned_path(path, PackagePathKind::File)?;
        let normalized = relative_path.to_string_lossy().replace('\\', "/");
        if !allowlist_contains_path(&self.permissions.resource_allow, &normalized) {
            bail!(
                "plugin {} is not allowed to read resource {}",
                self.id,
                normalized
            );
        }
        Ok(PluginRoot::from_manifest(self).root().join(relative_path))
    }
}

fn plugin_permissions_from_raw(raw: RawPluginPermissions) -> Result<PluginPermissions> {
    validate_url_allowlist("permissions.network.allow", &raw.network.allow)?;
    validate_url_allowlist("permissions.external.allow", &raw.external.allow)?;
    validate_package_allowlist("permissions.resource.allow", &raw.resource.allow)?;
    Ok(PluginPermissions {
        network_allow: raw.network.allow,
        resource_allow: raw.resource.allow,
        external_allow: raw.external.allow,
    })
}

fn plugin_limits_from_raw(raw: RawPluginLimits) -> PluginLimits {
    PluginLimits {
        max_http_bytes: raw
            .max_http_bytes
            .unwrap_or(DEFAULT_HTTP_LIMIT_BYTES)
            .clamp(1, HARD_HTTP_LIMIT_BYTES),
        max_resource_bytes: raw
            .max_resource_bytes
            .unwrap_or(DEFAULT_RESOURCE_LIMIT_BYTES)
            .clamp(1, HARD_RESOURCE_LIMIT_BYTES),
        max_storage_bytes: raw
            .max_storage_bytes
            .unwrap_or(DEFAULT_STORAGE_LIMIT_BYTES)
            .clamp(1, HARD_STORAGE_LIMIT_BYTES),
    }
}

fn allowlist_contains_url(allowlist: &[String], url: &str) -> bool {
    bmcbl_plugin_runtime::Allowlist::new(allowlist.to_vec()).allows_url(url)
}

fn allowlist_contains_path(allowlist: &[String], path: &str) -> bool {
    allowlist.iter().any(|allowed| {
        let allowed = allowed.trim_end_matches('/');
        path == allowed || path.starts_with(&format!("{allowed}/"))
    })
}

fn validate_package_hash(package_hash: &str) -> Result<()> {
    let Some(hex) = package_hash.strip_prefix(SHA256_PREFIX) else {
        bail!("plugin package_hash must start with {SHA256_PREFIX}");
    };

    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("plugin package_hash must contain a 64 character sha256 hex digest");
    }

    Ok(())
}

fn validate_url_allowlist(label: &str, urls: &[String]) -> Result<()> {
    for url in urls {
        if !url.starts_with("https://") {
            bail!("{label} entries must use https:// URLs");
        }
        if url.contains(char::is_whitespace) {
            bail!("{label} entries must not contain whitespace");
        }
    }
    Ok(())
}

fn validate_package_allowlist(label: &str, paths: &[String]) -> Result<()> {
    for path in paths {
        validate_package_owned_path(path, PackagePathKind::FileOrDirectory)
            .with_context(|| format!("validate {label} entry"))?;
    }
    Ok(())
}

fn pending_backup_dir_for(root_dir: &Path) -> Option<PathBuf> {
    let marker_path = root_dir.join(PENDING_BACKUP_FILE);
    let backup = fs::read_to_string(marker_path).ok()?;
    let backup = backup.trim();
    if backup.is_empty() {
        return None;
    }
    Some(PathBuf::from(backup))
}

fn default_entry() -> String {
    DEFAULT_ENTRY.to_string()
}

pub fn validate_plugin_id(id: &str) -> Result<()> {
    let len = id.len();
    if !(3..=64).contains(&len) {
        bail!("plugin id must be 3..=64 bytes");
    }

    let mut previous_dash = false;
    for (index, byte) in id.bytes().enumerate() {
        let allowed = byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if !allowed {
            bail!("plugin id may only contain lowercase ascii letters, digits, and '-'");
        }

        if index == 0 && !byte.is_ascii_lowercase() {
            bail!("plugin id must start with a lowercase ascii letter");
        }

        if byte == b'-' && previous_dash {
            bail!("plugin id must not contain consecutive '-' characters");
        }

        previous_dash = byte == b'-';
    }

    if id.ends_with('-') {
        bail!("plugin id must not end with '-'");
    }

    Ok(())
}

pub fn load_manifests_sorted(plugins_dir: impl AsRef<Path>) -> Result<Vec<PluginManifest>> {
    load_manifests_from_sources(
        plugins_dir,
        std::env::temp_dir().join("bmcbl-plugin-packages"),
    )
}

pub fn load_manifests_from_sources(
    plugins_dir: impl AsRef<Path>,
    _package_cache_dir: impl AsRef<Path>,
) -> Result<Vec<PluginManifest>> {
    let plugins_dir = plugins_dir.as_ref();
    if !plugins_dir.exists() {
        return Ok(Vec::new());
    }

    install_packages_in_plugins_dir(plugins_dir)?;

    let pending = super::state::pending_remove(plugins_dir);
    let mut manifests = Vec::new();
    for entry in fs::read_dir(plugins_dir)
        .with_context(|| format!("read plugins directory {}", plugins_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() && !is_internal_install_dir(&path) {
            if pending.contains(entry.file_name().to_string_lossy().as_ref()) {
                continue;
            }
            match PluginManifest::load_from_dir(&path).and_then(|manifest| {
                ensure_user_config(&manifest)?;
                Ok(manifest)
            }) {
                Ok(manifest) => manifests.push(manifest),
                Err(error) => {
                    warn!(
                        path = %path.display(),
                        error = %format_error_chain(&error),
                        "plugin manifest skipped"
                    );
                }
            }
        }
    }

    manifests.sort_by(|left, right| left.id.cmp(&right.id));
    let mut seen = BTreeSet::new();
    for manifest in &manifests {
        if !seen.insert(manifest.id.clone()) {
            bail!("duplicate plugin id {}", manifest.id);
        }
    }

    Ok(manifests)
}

pub fn format_error_chain(error: &anyhow::Error) -> String {
    error
        .chain()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

pub fn commit_installed_package(manifest: &PluginManifest) -> Result<()> {
    let Some(backup_dir) = manifest.pending_backup_dir.as_ref() else {
        return Ok(());
    };
    let marker_path = manifest.root_dir.join(PENDING_BACKUP_FILE);
    if marker_path.exists() {
        fs::remove_file(&marker_path)
            .with_context(|| format!("remove {}", marker_path.display()))?;
    }
    remove_dir_if_exists(backup_dir)
}

pub fn rollback_installed_package(manifest: &PluginManifest) -> Result<()> {
    let Some(backup_dir) = manifest.pending_backup_dir.as_ref() else {
        return Ok(());
    };
    let install_dir = &manifest.root_dir;
    remove_dir_if_exists(install_dir)?;
    if backup_dir.exists() {
        fs::rename(backup_dir, install_dir).with_context(|| {
            format!(
                "restore plugin {} from {}",
                install_dir.display(),
                backup_dir.display()
            )
        })?;
    }
    Ok(())
}

fn install_packages_in_plugins_dir(plugins_dir: &Path) -> Result<()> {
    let mut packages = Vec::new();
    for entry in fs::read_dir(plugins_dir)
        .with_context(|| format!("read plugins directory {}", plugins_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if is_plugin_package_path(&path) {
            packages.push(path);
        }
    }

    packages.sort();
    for package_path in packages {
        if let Err(error) = install_from_package(&package_path, plugins_dir)
            .with_context(|| format!("install plugin package {}", package_path.display()))
        {
            warn!(error = %format_error_chain(&error), "plugin package install failed");
            if let Err(move_error) = move_failed_package(&package_path, plugins_dir, &error) {
                warn!(
                    error = %format_error_chain(&move_error),
                    "failed to isolate invalid plugin package"
                );
            }
        }
    }

    Ok(())
}

fn is_internal_install_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(".bmcbl-plugin-"))
}

fn is_plugin_package_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(PLUGIN_PACKAGE_EXTENSION))
}

pub fn load_manifest_from_package(
    package_path: &Path,
    package_cache_dir: &Path,
) -> Result<PluginManifest> {
    if !is_plugin_package_path(package_path) {
        bail!("plugin package must use .{PLUGIN_PACKAGE_EXTENSION} extension");
    }

    let package_file = fs::File::open(package_path)
        .with_context(|| format!("open plugin package {}", package_path.display()))?;
    let mut archive = zip::ZipArchive::new(package_file)
        .with_context(|| format!("read plugin package {}", package_path.display()))?;
    let manifest_text = read_package_entry_to_string(&mut archive, PLUGIN_MANIFEST_FILE)
        .with_context(|| {
            format!(
                "read {PLUGIN_MANIFEST_FILE} from {}",
                package_path.display()
            )
        })?;
    let manifest_for_metadata = PluginManifest::parse(package_path, &manifest_text)?;
    let wasm = read_package_entry_to_bytes(&mut archive, &manifest_for_metadata.entry)
        .with_context(|| {
            format!(
                "read {} from {}",
                manifest_for_metadata.entry,
                package_path.display()
            )
        })?;

    if let Some(expected_hash) = &manifest_for_metadata.package_hash {
        let actual_hash = format!("{SHA256_PREFIX}{}", sha256_hex(&wasm));
        if expected_hash != &actual_hash {
            bail!(
                "plugin package wasm hash mismatch for {}: expected {}, got {}",
                manifest_for_metadata.id,
                expected_hash,
                actual_hash
            );
        }
    }

    let cache_key = package_cache_key(&manifest_for_metadata, &wasm);
    let unpack_dir = package_cache_dir
        .join(&manifest_for_metadata.id)
        .join(cache_key);
    fs::create_dir_all(&unpack_dir)
        .with_context(|| format!("create plugin cache {}", unpack_dir.display()))?;
    write_atomic(
        unpack_dir.join(PLUGIN_MANIFEST_FILE),
        manifest_text.as_bytes(),
    )?;
    write_atomic(unpack_dir.join(&manifest_for_metadata.entry), &wasm)?;
    unpack_package_resources(&mut archive, &unpack_dir, &manifest_for_metadata)?;
    let cached_manifest = PluginManifest::load_from_dir(unpack_dir)?;
    ensure_user_config(&cached_manifest)?;

    Ok(cached_manifest)
}

fn install_from_package(package_path: &Path, plugins_dir: &Path) -> Result<PluginManifest> {
    let manifest = install_package(package_path, plugins_dir)?;
    remove_installed_package_file(package_path)?;
    Ok(manifest)
}

pub(super) fn install_package(package_path: &Path, plugins_dir: &Path) -> Result<PluginManifest> {
    install_reviewed_package(package_path, plugins_dir, None)
}

pub(super) fn install_reviewed_package(package_path: &Path, plugins_dir: &Path, expected_sha256: Option<&str>) -> Result<PluginManifest> {
    if !is_plugin_package_path(package_path) {
        bail!("plugin package must use .{PLUGIN_PACKAGE_EXTENSION} extension");
    }

    let mut package_file = fs::File::open(package_path)
        .with_context(|| format!("open plugin package {}", package_path.display()))?;
    if let Some(expected) = expected_sha256 {
        // Review and installation must use the same archive, not just the same pathname.
        // Check the same open file that ZipArchive will read, with a bounded stream.
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        let mut bounded = (&mut package_file).take(MAX_VERIFIED_PACKAGE + 1);
        let mut bytes = 0;
        let mut buffer = [0; 64 * 1024];
        loop {
            let read = bounded.read(&mut buffer)?;
            if read == 0 { break; }
            digest.update(&buffer[..read]);
            bytes += read as u64;
        }
        if bytes > MAX_VERIFIED_PACKAGE || hex::encode(digest.finalize()) != expected {
            bail!("plugin package changed after permission review; reopen the review and retry");
        }
        package_file.rewind()?;
    }
    let mut archive = zip::ZipArchive::new(package_file)
        .with_context(|| format!("read plugin package {}", package_path.display()))?;
    let manifest_text = read_package_entry_to_string(&mut archive, PLUGIN_MANIFEST_FILE)
        .with_context(|| {
            format!(
                "read {PLUGIN_MANIFEST_FILE} from {}",
                package_path.display()
            )
        })?;
    let manifest_for_metadata = PluginManifest::parse(package_path, &manifest_text)?;
    let wasm = read_package_entry_to_bytes(&mut archive, &manifest_for_metadata.entry)
        .with_context(|| {
            format!(
                "read {} from {}",
                manifest_for_metadata.entry,
                package_path.display()
            )
        })?;

    if let Some(expected_hash) = &manifest_for_metadata.package_hash {
        let actual_hash = format!("{SHA256_PREFIX}{}", sha256_hex(&wasm));
        if expected_hash != &actual_hash {
            bail!(
                "plugin package wasm hash mismatch for {}: expected {}, got {}",
                manifest_for_metadata.id,
                expected_hash,
                actual_hash
            );
        }
    }

    let _install = PACKAGE_INSTALL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    recover_install_transactions(plugins_dir);
    let install_dir = plugins_dir.join(&manifest_for_metadata.id);
    if crate::plugins::state::is_pending_remove(plugins_dir, &manifest_for_metadata.id) {
        crate::plugins::cleanup::cleanup_plugin(plugins_dir, &manifest_for_metadata.id);
        if install_dir.exists() {
            bail!(
                "previous version of plugin {} is still in use; close the game or plugin and retry",
                manifest_for_metadata.id
            );
        }
    }
    if installed_package_matches(&install_dir, &manifest_for_metadata)? {
        return PluginManifest::load_from_dir(install_dir);
    }

    validate_replace_target(&install_dir, &manifest_for_metadata.id)?;

    let install_key = package_cache_key(&manifest_for_metadata, &wasm);
    let temp_dir = plugins_dir.join(format!(
        ".bmcbl-plugin-install-{}-{install_key}",
        manifest_for_metadata.id
    ));
    let backup_dir = plugins_dir.join(format!(
        ".bmcbl-plugin-previous-{}-{install_key}",
        manifest_for_metadata.id
    ));
    remove_dir_if_exists(&temp_dir)?;
    remove_dir_if_exists(&backup_dir)?;
    fs::create_dir_all(&temp_dir)
        .with_context(|| format!("create temporary plugin install {}", temp_dir.display()))?;
    write_atomic(
        temp_dir.join(PLUGIN_MANIFEST_FILE),
        manifest_text.as_bytes(),
    )?;
    write_atomic(temp_dir.join(&manifest_for_metadata.entry), &wasm)?;
    let game_mod_index =
        unpack_package_resources(&mut archive, &temp_dir, &manifest_for_metadata)?;
    if game_mod_index.modules.len() != manifest_for_metadata.game_mods.len() {
        bail!(
            "plugin package is missing declared game Mod payloads for {}",
            manifest_for_metadata.id
        );
    }
    if !game_mod_index.modules.is_empty() {
        let data_dir = temp_dir.join(paths::DATA_DIR);
        fs::create_dir_all(&data_dir)?;
        crate::core::version::game_info::write_json_atomically(
            &data_dir.join(paths::GAME_MOD_INDEX_FILE),
            &game_mod_index,
        )
        .map_err(|error| anyhow!(error))?;
    }

    let installed_manifest = PluginManifest::load_from_dir(&temp_dir)
        .with_context(|| format!("validate installed plugin {}", temp_dir.display()))?;
    if !installed_manifest.wasm_path().exists() {
        bail!(
            "plugin package {} did not install {}",
            manifest_for_metadata.id,
            manifest_for_metadata.entry
        );
    }

    if install_dir.exists() {
        // Keep config.toml, data/ and native/ in place; replace only package-owned files.
        commit_update(&install_dir, &temp_dir, &backup_dir, &installed_manifest)?;
    } else {
        prepare_user_config_for_install(&install_dir, &temp_dir, &installed_manifest)?;
        replace_plugin_dir(&temp_dir, &install_dir, &backup_dir)?;
    }

    let manifest = PluginManifest::load_from_dir(install_dir)?;
    ensure_user_config(&manifest)?;
    Ok(manifest)
}

fn installed_package_matches(
    install_dir: &Path,
    package_manifest: &PluginManifest,
) -> Result<bool> {
    if !install_dir.exists() {
        return Ok(false);
    }

    let installed = PluginManifest::load_from_dir(install_dir)
        .with_context(|| format!("read installed plugin {}", install_dir.display()))?;
    if !(installed.id == package_manifest.id
        && installed.version == package_manifest.version
        && installed.package_hash == package_manifest.package_hash
        && package_manifest.package_hash.is_some())
    {
        return Ok(false);
    }
    if package_manifest.game_mods.is_empty() {
        return Ok(true);
    }
    let root = PluginRoot::from_manifest(&installed);
    let Ok(index) = super::game_mods::read_index(&root) else {
        return Ok(false);
    };
    Ok(package_manifest.game_mods.iter().all(|declaration| {
        index.modules.get(&declaration.id).is_some_and(|install| {
            install.declaration_path == declaration.path
                && root.root().join(&install.file).is_file()
        })
    }))
}

fn validate_replace_target(install_dir: &Path, plugin_id: &str) -> Result<()> {
    if !install_dir.exists() {
        return Ok(());
    }

    let installed = PluginManifest::load_from_dir(install_dir)
        .with_context(|| format!("read installed plugin {}", install_dir.display()))?;
    if installed.id != plugin_id {
        bail!(
            "refusing to replace plugin directory {} because it contains plugin {}",
            install_dir.display(),
            installed.id
        );
    }
    if installed.package_hash.is_none() {
        bail!(
            "refusing to replace development plugin directory {} with package {}",
            install_dir.display(),
            plugin_id
        );
    }
    Ok(())
}

fn replace_plugin_dir(temp_dir: &Path, install_dir: &Path, backup_dir: &Path) -> Result<()> {
    if install_dir.exists() {
        fs::rename(install_dir, backup_dir).with_context(|| {
            format!(
                "move existing plugin {} to {}",
                install_dir.display(),
                backup_dir.display()
            )
        })?;
    }

    if let Err(error) = fs::rename(temp_dir, install_dir) {
        if backup_dir.exists() {
            fs::rename(backup_dir, install_dir).with_context(|| {
                format!(
                    "restore plugin {} after failed install",
                    install_dir.display()
                )
            })?;
        }
        return Err(error).with_context(|| {
            format!(
                "move installed plugin {} to {}",
                temp_dir.display(),
                install_dir.display()
            )
        });
    }

    if backup_dir.exists() {
        write_atomic(
            install_dir.join(PENDING_BACKUP_FILE),
            backup_dir.to_string_lossy().as_bytes(),
        )?;
    }
    Ok(())
}

/// 原位更新：只替换包拥有的文件，`config.toml`、`data/`、`native/` 保持原位。
fn commit_update(
    install_dir: &Path,
    staged_dir: &Path,
    backup_dir: &Path,
    manifest: &PluginManifest,
) -> Result<()> {
    let root = PluginRoot::at(install_dir.to_path_buf(), &manifest.id)?;
    // Content-addressed payloads are additive: existing SHA files are never
    // overwritten, so a running game/native module keeps its mapped bytes.
    adopt_content(&root, staged_dir, paths::NATIVE_DIR)?;
    adopt_content(&root, staged_dir, paths::GAME_MODS_DIR)?;

    let mut staged = Vec::new();
    collect_relative_files(staged_dir, staged_dir, &mut staged)?;
    if staged.is_empty() {
        bail!("staged plugin {} is empty", manifest.id);
    }
    let manifest_bytes = fs::read(staged_dir.join(PLUGIN_MANIFEST_FILE))
        .with_context(|| format!("read staged manifest for {}", manifest.id))?;
    let manifest_hash = paths::sha256_bytes(&manifest_bytes);

    let mut replacements = Vec::new();
    let mut installed = Vec::new();
    for relative in &staged {
        if root.root().join(relative).exists() {
            replacements.push(relative.to_string_lossy().into_owned());
        } else {
            installed.push(relative.to_string_lossy().into_owned());
        }
    }
    let plugins_dir = install_dir
        .parent()
        .context("plugin install directory has no parent")?;
    let journal = transaction_path(plugins_dir, &manifest.id);
    let transaction = InstallTransaction {
        plugin_id: manifest.id.clone(),
        staged_dir: staged_dir.to_path_buf(),
        backup_dir: backup_dir.to_path_buf(),
        manifest_hash,
        replacements,
        installed,
    };
    crate::core::version::game_info::write_json_atomically(&journal, &transaction)
        .map_err(|error| anyhow!(error))?;

    // `plugin.toml` is the commit point and must move last.
    staged.sort_by_key(|relative| relative == Path::new(PLUGIN_MANIFEST_FILE));
    for relative in &staged {
        if let Err(error) = move_staged_file(&root, staged_dir, backup_dir, relative) {
            rollback_transaction(&root, &transaction, &journal);
            return Err(error);
        }
    }
    remove_dir_if_exists(backup_dir)?;
    remove_file_if_exists(&journal)?;
    Ok(())
}

fn adopt_content(root: &PluginRoot, staged_dir: &Path, directory: &str) -> Result<()> {
    let source = staged_dir.join(directory);
    if !source.exists() {
        return Ok(());
    }
    let mut files = Vec::new();
    collect_relative_files(&source, &source, &mut files)?;
    for relative in files {
        let target_relative = Path::new(directory).join(&relative);
        let target = root.root().join(&target_relative);
        if target.exists() {
            // Same content-addressed path already installed: verify lazily at load.
            continue;
        }
        if let Some(parent) = target_relative.parent() {
            root.ensure_dir(parent)?;
        }
        fs::rename(source.join(&relative), &target)
            .with_context(|| format!("install content {}", target.display()))?;
    }
    remove_dir_if_exists(&source)?;
    Ok(())
}

fn collect_relative_files(base: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    let entries = fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect {}", path.display()))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_relative_files(base, &path, files)?;
        } else if metadata.is_file() {
            files.push(
                path.strip_prefix(base)
                    .with_context(|| format!("relative path for {}", path.display()))?
                    .to_path_buf(),
            );
        }
    }
    Ok(())
}

fn move_staged_file(
    root: &PluginRoot,
    staged_dir: &Path,
    backup_dir: &Path,
    relative: &Path,
) -> Result<()> {
    let target = root.root().join(relative);
    if let Some(parent) = relative.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        root.ensure_dir(parent)?;
    }
    if target.exists() {
        let backup = backup_dir.join(relative);
        if let Some(parent) = backup.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create backup {}", parent.display()))?;
        }
        remove_path_if_exists(&backup)?;
        fs::rename(&target, &backup)
            .with_context(|| format!("backup {}", target.display()))?;
    }
    fs::rename(staged_dir.join(relative), &target)
        .with_context(|| format!("install {}", target.display()))?;
    Ok(())
}

fn rollback_transaction(root: &PluginRoot, transaction: &InstallTransaction, journal: &Path) {
    for relative in &transaction.replacements {
        let relative = Path::new(relative);
        let backup = transaction.backup_dir.join(relative);
        if !backup.exists() {
            continue;
        }
        let target = root.root().join(relative);
        let _ = remove_path_if_exists(&target);
        if let Some(parent) = relative.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            let _ = root.ensure_dir(parent);
        }
        let _ = fs::rename(&backup, &target);
    }
    for relative in &transaction.installed {
        if transaction.replacements.contains(relative) {
            continue;
        }
        let _ = remove_path_if_exists(&root.root().join(relative));
    }
    let _ = remove_dir_if_exists(&transaction.staged_dir);
    let _ = remove_dir_if_exists(&transaction.backup_dir);
    let _ = remove_file_if_exists(journal);
}

fn transaction_path(plugins_dir: &Path, plugin_id: &str) -> PathBuf {
    plugins_dir.join(format!("{TRANSACTION_PREFIX}{plugin_id}.json"))
}

pub(super) fn recover_pending_installs(plugins_dir: &Path) {
    recover_install_transactions(plugins_dir);
}

/// 启动时只恢复持久化事务，不扫描插件目录内容。
fn recover_install_transactions(plugins_dir: &Path) {
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(TRANSACTION_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(transaction) = serde_json::from_slice::<InstallTransaction>(&bytes) else {
            warn!(path = %path.display(), "ignore unreadable plugin install transaction");
            continue;
        };
        let Ok(root) = PluginRoot::new(plugins_dir, &transaction.plugin_id) else {
            continue;
        };
        let committed = fs::read(root.manifest_path())
            .ok()
            .is_some_and(|bytes| paths::sha256_bytes(&bytes) == transaction.manifest_hash);
        if committed {
            let staged = remove_dir_if_exists(&transaction.staged_dir).is_ok();
            let backup = remove_dir_if_exists(&transaction.backup_dir).is_ok();
            if staged && backup {
                let _ = remove_file_if_exists(&path);
            }
        } else {
            rollback_transaction(&root, &transaction, &path);
        }
        tracing::info!(
            plugin_id = %transaction.plugin_id,
            committed,
            "recovered plugin install transaction"
        );
    }
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            fs::remove_dir_all(path).with_context(|| format!("remove {}", path.display()))
        }
        Ok(_) => fs::remove_file(path).with_context(|| format!("remove {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}

fn remove_installed_package_file(package_path: &Path) -> Result<()> {
    fs::remove_file(package_path)
        .with_context(|| format!("remove installed plugin package {}", package_path.display()))
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_dir_all(path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

fn move_failed_package(
    package_path: &Path,
    plugins_dir: &Path,
    error: &anyhow::Error,
) -> Result<()> {
    if !package_path.exists() {
        return Ok(());
    }
    let failed_dir = plugins_dir.join(".bmcbl-plugin-failed");
    fs::create_dir_all(&failed_dir)
        .with_context(|| format!("create failed plugin package dir {}", failed_dir.display()))?;
    let file_name = package_path
        .file_name()
        .ok_or_else(|| anyhow!("package path has no file name: {}", package_path.display()))?;
    let failed_package_path = unique_failed_path(&failed_dir.join(file_name));
    fs::rename(package_path, &failed_package_path).with_context(|| {
        format!(
            "move invalid plugin package {} to {}",
            package_path.display(),
            failed_package_path.display()
        )
    })?;
    let error_path = failed_package_path.with_extension("error.txt");
    fs::write(&error_path, format!("{}\n", format_error_chain(error)))
        .with_context(|| format!("write {}", error_path.display()))?;
    Ok(())
}

fn unique_failed_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("plugin");
    let extension = path.extension().and_then(|extension| extension.to_str());
    for index in 1..1000 {
        let file_name = if let Some(extension) = extension {
            format!("{stem}-{index}.{extension}")
        } else {
            format!("{stem}-{index}")
        };
        let candidate = path.with_file_name(file_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.with_file_name(format!("{stem}-failed"))
}

fn package_cache_key(manifest: &PluginManifest, wasm: &[u8]) -> String {
    let hash = sha256_hex(wasm);
    let short_hash = hash.get(..16).unwrap_or(&hash);
    format!("{}-{short_hash}", sanitize_cache_segment(&manifest.version))
}

fn sanitize_cache_segment(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

fn read_package_entry_to_string<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<String> {
    let bytes = read_package_entry_to_bytes(archive, name)?;
    String::from_utf8(bytes).with_context(|| format!("plugin package entry {name} is not utf-8"))
}

/// The manifest and digest must describe the exact same bytes, even if the
/// original file is replaced while the user is reviewing its permissions.
pub(crate) fn inspect_local_package(path: &Path) -> Result<(PluginManifest, String)> {
    if !is_plugin_package_path(path) { bail!("expected a .{PLUGIN_PACKAGE_EXTENSION} package"); }
    let file = fs::File::open(path)?;
    if file.metadata()?.len() > MAX_VERIFIED_PACKAGE { bail!("plugin package exceeds the size limit"); }
    let mut bytes = Vec::new();
    file.take(MAX_VERIFIED_PACKAGE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_VERIFIED_PACKAGE { bail!("plugin package exceeds the size limit"); }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes))?;
    let text = read_package_text(&mut archive, PLUGIN_MANIFEST_FILE, 64 * 1024)?;
    Ok((PluginManifest::parse(path, &text)?, paths::sha256_bytes(&bytes)))
}

pub(crate) fn inspect_catalog_package(path: &Path, id: &str, version: &str) -> Result<PluginManifest> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
    let text = read_package_text(&mut archive, PLUGIN_MANIFEST_FILE, 64 * 1024)?;
    let manifest = PluginManifest::parse(path, &text)?;
    if manifest.id != id || manifest.version != version {
        bail!("plugin package identity or version does not match the catalog");
    }
    Ok(manifest)
}

pub(super) fn read_catalog_project(
    path: &Path,
    id: &str,
    version: &str,
    locale: &str,
) -> Result<(PluginManifest, Option<String>)> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
    let manifest = read_package_text(&mut archive, PLUGIN_MANIFEST_FILE, 64 * 1024)?;
    let manifest = PluginManifest::parse(path, &manifest)?;
    if manifest.id != id || manifest.version != version {
        bail!("plugin package identity or version does not match the catalog");
    }
    let entry = manifest.readme_entry(Some(locale)).or_else(|| {
        archive
            .file_names()
            .any(|name| name.is_ok_and(|name| name == "README.md"))
            .then_some("README.md")
    });
    let readme = entry.map(|entry| read_package_text(&mut archive, entry, 256 * 1024)).transpose()?;
    Ok((manifest, readme))
}

fn read_package_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Result<String> {
    let entry = archive.by_name(name)?;
    if entry.size() > limit {
        bail!("plugin package entry {name} exceeds the text size limit");
    }
    let mut text = String::new();
    entry.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        bail!("plugin package entry {name} exceeds the text size limit");
    }
    Ok(text)
}

fn read_package_entry_to_bytes<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>> {
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("plugin package missing {name}"))?;
    let mut bytes = Vec::with_capacity(entry.size().try_into().unwrap_or(0));
    entry.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn unpack_package_resources<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    unpack_dir: &Path,
    manifest: &PluginManifest,
) -> Result<super::game_mods::GameModIndex> {
    let declarations: BTreeMap<&str, &super::game_mods::Declaration> = manifest
        .game_mods
        .iter()
        .map(|declaration| (declaration.path.as_str(), declaration))
        .collect();
    let mut index = super::game_mods::GameModIndex::default();
    for index_in_archive in 0..archive.len() {
        let mut entry = archive.by_index(index_in_archive)?;
        let name = entry.name()?.replace('\\', "/");
        if name.ends_with('/') || is_core_package_entry(&name) {
            continue;
        }
        if paths::is_native_package_path(&name) {
            unpack_native_entry(&mut entry, unpack_dir, &name)?;
            continue;
        }
        if let Some(declaration) = declarations.get(name.as_str()) {
            unpack_game_mod_entry(&mut entry, unpack_dir, declaration, &mut index)?;
            continue;
        }
        if name.starts_with(&format!("{}/", paths::GAME_MODS_DIR)) {
            // Undeclared Mod payloads are never copied into the plugin root.
            continue;
        }
        if !is_allowed_package_entry(&name, manifest) {
            continue;
        }

        let relative_path = validate_package_owned_path(&name, PackagePathKind::File)?;
        let output_path = unpack_dir.join(relative_path);
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = read_package_entry(&mut entry, MAX_PACKAGE_ENTRY_BYTES)?;
        write_atomic(output_path, &bytes)?;
    }

    Ok(index)
}

fn read_package_entry<R: Read>(entry: &mut R, max_bytes: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    entry
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .context("read plugin package entry")?;
    if bytes.len() as u64 > max_bytes {
        bail!("plugin package entry exceeds {max_bytes} bytes");
    }
    Ok(bytes)
}

fn unpack_native_entry<R: Read>(entry: &mut R, unpack_dir: &Path, name: &str) -> Result<()> {
    if name == paths::NATIVE_DIR
        || name == format!("{}/{}", paths::NATIVE_DIR, paths::APPROVALS_DIR)
        || name.starts_with(&format!("{}/{}/", paths::NATIVE_DIR, paths::APPROVALS_DIR))
    {
        // Approval markers are host-only; a package can never self-approve.
        return Ok(());
    }
    let relative = paths::validate_relative_path(name, PathKind::File)?;
    let library = paths::native_library_name();
    if relative.file_name().and_then(|name| name.to_str()) != Some(library.as_str()) {
        return Ok(());
    }
    let bytes = read_package_entry(entry, paths::MAX_NATIVE_MODULE_BYTES)?;
    let sha256 = paths::sha256_bytes(&bytes);
    let destination = unpack_dir
        .join(paths::NATIVE_DIR)
        .join(&sha256)
        .join(&library);
    if destination.exists() {
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(destination, &bytes)
}

fn unpack_game_mod_entry<R: Read>(
    entry: &mut R,
    unpack_dir: &Path,
    declaration: &super::game_mods::Declaration,
    index: &mut super::game_mods::GameModIndex,
) -> Result<()> {
    let bytes = read_package_entry(entry, MAX_GAME_MOD_BYTES)?;
    let sha256 = paths::sha256_bytes(&bytes);
    let relative = Path::new(paths::GAME_MODS_DIR)
        .join(&declaration.id)
        .join(format!("{sha256}.dll"));
    let destination = unpack_dir.join(&relative);
    if !destination.exists() {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(destination, &bytes)?;
    }
    index.modules.insert(
        declaration.id.clone(),
        super::game_mods::GameModInstall {
            declaration_path: declaration.path.clone(),
            sha256,
            file: relative.to_string_lossy().replace('\\', "/"),
        },
    );
    Ok(())
}

fn is_core_package_entry(name: &str) -> bool {
    name == PLUGIN_MANIFEST_FILE || name == DEFAULT_ENTRY
}

fn is_allowed_package_entry(name: &str, manifest: &PluginManifest) -> bool {
    is_manifest_declared_resource_entry(name, manifest)
        || allowlist_contains_path(&manifest.permissions.resource_allow, name)
}

fn is_manifest_declared_resource_entry(name: &str, manifest: &PluginManifest) -> bool {
    manifest.readme.as_deref() == Some(name)
        || manifest
            .readme_locales
            .values()
            .any(|path| path.as_str() == name)
        || manifest.icon.as_deref() == Some(name)
        || manifest.config_default.as_deref() == Some(name)
        || manifest.config_schema.as_deref() == Some(name)
        || manifest
            .lang_dir
            .as_deref()
            .is_some_and(|path| name == path || name.starts_with(&format!("{path}/")))
}

pub fn ensure_user_config(manifest: &PluginManifest) -> Result<()> {
    let user_config_path = manifest.user_config_path();
    let Some(default_path) = manifest.config_default_path() else {
        return Ok(());
    };
    if !default_path.exists() {
        return Ok(());
    }
    if !user_config_path.exists() {
        let default_text = fs::read_to_string(&default_path)
            .with_context(|| format!("read default plugin config {}", default_path.display()))?;
        write_atomic(user_config_path, default_text.as_bytes())?;
        return Ok(());
    }
    merge_config_file(&default_path, &user_config_path)
}

fn prepare_user_config_for_install(
    install_dir: &Path,
    temp_dir: &Path,
    manifest: &PluginManifest,
) -> Result<()> {
    let new_user_config = temp_dir.join(PLUGIN_USER_CONFIG_FILE);
    let old_user_config = install_dir.join(PLUGIN_USER_CONFIG_FILE);
    if old_user_config.exists() {
        fs::copy(&old_user_config, &new_user_config).with_context(|| {
            format!(
                "copy plugin config {} to {}",
                old_user_config.display(),
                new_user_config.display()
            )
        })?;
    }
    ensure_user_config(&PluginManifest {
        root_dir: temp_dir.to_path_buf(),
        ..manifest.clone()
    })
}

fn merge_config_file(default_path: &Path, user_path: &Path) -> Result<()> {
    let default_text = fs::read_to_string(default_path)
        .with_context(|| format!("read default plugin config {}", default_path.display()))?;
    let user_text = fs::read_to_string(user_path)
        .with_context(|| format!("read plugin config {}", user_path.display()))?;
    let default_doc = default_text
        .parse::<DocumentMut>()
        .with_context(|| format!("parse default plugin config {}", default_path.display()))?;
    let mut user_doc = user_text
        .parse::<DocumentMut>()
        .with_context(|| format!("parse plugin config {}", user_path.display()))?;

    if merge_toml_tables(default_doc.as_table(), user_doc.as_table_mut()) {
        write_atomic(user_path.to_path_buf(), user_doc.to_string().as_bytes())?;
    }
    Ok(())
}

fn merge_toml_tables(default: &toml_edit::Table, user: &mut toml_edit::Table) -> bool {
    let mut changed = false;
    for (key, default_item) in default.iter() {
        match user.entry(key) {
            Entry::Occupied(mut occupied) => {
                if let (Some(default_table), Some(user_table)) =
                    (default_item.as_table(), occupied.get_mut().as_table_mut())
                {
                    changed |= merge_toml_tables(default_table, user_table);
                }
            }
            Entry::Vacant(vacant) => {
                vacant.insert(default_item.clone());
                changed = true;
            }
        }
    }
    changed
}

pub fn read_user_config(manifest: &PluginManifest) -> Result<String> {
    ensure_user_config(manifest)?;
    let path = manifest.user_config_path();
    if !path.exists() {
        return Ok(String::new());
    }
    fs::read_to_string(&path).with_context(|| format!("read plugin config {}", path.display()))
}

pub fn validate_user_config(manifest: &PluginManifest, content: &str) -> Result<()> {
    content
        .parse::<DocumentMut>()
        .with_context(|| format!("parse plugin config for {}", manifest.id))?;
    Ok(())
}

pub fn write_user_config(manifest: &PluginManifest, content: &str) -> Result<()> {
    validate_user_config(manifest, content)?;
    write_atomic(manifest.user_config_path(), content.as_bytes())
}

fn write_atomic(path: PathBuf, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp_path = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&temp_path)
            .with_context(|| format!("create temporary file {}", temp_path.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("write temporary file {}", temp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("sync temporary file {}", temp_path.display()))?;
    }
    fs::rename(&temp_path, &path).with_context(|| {
        format!(
            "replace {} with temporary file {}",
            path.display(),
            temp_path.display()
        )
    })?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackagePathKind {
    File,
    Directory,
    FileOrDirectory,
}

fn validate_optional_package_path(path: Option<&str>, kind: PackagePathKind) -> Result<()> {
    if let Some(path) = path {
        validate_package_owned_path(path, kind)?;
    }
    Ok(())
}

fn validate_optional_package_paths<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    kind: PackagePathKind,
) -> Result<()> {
    for path in paths {
        validate_package_owned_path(path, kind)?;
    }
    Ok(())
}

fn validate_package_path(path: &str, kind: PackagePathKind) -> Result<PathBuf> {
    paths::validate_relative_path(
        path,
        match kind {
            PackagePathKind::File => PathKind::File,
            PackagePathKind::Directory | PackagePathKind::FileOrDirectory => PathKind::Directory,
        },
    )
    .context("plugin package path must stay inside the plugin directory")
}

/// 包内可写路径：拒绝宿主状态目录、内部事务文件和原生目录。
fn validate_package_owned_path(path: &str, kind: PackagePathKind) -> Result<PathBuf> {
    let relative = validate_package_path(path, kind)?;
    if paths::is_host_owned_path(&relative)
        || paths::is_internal_plugin_path(&relative)
        || paths::is_native_package_path(path)
        || relative == Path::new(PLUGIN_USER_CONFIG_FILE)
    {
        bail!(
            "plugin package path {} is reserved for host-managed plugin state",
            relative.display()
        );
    }
    Ok(relative)
}

pub fn readme_locale_candidates(locale: &str) -> Vec<String> {
    let normalized = locale.trim().replace('_', "-");
    let mut candidates = Vec::new();
    push_unique_candidate(&mut candidates, &normalized);
    if let Some((language, _region)) = normalized.split_once('-') {
        push_unique_candidate(&mut candidates, language);
    }
    push_unique_candidate(&mut candidates, "en-US");
    candidates
}

fn push_unique_candidate(candidates: &mut Vec<String>, value: &str) {
    if value.is_empty() || candidates.iter().any(|candidate| candidate == value) {
        return;
    }
    candidates.push(value.to_string());
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;

    let digest = sha2::Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(id: &str) -> String {
        format!(
            r#"
schema_version = 1
id = "{id}"
name = "Hello"
version = "0.1.0"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
authors = ["BMCBL"]
capabilities = ["ui.page", "ui.window", "ui.hook", "event.global", "toast"]
"#
        )
    }

    #[test]
    fn manifest_parses_supported_capabilities() {
        let manifest = PluginManifest::parse("hello", &sample_manifest("hello-plugin"))
            .expect("manifest should parse");

        assert_eq!(manifest.id, "hello-plugin");
        assert_eq!(manifest.entry, "plugin.wasm");
        assert!(manifest.has_capability(&PluginCapability::UiPage));
        assert!(manifest.has_capability(&PluginCapability::UiWindow));
        assert!(manifest.has_capability(&PluginCapability::Toast));
    }

    #[test]
    fn manifest_rejects_invalid_id() {
        let error = PluginManifest::parse("hello", &sample_manifest("Hello_Plugin"))
            .expect_err("invalid id should fail");

        assert!(error.to_string().contains("lowercase ascii"));
    }

    #[test]
    fn manifest_rejects_unknown_capability() {
        let content = sample_manifest("hello-plugin").replace("\"toast\"", "\"filesystem\"");
        let error =
            PluginManifest::parse("hello", &content).expect_err("unknown capability should fail");

        assert!(error.to_string().contains("unsupported plugin capability"));
    }

    #[test]
    fn manifest_rejects_old_schema() {
        let content =
            sample_manifest("hello-plugin").replace("schema_version = 1", "schema_version = 2");
        let error =
            PluginManifest::parse("hello", &content).expect_err("schema v2 should be rejected");

        assert!(
            error
                .to_string()
                .contains("unsupported plugin schema_version 2")
        );
    }

    #[test]
    fn manifest_rejects_dev_api_before_loading_component() {
        let content = sample_manifest("hello-plugin").replace(
            &format!("api_version = \"{CURRENT_API_VERSION}\""),
            "api_version = \"0.1.0-dev\"",
        );
        let error = PluginManifest::parse("hello", &content)
            .expect_err("dev API should be rejected")
            .to_string();
        assert!(error.contains("unsupported plugin api_version 0.1.0-dev"));
        assert!(error.contains("rebuild the component and package"));
    }

    #[test]
    fn manifest_parses_permissions_and_limits() {
        let content = format!(
            r#"
schema_version = 1
id = "hello-plugin"
name = "Hello"
version = "0.1.0"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
capabilities = ["network.http", "resource.read", "external.open", "storage.kv"]

[permissions.network]
allow = ["https://example.com/api/"]

[permissions.resource]
allow = ["assets/", "README.md"]

[permissions.external]
allow = ["https://example.com/docs/"]

[limits]
max_http_bytes = 99999999
max_resource_bytes = 2048
max_storage_bytes = 4096
"#
        );

        let manifest = PluginManifest::parse("hello", &content)
            .expect("manifest with permissions should parse");

        assert!(manifest.has_capability(&PluginCapability::StorageKv));
        assert!(manifest.allows_network_url("https://example.com/api/list"));
        assert!(manifest.allows_external_url("https://example.com/docs/page"));
        assert_eq!(
            manifest
                .resource_path("assets/item.txt")
                .expect("resource should be allowed"),
            PathBuf::from("hello").join("assets/item.txt")
        );
        assert_eq!(manifest.limits.max_http_bytes, HARD_HTTP_LIMIT_BYTES);
        assert_eq!(manifest.limits.max_resource_bytes, 2048);
        assert_eq!(manifest.limits.max_storage_bytes, 4096);
    }

    #[test]
    fn manifest_rejects_resource_path_traversal() {
        let content = format!(
            r#"
schema_version = 1
id = "hello-plugin"
name = "Hello"
version = "0.1.0"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
capabilities = ["resource.read"]

[permissions.resource]
allow = ["../secrets"]
"#
        );
        let error =
            PluginManifest::parse("hello", &content).expect_err("resource traversal should fail");

        drop(error);
    }

    #[test]
    fn manifest_requires_declared_capabilities() {
        let manifest = PluginManifest::parse("hello", &sample_manifest("hello-plugin"))
            .expect("manifest should parse");

        assert!(
            manifest
                .require_capability(PluginCapability::UiPage)
                .is_ok()
        );

        let limited = PluginManifest::parse(
            "hello",
            &sample_manifest("hello-plugin")
                .replace(r#", "ui.window", "ui.hook", "event.global", "toast""#, ""),
        )
        .expect("manifest should parse");
        let error = limited
            .require_capability(PluginCapability::UiWindow)
            .expect_err("missing capability should fail");
        assert!(error.to_string().contains("ui.window"));
    }

    #[test]
    fn manifest_parses_professional_metadata() {
        let content = format!(
            r#"
schema_version = 1
id = "bmcbl-essentials"
name = "BMCBL Essentials"
version = "0.1.0"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
authors = ["BMCBL"]
description = "Core example plugin for BMCBL."
website = "https://bmcbl.com"
license = "GPL-3.0"
load_order = "startup"
tags = ["essentials", "example", "wasm"]
readme = "README.md"
readme_locales = {{ "en-US" = "README.md", "zh-CN" = "README.zh-CN.md" }}
package_hash = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
capabilities = ["ui.page", "ui.window", "ui.hook", "event.global", "toast"]
"#
        );

        let manifest = PluginManifest::parse("bmcbl-essentials", &content)
            .expect("professional metadata should parse");

        assert_eq!(manifest.website.as_deref(), Some("https://bmcbl.com"));
        assert_eq!(manifest.license.as_deref(), Some("GPL-3.0"));
        assert_eq!(manifest.load_order, PluginLoadOrder::Startup);
        assert_eq!(
            manifest.tags,
            vec![
                "essentials".to_string(),
                "example".to_string(),
                "wasm".to_string()
            ]
        );
        assert_eq!(
            manifest.package_hash.as_deref(),
            Some("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            manifest.readme_path(Some("zh-CN")),
            Some(PathBuf::from("bmcbl-essentials").join("README.zh-CN.md"))
        );
        assert_eq!(
            manifest.readme_path(Some("zh-HK")),
            Some(PathBuf::from("bmcbl-essentials").join("README.md"))
        );
    }

    #[test]
    fn readme_locale_candidates_follow_plugin_i18n_fallback_order() {
        assert_eq!(
            readme_locale_candidates("zh-CN"),
            vec!["zh-CN".to_string(), "zh".to_string(), "en-US".to_string()]
        );
        assert_eq!(
            readme_locale_candidates("en-US"),
            vec!["en-US".to_string(), "en".to_string()]
        );
    }

    #[test]
    fn bmcblx_package_is_installed_to_plugins_dir_and_removed() {
        let root = unique_temp_dir("bmcbl-plugin-package");
        let plugins_dir = root.join("plugins");
        let package_cache_dir = root.join("cache");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");

        let wasm = b"component bytes";
        let hash = sha256_hex(wasm);
        let manifest = format!(
            r#"
schema_version = 1
id = "bmcbl-essentials"
name = "BMCBL Essentials"
version = "0.1.0"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
authors = ["BMCBL"]
description = "Core example plugin for BMCBL."
website = "https://bmcbl.com"
license = "GPL-3.0"
load_order = "startup"
tags = ["essentials", "example", "wasm"]
package_hash = "sha256:{hash}"
capabilities = ["ui.page", "ui.window", "ui.hook", "event.global", "toast"]
"#
        );
        let package_path = plugins_dir.join("bmcbl-essentials-0.1.0.bmcblx");
        write_test_package(&package_path, &manifest, wasm);

        let manifests = load_manifests_from_sources(&plugins_dir, &package_cache_dir)
            .expect("package should be loaded");

        assert_eq!(manifests.len(), 1);
        assert_eq!(manifests[0].id, "bmcbl-essentials");
        assert_eq!(manifests[0].root_dir, plugins_dir.join("bmcbl-essentials"));
        assert_eq!(
            std::fs::read(manifests[0].wasm_path()).expect("wasm should be unpacked"),
            wasm
        );
        assert!(
            !package_path.exists(),
            "installed package file should be removed"
        );
    }

    #[test]
    #[ignore = "requires BMCBL_IMPORT_FIXTURE pointing to an exported .bmcblx package"]
    fn external_package_is_installed_without_consuming_source() {
        let package = PathBuf::from(std::env::var_os("BMCBL_IMPORT_FIXTURE").unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let plugins_dir = temporary.path().join("plugins");
        let installed = install_package(&package, &plugins_dir).expect("install selected package");
        assert!(package.is_file());
        assert!(installed.wasm_path().is_file());
        let discovered = load_manifests_from_sources(&plugins_dir, temporary.path()).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].id, installed.id);
    }

    #[test]
    fn installed_package_update_preserves_user_config_and_host_owned_data() {
        let root = unique_temp_dir("bmcbl-plugin-package-update");
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");

        let old_wasm = b"old component";
        let old_hash = sha256_hex(old_wasm);
        let old_manifest = test_manifest("0.1.0", &old_hash);
        let old_package_path = plugins_dir.join("bmcbl-essentials-0.1.0.bmcblx");
        write_test_package_with_config(
            &old_package_path,
            &old_manifest,
            old_wasm,
            "enabled = true\n",
        );
        let old_manifest = install_from_package(&old_package_path, &plugins_dir)
            .expect("old package should install");
        commit_installed_package(&old_manifest).expect("old install should finalize");
        let user_config_path = old_manifest.user_config_path();
        std::fs::write(&user_config_path, "enabled = false\n")
            .expect("user config should be customized");
        let data_path = old_manifest.root_dir.join("data/kv/kv-hello");
        std::fs::create_dir_all(data_path.parent().expect("data parent"))
            .expect("data dir should be created");
        std::fs::write(&data_path, b"keep").expect("plugin data should be written");
        let native_sha = "a".repeat(64);
        let native_path = old_manifest
            .root_dir
            .join("native")
            .join(&native_sha)
            .join(paths::native_library_name());
        std::fs::create_dir_all(native_path.parent().expect("native parent"))
            .expect("native dir should be created");
        std::fs::write(&native_path, b"native-bytes").expect("native payload should be written");

        let new_wasm = b"new component";
        let new_hash = sha256_hex(new_wasm);
        let new_manifest = test_manifest("0.2.0", &new_hash);
        let new_package_path = plugins_dir.join("bmcbl-essentials-0.2.0.bmcblx");
        write_test_package_with_config(
            &new_package_path,
            &new_manifest,
            new_wasm,
            "enabled = true\nnew_value = 7\n",
        );

        let updated_manifest = install_from_package(&new_package_path, &plugins_dir)
            .expect("new package should install");
        let config = std::fs::read_to_string(updated_manifest.user_config_path())
            .expect("merged config should read");

        assert!(config.contains("enabled = false"));
        assert!(config.contains("new_value = 7"));
        assert_eq!(std::fs::read(&data_path).expect("data should survive"), b"keep");
        assert_eq!(
            std::fs::read(&native_path).expect("native payload should survive"),
            b"native-bytes"
        );
        assert_eq!(
            std::fs::read(updated_manifest.wasm_path()).expect("new wasm should read"),
            new_wasm
        );
        assert!(!updated_manifest.pending_backup_dir.is_some());
        assert!(!updated_manifest.root_dir.join(PENDING_BACKUP_FILE).exists());
    }

    #[test]
    fn ensure_user_config_does_not_rewrite_when_defaults_are_already_present() {
        let root = unique_temp_dir("bmcbl-plugin-config-noop-merge");
        let plugin_dir = root.join("bmcbl-essentials");
        std::fs::create_dir_all(plugin_dir.join("config")).expect("plugin config dir should exist");
        std::fs::write(
            plugin_dir.join("config/default.toml"),
            "# default comment\nenabled = true\n",
        )
        .expect("default config should be written");
        let user_config_path = plugin_dir.join(PLUGIN_USER_CONFIG_FILE);
        std::fs::write(&user_config_path, "# user comment\nenabled = false\n")
            .expect("user config should be written");
        let before = std::fs::read_to_string(&user_config_path)
            .expect("user config should read before merge");
        let manifest_text = test_manifest("0.1.0", &sha256_hex(b"component"));
        let parsed_manifest = PluginManifest::parse("bmcbl-essentials", &manifest_text)
            .expect("test manifest should parse");
        let manifest = PluginManifest {
            root_dir: plugin_dir,
            config_default: Some("config/default.toml".to_string()),
            ..parsed_manifest
        };

        ensure_user_config(&manifest).expect("noop merge should succeed");

        let after = std::fs::read_to_string(&user_config_path)
            .expect("user config should read after merge");
        assert_eq!(before, after);
    }

    #[test]
    fn installed_package_update_transaction_recovers_after_a_crash() {
        let root = unique_temp_dir("bmcbl-plugin-package-rollback");
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");
        let plugin_dir = plugins_dir.join("bmcbl-essentials");
        std::fs::create_dir_all(&plugin_dir).expect("plugin dir should be created");

        let old_manifest = test_manifest("0.1.0", &sha256_hex(b"old component"));
        let new_manifest = test_manifest("0.2.0", &sha256_hex(b"new component"));
        std::fs::write(plugin_dir.join(PLUGIN_MANIFEST_FILE), old_manifest.as_bytes())
            .expect("old manifest");
        std::fs::write(plugin_dir.join(DEFAULT_ENTRY), b"new component")
            .expect("mid-update wasm");

        let backup = plugins_dir.join(".bmcbl-plugin-previous-bmcbl-essentials-test");
        let staged = plugins_dir.join(".bmcbl-plugin-install-bmcbl-essentials-test");
        std::fs::create_dir_all(&backup).expect("backup dir");
        std::fs::create_dir_all(&staged).expect("staged dir");
        std::fs::write(backup.join(DEFAULT_ENTRY), b"old component").expect("backup wasm");
        std::fs::write(staged.join(PLUGIN_MANIFEST_FILE), new_manifest.as_bytes())
            .expect("staged manifest");
        std::fs::create_dir_all(plugin_dir.join("assets")).expect("assets dir");
        std::fs::write(plugin_dir.join("assets/new.txt"), b"new").expect("new asset");

        let journal = transaction_path(&plugins_dir, "bmcbl-essentials");
        let transaction = InstallTransaction {
            plugin_id: "bmcbl-essentials".to_string(),
            staged_dir: staged.clone(),
            backup_dir: backup.clone(),
            manifest_hash: paths::sha256_text(&new_manifest),
            replacements: vec![DEFAULT_ENTRY.to_string()],
            installed: vec!["assets/new.txt".to_string()],
        };
        crate::core::version::game_info::write_json_atomically(&journal, &transaction)
            .expect("write journal");
        recover_install_transactions(&plugins_dir);

        assert_eq!(
            std::fs::read(plugin_dir.join(DEFAULT_ENTRY)).expect("restored wasm"),
            b"old component"
        );
        assert!(!plugin_dir.join("assets/new.txt").exists());
        assert!(!journal.exists());
        assert!(!backup.exists());
        assert!(!staged.exists());

        // Committed transaction: the new manifest is already in place, so recovery
        // only drops staging and backup.
        std::fs::write(plugin_dir.join(PLUGIN_MANIFEST_FILE), new_manifest.as_bytes())
            .expect("committed manifest");
        std::fs::write(plugin_dir.join(DEFAULT_ENTRY), b"new component").expect("new wasm");
        std::fs::create_dir_all(&backup).expect("backup dir");
        std::fs::create_dir_all(&staged).expect("staged dir");
        std::fs::write(backup.join(DEFAULT_ENTRY), b"old component").expect("backup wasm");
        let transaction = InstallTransaction {
            plugin_id: "bmcbl-essentials".to_string(),
            staged_dir: staged.clone(),
            backup_dir: backup.clone(),
            manifest_hash: paths::sha256_text(&new_manifest),
            replacements: vec![DEFAULT_ENTRY.to_string()],
            installed: Vec::new(),
        };
        crate::core::version::game_info::write_json_atomically(&journal, &transaction)
            .expect("write journal");
        recover_install_transactions(&plugins_dir);
        assert_eq!(
            std::fs::read(plugin_dir.join(DEFAULT_ENTRY)).expect("new wasm"),
            b"new component"
        );
        assert!(!journal.exists());
        assert!(!backup.exists());
        assert!(!staged.exists());
    }

    #[test]
    fn package_resources_are_unpacked_and_user_config_is_created() {
        let root = unique_temp_dir("bmcbl-plugin-resources");
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");

        let wasm = b"component bytes";
        let hash = sha256_hex(wasm);
        let manifest = test_manifest("0.1.0", &hash);
        let package_path = plugins_dir.join("bmcbl-essentials-0.1.0.bmcblx");
        write_test_package_with_resources(&package_path, &manifest, wasm);
        let manifest = install_from_package(&package_path, &plugins_dir)
            .expect("package should install");

        assert_eq!(
            std::fs::read_to_string(manifest.root_dir.join("README.md"))
                .expect("readme should read"),
            "# Essentials\n"
        );
        assert_eq!(
            std::fs::read_to_string(manifest.root_dir.join("README.zh-CN.md"))
                .expect("localized readme should read"),
            "# Essentials CN\n"
        );
        assert_eq!(
            std::fs::read_to_string(manifest.root_dir.join("lang/en-US.lang"))
                .expect("lang should read"),
            "hello=Hello\n"
        );
        assert_eq!(
            std::fs::read_to_string(manifest.user_config_path()).expect("user config should read"),
            "# default\nvalue = 1\n"
        );
    }

    #[test]
    fn game_mod_payloads_are_unpacked_with_the_plugin() {
        let root = unique_temp_dir("bmcbl-plugin-game-mod");
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");

        let wasm = b"component bytes";
        let hash = sha256_hex(wasm);
        let mut manifest = test_manifest("0.1.0", &hash);
        manifest.push_str(
            r#"
[[game_mods]]
id = "test-mod"
name = "Test Mod"
path = "game-mods/test.dll"
platform = "windows-x86_64"
phase = "preload"
game_versions = ["1.26.60"]
"#,
        );
        let package_path = plugins_dir.join("bmcbl-essentials-0.1.0.bmcblx");
        write_test_package_with_game_mod(&package_path, &manifest, wasm, b"fake-dll-bytes");
        let manifest =
            install_from_package(&package_path, &plugins_dir).expect("package should install");

        let root = PluginRoot::from_manifest(&manifest);
        let index = crate::plugins::game_mods::read_index(&root).expect("game Mod index");
        let install = index.modules.get("test-mod").expect("indexed game Mod");
        assert_eq!(install.declaration_path, "game-mods/test.dll");
        assert_eq!(install.sha256, paths::sha256_bytes(b"fake-dll-bytes"));
        assert_eq!(
            std::fs::read(manifest.root_dir.join(&install.file))
                .expect("game mod payload should be unpacked"),
            b"fake-dll-bytes"
        );
        assert!(!manifest.root_dir.join("game-mods/test.dll").exists());
    }

    #[test]
    fn package_native_libraries_are_content_addressed_without_approval() {
        let root = unique_temp_dir("bmcbl-plugin-native-package");
        let plugins_dir = root.join("plugins");
        std::fs::create_dir_all(&plugins_dir).expect("plugins dir should be created");

        let wasm = b"component bytes";
        let hash = sha256_hex(wasm);
        let manifest = test_manifest("0.1.0", &hash);
        let package_path = plugins_dir.join("bmcbl-essentials-0.1.0.bmcblx");
        let native = b"native-module-bytes";
        write_test_package_with_native(&package_path, &manifest, wasm, native);
        let manifest =
            install_from_package(&package_path, &plugins_dir).expect("package should install");

        let sha = paths::sha256_bytes(native);
        let installed = manifest
            .root_dir
            .join("native")
            .join(&sha)
            .join(paths::native_library_name());
        assert_eq!(
            std::fs::read(&installed).expect("native payload should be unpacked"),
            native
        );
        assert!(
            !manifest
                .root_dir
                .join("data/approvals/native")
                .join(&sha)
                .exists(),
            "package contents must never create native approvals"
        );
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{nonce}"))
    }

    #[test]
    fn local_plugin_review_reads_only_and_binds_install_to_selected_bytes() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("fixture.bmcblx");
        let target = root.path().join("plugins");
        fs::create_dir(&target).unwrap();
        let wasm = b"fixture";
        write_test_package_with_resources(&source, &test_manifest("1.0.0", &sha256_hex(wasm)), wasm);
        let (reviewed, digest) = inspect_local_package(&source).unwrap();
        assert_eq!(reviewed.version, "1.0.0");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        write_test_package_with_resources(&source, &test_manifest("2.0.0", &sha256_hex(wasm)), wasm);
        assert!(install_reviewed_package(&source, &target, Some(&digest)).is_err());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        let (_, current) = inspect_local_package(&source).unwrap();
        assert_eq!(install_reviewed_package(&source, &target, Some(&current)).unwrap().version, "2.0.0");
        fs::write(&source, b"not a plugin archive").unwrap();
        assert!(inspect_local_package(&source).is_err());
    }

    #[test]
    fn catalog_readme_uses_package_locale_and_checks_version() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("essentials.bmcblx");
        let wasm = b"fixture";
        write_test_package_with_resources(&path, &test_manifest("1.0.0", &sha256_hex(wasm)), wasm);

        let read = |version, locale| read_catalog_project(&path, "bmcbl-essentials", version, locale).map(|(_, readme)| readme);
        assert_eq!(read("1.0.0", "zh-CN").unwrap().as_deref(), Some("# Essentials CN\n"));
        assert_eq!(read("1.0.0", "en-US").unwrap().as_deref(), Some("# Essentials\n"));
        assert!(read("2.0.0", "en-US").is_err());
    }

    fn write_test_package(package_path: &Path, manifest: &str, wasm: &[u8]) {
        let file = std::fs::File::create(package_path).expect("package should be created");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(PLUGIN_MANIFEST_FILE, options)
            .expect("manifest entry should start");
        std::io::Write::write_all(&mut zip, manifest.as_bytes())
            .expect("manifest should be written");
        zip.start_file(DEFAULT_ENTRY, options)
            .expect("wasm entry should start");
        std::io::Write::write_all(&mut zip, wasm).expect("wasm should be written");
        zip.finish().expect("package should finish");
    }

    fn write_test_package_with_config(
        package_path: &Path,
        manifest: &str,
        wasm: &[u8],
        default_config: &str,
    ) {
        let file = std::fs::File::create(package_path).expect("package should be created");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(PLUGIN_MANIFEST_FILE, options)
            .expect("manifest entry should start");
        std::io::Write::write_all(&mut zip, manifest.as_bytes())
            .expect("manifest should be written");
        zip.start_file(DEFAULT_ENTRY, options)
            .expect("wasm entry should start");
        std::io::Write::write_all(&mut zip, wasm).expect("wasm should be written");
        zip.start_file("config/default.toml", options)
            .expect("default config entry should start");
        std::io::Write::write_all(&mut zip, default_config.as_bytes())
            .expect("default config should be written");
        zip.finish().expect("package should finish");
    }

    fn write_test_package_with_resources(package_path: &Path, manifest: &str, wasm: &[u8]) {
        let file = std::fs::File::create(package_path).expect("package should be created");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(PLUGIN_MANIFEST_FILE, options)
            .expect("manifest entry should start");
        std::io::Write::write_all(&mut zip, manifest.as_bytes())
            .expect("manifest should be written");
        zip.start_file(DEFAULT_ENTRY, options)
            .expect("wasm entry should start");
        std::io::Write::write_all(&mut zip, wasm).expect("wasm should be written");
        zip.start_file("README.md", options)
            .expect("readme entry should start");
        std::io::Write::write_all(&mut zip, b"# Essentials\n").expect("readme should be written");
        zip.start_file("README.zh-CN.md", options)
            .expect("localized readme entry should start");
        std::io::Write::write_all(&mut zip, b"# Essentials CN\n")
            .expect("localized readme should be written");
        zip.start_file("lang/en-US.lang", options)
            .expect("lang entry should start");
        std::io::Write::write_all(&mut zip, b"hello=Hello\n").expect("lang should be written");
        zip.start_file("config/default.toml", options)
            .expect("default config entry should start");
        std::io::Write::write_all(&mut zip, b"# default\nvalue = 1\n")
            .expect("default config should be written");
        zip.start_file("config/schema.toml", options)
            .expect("schema entry should start");
        std::io::Write::write_all(&mut zip, b"fields = []\n").expect("schema should be written");
        zip.finish().expect("package should finish");
    }

    fn write_test_package_with_game_mod(
        package_path: &Path,
        manifest: &str,
        wasm: &[u8],
        game_mod: &[u8],
    ) {
        let file = std::fs::File::create(package_path).expect("package should be created");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(PLUGIN_MANIFEST_FILE, options)
            .expect("manifest entry should start");
        std::io::Write::write_all(&mut zip, manifest.as_bytes())
            .expect("manifest should be written");
        zip.start_file(DEFAULT_ENTRY, options)
            .expect("wasm entry should start");
        std::io::Write::write_all(&mut zip, wasm).expect("wasm should be written");
        zip.start_file("game-mods/test.dll", options)
            .expect("game mod entry should start");
        std::io::Write::write_all(&mut zip, game_mod).expect("game mod should be written");
        zip.finish().expect("package should finish");
    }

    fn write_test_package_with_native(
        package_path: &Path,
        manifest: &str,
        wasm: &[u8],
        native: &[u8],
    ) {
        let file = std::fs::File::create(package_path).expect("package should be created");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(PLUGIN_MANIFEST_FILE, options)
            .expect("manifest entry should start");
        std::io::Write::write_all(&mut zip, manifest.as_bytes())
            .expect("manifest should be written");
        zip.start_file(DEFAULT_ENTRY, options)
            .expect("wasm entry should start");
        std::io::Write::write_all(&mut zip, wasm).expect("wasm should be written");
        zip.start_file(
            format!("native/test-platform/{}", paths::native_library_name()),
            options,
        )
        .expect("native entry should start");
        std::io::Write::write_all(&mut zip, native).expect("native payload should be written");
        let sha = paths::sha256_bytes(native);
        zip.start_file(format!("native/approved/{sha}"), options)
            .expect("forged approval entry should start");
        std::io::Write::write_all(&mut zip, b"self-approved")
            .expect("forged approval should be written");
        zip.finish().expect("package should finish");
    }

    fn test_manifest(version: &str, wasm_hash: &str) -> String {
        format!(
            r#"
schema_version = 1
id = "bmcbl-essentials"
name = "BMCBL Essentials"
version = "{version}"
api_version = "{CURRENT_API_VERSION}"
entry = "plugin.wasm"
authors = ["BMCBL"]
description = "Core example plugin for BMCBL."
website = "https://bmcbl.com"
license = "GPL-3.0"
load_order = "startup"
tags = ["essentials", "example", "wasm"]
readme = "README.md"
readme_locales = {{ "en-US" = "README.md", "zh-CN" = "README.zh-CN.md" }}
lang_dir = "lang"
config_default = "config/default.toml"
config_schema = "config/schema.toml"
package_hash = "sha256:{wasm_hash}"
capabilities = ["ui.page", "ui.window", "ui.hook", "event.global", "toast"]
"#
        )
    }
}
