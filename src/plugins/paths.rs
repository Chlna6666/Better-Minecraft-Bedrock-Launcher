//! 插件根目录布局与路径安全。
//!
//! 一个插件只有一个资源根：`plugins/<plugin_id>/`。原生库、批准状态、游戏
//! Mod 与 KV 数据都按固定子目录归属到该根下，更新时宿主状态（`config.toml`、
//! `data/`、`native/`）永远不会被安装包替换或移动。

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

pub const PLUGIN_MANIFEST_FILE: &str = "plugin.toml";
pub const PLUGIN_USER_CONFIG_FILE: &str = "config.toml";
pub const ASSETS_DIR: &str = "assets";
pub const GAME_MODS_DIR: &str = "game-mods";
pub const NATIVE_DIR: &str = "native";
pub const DATA_DIR: &str = "data";
pub const CACHE_DIR: &str = "cache";
pub const TEMP_DIR: &str = "temp";
pub const APPROVALS_DIR: &str = "approvals";
pub const KV_DIR: &str = "kv";
pub const NATIVE_APPROVALS_DIR: &str = "native";
pub const GAME_MOD_APPROVALS_FILE: &str = "game-mods.json";
pub const GAME_MOD_INDEX_FILE: &str = "game-mods.json";

const MAX_RELATIVE_PATH_BYTES: usize = 512;
const MAX_COMPONENT_BYTES: usize = 255;
const MAX_NATIVE_BYTES: u64 = 128 * 1024 * 1024;
const WINDOWS_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathKind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReparsePolicy {
    /// 允许根内的普通符号链接，但仍要求 canonical 路径位于根内。
    Contain,
    /// 拒绝路径链上的任何符号链接/junction（宿主可写目录使用）。
    Reject,
}

/// 单个已安装插件的根目录。
#[derive(Clone, Debug)]
pub struct PluginRoot {
    root: PathBuf,
    plugin_id: String,
}

impl PluginRoot {
    /// 由插件根父目录与插件 ID 构造；不要求目录已存在。
    pub fn new(plugins_dir: &Path, plugin_id: &str) -> Result<Self> {
        super::manifest::validate_plugin_id(plugin_id)?;
        Ok(Self {
            root: plugins_dir.join(plugin_id),
            plugin_id: plugin_id.to_owned(),
        })
    }

    /// 由已解析的根目录构造（安装临时目录、开发目录）。
    pub fn at(root: PathBuf, plugin_id: &str) -> Result<Self> {
        super::manifest::validate_plugin_id(plugin_id)?;
        Ok(Self {
            root,
            plugin_id: plugin_id.to_owned(),
        })
    }

    pub fn from_manifest(manifest: &super::manifest::PluginManifest) -> Self {
        Self {
            root: manifest.root_dir.clone(),
            plugin_id: manifest.id.clone(),
        }
    }

    /// 已安装插件的根：必须真实存在、位于 `plugins_dir` 下且本身不是链接。
    pub fn existing(plugins_dir: &Path, plugin_id: &str) -> Result<Self> {
        let plugin = Self::new(plugins_dir, plugin_id)?;
        plugin.require_real_root()?;
        let canonical_root = plugin
            .root
            .canonicalize()
            .with_context(|| format!("canonicalize plugin {}", plugin.root.display()))?;
        let canonical_parent = plugins_dir
            .canonicalize()
            .with_context(|| format!("canonicalize plugins dir {}", plugins_dir.display()))?;
        if canonical_root.parent() != Some(canonical_parent.as_path()) {
            bail!(
                "plugin {} must live directly under {}",
                canonical_root.display(),
                canonical_parent.display()
            );
        }
        Ok(Self {
            root: canonical_root,
            plugin_id: plugin.plugin_id,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join(PLUGIN_MANIFEST_FILE)
    }

    pub fn entry_path(&self, entry: &str) -> Result<PathBuf> {
        Ok(self
            .root
            .join(validate_relative_path(entry, PathKind::File)?))
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join(PLUGIN_USER_CONFIG_FILE)
    }

    pub fn assets_dir(&self) -> PathBuf {
        self.root.join(ASSETS_DIR)
    }

    pub fn game_mods_dir(&self) -> PathBuf {
        self.root.join(GAME_MODS_DIR)
    }

    pub fn native_dir(&self) -> PathBuf {
        self.root.join(NATIVE_DIR)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join(DATA_DIR)
    }

    pub fn kv_dir(&self) -> PathBuf {
        self.data_dir().join(KV_DIR)
    }

    pub fn approvals_dir(&self) -> PathBuf {
        self.data_dir().join(APPROVALS_DIR)
    }

    pub fn native_approval(&self, sha256: &str) -> Result<PathBuf> {
        validate_digest(sha256)?;
        Ok(self.approvals_dir().join(NATIVE_APPROVALS_DIR).join(sha256))
    }

    pub fn game_mod_approvals(&self) -> PathBuf {
        self.approvals_dir().join(GAME_MOD_APPROVALS_FILE)
    }

    pub fn game_mod_index(&self) -> PathBuf {
        self.data_dir().join(GAME_MOD_INDEX_FILE)
    }

    pub fn native_module(&self, sha256: &str) -> Result<PathBuf> {
        validate_digest(sha256)?;
        Ok(self.native_dir().join(sha256).join(native_library_name()))
    }

    pub fn installed_game_mod(&self, module_id: &str, sha256: &str) -> Result<PathBuf> {
        super::manifest::validate_plugin_id(module_id)?;
        validate_digest(sha256)?;
        Ok(self
            .game_mods_dir()
            .join(module_id)
            .join(format!("{sha256}.dll")))
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.root.join(CACHE_DIR)
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.root.join(TEMP_DIR)
    }

    pub fn ensure_root(&self) -> Result<()> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) => {
                ensure_real_dir(&self.root, &metadata)?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let parent = self
                    .root
                    .parent()
                    .context("plugin root has no parent directory")?;
                fs::create_dir_all(parent)
                    .with_context(|| format!("create plugin parent {}", parent.display()))?;
                fs::create_dir(&self.root)
                    .with_context(|| format!("create plugin root {}", self.root.display()))?;
                Ok(())
            }
            Err(error) => {
                Err(error).with_context(|| format!("inspect plugin root {}", self.root.display()))
            }
        }
    }

    /// 按需创建根内目录，逐段拒绝符号链接/junction。
    pub fn ensure_dir(&self, relative: impl AsRef<Path>) -> Result<PathBuf> {
        let relative = sanitize_relative_os(relative.as_ref())?;
        self.ensure_root()?;
        let mut current = self.root.clone();
        for component in relative.components() {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) => ensure_real_dir(&current, &metadata)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&current)
                        .with_context(|| format!("create {}", current.display()))?;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("inspect {}", current.display()));
                }
            }
        }
        Ok(current)
    }

    /// 解析根内已存在的路径；`Reject` 会拒绝链路上的任何链接/junction。
    pub fn resolve_existing(
        &self,
        relative: impl AsRef<Path>,
        kind: PathKind,
        policy: ReparsePolicy,
    ) -> Result<PathBuf> {
        let relative = sanitize_relative_os(relative.as_ref())?;
        let canonical_root = self
            .root
            .canonicalize()
            .with_context(|| format!("canonicalize plugin {}", self.root.display()))?;
        if policy == ReparsePolicy::Reject {
            reject_reparse_components(&self.root, &relative)?;
        }
        let candidate = self.root.join(&relative);
        let canonical = candidate
            .canonicalize()
            .with_context(|| format!("canonicalize {}", candidate.display()))?;
        if !canonical.starts_with(&canonical_root) {
            bail!("{} escapes the plugin root", relative.display());
        }
        match kind {
            PathKind::File if !canonical.is_file() => {
                bail!("{} is not a file", relative.display())
            }
            PathKind::Directory if !canonical.is_dir() => {
                bail!("{} is not a directory", relative.display())
            }
            _ => {}
        }
        Ok(canonical)
    }

    fn require_real_root(&self) -> Result<()> {
        let metadata = fs::symlink_metadata(&self.root)
            .with_context(|| format!("inspect plugin root {}", self.root.display()))?;
        ensure_real_dir(&self.root, &metadata)
    }
}

fn ensure_real_dir(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if is_reparse_point(path, metadata) || metadata.file_type().is_symlink() {
        bail!("{} must not be a symlink or junction", path.display());
    }
    if !metadata.is_dir() {
        bail!("{} is not a directory", path.display());
    }
    Ok(())
}

fn reject_reparse_components(root: &Path, relative: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_reparse_point(&current, &metadata) || metadata.file_type().is_symlink() {
                    bail!("{} must not be a symlink or junction", current.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", current.display()));
            }
        }
    }
    Ok(())
}

fn is_reparse_point(path: &Path, metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let _ = path;
        metadata.file_attributes() & WINDOWS_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
    }
}

/// 统一的包内相对路径校验（`plugin.toml` 字段、zip 成员、资源 allowlist）。
pub fn validate_relative_path(value: &str, kind: PathKind) -> Result<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        bail!("path must not be empty");
    }
    if value.len() > MAX_RELATIVE_PATH_BYTES {
        bail!("path is too long");
    }
    if value.contains('\\') {
        bail!("path must use '/' separators");
    }
    if value.contains(':') {
        bail!("path must not contain ':'");
    }
    if value.starts_with('/') {
        bail!("path must be relative");
    }
    if kind == PathKind::File && value.ends_with('/') {
        bail!("file path must not end with '/'");
    }
    let value = value.trim_end_matches('/');
    if value.is_empty() {
        bail!("path must not be empty");
    }
    let mut relative = PathBuf::new();
    for segment in value.split('/') {
        validate_segment(segment)?;
        relative.push(segment);
    }
    if matches!(
        Path::new(&relative).components().next(),
        Some(Component::RootDir | Component::Prefix(_) | Component::ParentDir)
    ) {
        bail!("path must stay inside the plugin package");
    }
    Ok(relative)
}

fn validate_segment(segment: &str) -> Result<()> {
    if segment.is_empty() || segment == "." || segment == ".." {
        bail!("path contains an invalid component");
    }
    if segment.len() > MAX_COMPONENT_BYTES {
        bail!("path component is too long");
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        bail!("path component must not end with '.' or ' '");
    }
    if segment.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        bail!("path component contains a control character");
    }
    if is_windows_reserved_name(segment) {
        bail!("path component uses a reserved device name");
    }
    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 内部相对路径（已知 `PathBuf`）的同规则校验，不要求 UTF-8 语义。
pub fn sanitize_relative_os(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        bail!("path must be a non-empty relative path");
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(segment) => {
                let segment = segment
                    .to_str()
                    .context("path component is not valid UTF-8")?;
                validate_segment(segment)?;
                relative.push(segment);
            }
            _ => bail!("path must not contain '.', '..' or a root prefix"),
        }
    }
    Ok(relative)
}

/// 安装包中属于宿主/用户状态、绝不能由包内容写入的路径。
pub fn is_host_owned_path(relative: &Path) -> bool {
    if relative == Path::new(PLUGIN_USER_CONFIG_FILE) {
        return true;
    }
    match relative.components().next() {
        Some(Component::Normal(first)) => {
            first == DATA_DIR || first == CACHE_DIR || first == TEMP_DIR
        }
        _ => false,
    }
}

/// Host-written or content-addressed subtrees that must not invalidate the
/// plugin source cache or trigger a wasm reload.
pub fn is_stamp_excluded(relative: &Path) -> bool {
    is_internal_plugin_path(relative)
        || relative == Path::new(PLUGIN_USER_CONFIG_FILE)
        || match relative.components().next() {
            Some(Component::Normal(first)) => {
                first == DATA_DIR
                    || first == CACHE_DIR
                    || first == TEMP_DIR
                    || first == NATIVE_DIR
                    || first == GAME_MODS_DIR
            }
            _ => false,
        }
}

pub fn is_native_package_path(name: &str) -> bool {
    name == NATIVE_DIR || name.starts_with(&format!("{NATIVE_DIR}/"))
}

pub fn is_internal_plugin_path(relative: &Path) -> bool {
    relative.components().next().is_some_and(|component| {
        component
            .as_os_str()
            .to_string_lossy()
            .starts_with(".bmcbl-plugin-")
    })
}

pub fn native_library_name() -> String {
    format!(
        "{}module{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

pub fn validate_digest(value: &str) -> Result<()> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        Ok(())
    } else {
        bail!("expected a lowercase SHA-256 digest");
    }
}

pub fn sha256_file(path: &Path, max_bytes: u64) -> Result<String> {
    let mut input = fs::File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(max_bytes + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    let mut total = 0_u64;
    loop {
        let read = input
            .read(&mut buffer)
            .with_context(|| format!("read {}", path.display()))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hash.update(&buffer[..read]);
    }
    if total == 0 || total > max_bytes {
        bail!("{} has an invalid size", path.display());
    }
    Ok(hex::encode(hash.finalize()))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hex::encode(hash.finalize())
}

pub fn sha256_text(value: &str) -> String {
    sha256_bytes(value.as_bytes())
}

pub const MAX_NATIVE_MODULE_BYTES: u64 = MAX_NATIVE_BYTES;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_escape_or_use_windows_aliases() {
        for path in [
            "../secret",
            "/etc/passwd",
            "C:/Windows/system32",
            "C:evil.wasm",
            "game-mods/../../x.dll",
            "assets\\icon.png",
            "game-mods/a:b.dll",
            "CON",
            "assets/nul.txt",
            "assets/trailing.",
            "assets/mid /file.txt",
            "./assets/icon.png",
            "assets//icon.png",
        ] {
            assert!(
                validate_relative_path(path, PathKind::File).is_err(),
                "expected rejection: {path}"
            );
        }
        assert!(validate_relative_path("assets/icon.png", PathKind::File).is_ok());
        assert!(validate_relative_path("lang/", PathKind::Directory).is_ok());
    }

    #[test]
    fn reserves_host_owned_and_internal_paths() {
        for path in ["data", "data/kv", "cache/x", "temp/x", "config.toml"] {
            assert!(is_host_owned_path(Path::new(path)), "{path}");
        }
        assert!(!is_host_owned_path(Path::new("assets/data/x")));
        assert!(is_internal_plugin_path(Path::new(".bmcbl-plugin-backup")));
        assert!(is_native_package_path("native/windows-x86_64/module.dll"));
        assert!(!is_native_package_path("nativex/module.dll"));
    }

    #[test]
    fn ensure_dir_rejects_links_in_the_chain() {
        let base = std::env::temp_dir().join(format!(
            "bmcbl-plugin-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&base).expect("create base");
        let plugin = PathBuf::from("hello-plugin");
        let root = PluginRoot::new(&base, "hello-plugin").expect("root");
        fs::create_dir(base.join(&plugin)).expect("create plugin");
        root.ensure_dir("data/approvals").expect("create data");
        assert!(base.join(&plugin).join("data/approvals").is_dir());

        #[cfg(unix)]
        {
            let outside = base.join("outside");
            fs::create_dir_all(&outside).expect("create outside");
            std::os::unix::fs::symlink(&outside, base.join(&plugin).join("cache"))
                .expect("symlink");
            assert!(root.ensure_dir("cache/temp").is_err());
        }

        fs::remove_dir_all(&base).expect("cleanup");
    }
}
