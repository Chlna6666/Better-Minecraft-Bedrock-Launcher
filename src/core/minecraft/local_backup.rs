//! Local, offline asset archives. Explicit source/destination; never replace or merge.
use super::{
    cloud_saves::{archive, repository},
    import,
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::{Builder, TempDir};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_ARCHIVE: u64 = MAX_BYTES + 256 * 1024 * 1024;
const MAX_FILES: usize = 100_000;
const MAX_PREVIEW: u64 = 64 * 1024 * 1024;
const MAX_PREVIEW_FILE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    World,
    ResourcePack,
    BehaviorPack,
    SkinPack,
    Pack,
}
impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::World => "world",
            Self::ResourcePack => "resource-pack",
            Self::BehaviorPack => "behavior-pack",
            Self::SkinPack => "skin-pack",
            Self::Pack => "pack",
        }
    }
    fn is_world(self) -> bool {
        self == Self::World
    }
    fn matches(self, other: Self) -> bool {
        self == other || self == Self::Pack && other != Self::World && other != Self::Pack
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    pub kind: Kind,
    pub path: PathBuf,
    pub files: usize,
    pub content_bytes: u64,
    pub archive_bytes: u64,
    pub sha256: String,
}
type Inventory = BTreeMap<String, (u64, SystemTime)>;
fn asset_path(name: &str) -> Result<()> {
    archive::safe_path(name).map_err(|e| anyhow!("不安全的资产路径：{e:?}"))?;
    // Do not archive launcher/account configuration or obvious credential files.
    // Ordinary world player state is part of a world backup, not a launcher credential.
    ensure!(
        !name.split('/').any(|part| {
            let s = part.to_ascii_lowercase();
            matches!(
                s.as_str(),
                ".git"
                    | ".env"
                    | ".ssh"
                    | "accounts.json"
                    | "accounts.toml"
                    | "account.json"
                    | "tokens.json"
                    | "token.json"
                    | "credentials.json"
                    | "credentials.toml"
                    | "auth.json"
                    | "settings.toml"
                    | "login.json"
                    | "cookies.sqlite"
            ) || s.starts_with(".env.")
                || s.ends_with(".pfx")
                || s.ends_with(".p12")
                || s.ends_with(".pem")
        }),
        "资产目录包含禁止归档的账户或凭证文件名"
    );
    Ok(())
}
pub(crate) fn validate_folder_name(name: &str) -> Result<()> {
    ensure!(
        !name.contains('/') && !name.is_empty(),
        "必须指定单一资产文件夹名称"
    );
    asset_path(name)
}
fn dir(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    archive::directories(&absolute).map_err(|e| anyhow!("目录必须存在且不能经过链接：{e:?}"))?;
    Ok(fs::canonicalize(absolute)?)
}
fn safe_file(path: &Path) -> Result<File> {
    archive::regular_file(path).map_err(|e| anyhow!("无法安全读取文件：{e:?}"))
}
fn idle() -> Result<()> {
    archive::game_closed().map_err(|e| anyhow!("请先关闭游戏：{e:?}"))
}
fn output(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let parent = absolute.parent().ok_or_else(|| anyhow!("缺少目标父目录"))?;
    let leaf = absolute
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or_else(|| anyhow!("目标名称无效"))?;
    validate_folder_name(leaf)?;
    let target = dir(parent)?.join(leaf);
    ensure!(
        !target.try_exists()?
            && fs::symlink_metadata(&target).is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
        "目标已存在，不覆盖"
    );
    Ok(target)
}
fn preview_name(name: &str) -> bool {
    let leaf = name
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        leaf.as_str(),
        "manifest.json"
            | "levelname.txt"
            | "world_icon.jpeg"
            | "world_icon.png"
            | "pack_icon.png"
            | "world_resource_packs.json"
            | "world_behavior_packs.json"
    ) || leaf.ends_with(".lang")
}
#[derive(Default)]
struct Limits {
    total: u64,
    preview: u64,
    count: usize,
}
impl Limits {
    fn add(&mut self, name: &str, bytes: u64) -> Result<()> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| anyhow!("文件数超限"))?;
        self.total = self
            .total
            .checked_add(bytes)
            .ok_or_else(|| anyhow!("总大小超限"))?;
        ensure!(
            self.count <= MAX_FILES && self.total <= MAX_BYTES,
            "归档超出 100000 项或 16 GiB 内容限制"
        );
        if preview_name(name) {
            self.preview = self
                .preview
                .checked_add(bytes)
                .ok_or_else(|| anyhow!("预览数据超限"))?;
            ensure!(
                self.preview <= MAX_PREVIEW && bytes <= MAX_PREVIEW_FILE,
                "预览数据超出限制"
            );
        }
        Ok(())
    }
}
#[derive(Default)]
struct Paths {
    names: BTreeMap<String, String>,
    files: BTreeSet<String>,
}
impl Paths {
    fn add(&mut self, name: &str, is_file: bool) -> Result<()> {
        asset_path(name)?;
        let mut prefix = String::new();
        for part in name.split('/') {
            if !prefix.is_empty() {
                prefix.push('/')
            }
            prefix.push_str(part);
            let lower = prefix.to_lowercase();
            if let Some(previous) = self.names.get(&lower) {
                ensure!(previous == &prefix, "归档存在大小写冲突路径");
            } else {
                self.names.insert(lower, prefix.clone());
            }
        }
        if is_file {
            ensure!(self.files.insert(name.to_lowercase()), "归档存在重复文件");
        }
        Ok(())
    }
    fn finish(&self) -> Result<()> {
        for file in &self.files {
            let prefix = format!("{file}/");
            ensure!(
                !self
                    .names
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(key, _)| key.starts_with(&prefix)),
                "归档文件与目录冲突"
            );
        }
        Ok(())
    }
}
fn inventory(root: &Path, kind: Kind) -> Result<Inventory> {
    let mut paths = Paths::default();
    let mut limits = Limits::default();
    let mut files = Inventory::new();
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .min_depth(1)
    {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        ensure!(
            !archive::link(&meta) && (meta.is_dir() || meta.is_file()),
            "拒绝链接或非常规资产文件"
        );
        let relative = entry
            .path()
            .strip_prefix(root)?
            .to_str()
            .ok_or_else(|| anyhow!("资产路径不是 Unicode"))?
            .replace(std::path::MAIN_SEPARATOR, "/");
        paths.add(&relative, meta.is_file())?;
        limits.add(&relative, if meta.is_dir() { 0 } else { meta.len() })?;
        if meta.is_dir() || kind.is_world() && relative == "db/LOCK" {
            continue;
        }
        files.insert(relative, (meta.len(), meta.modified()?));
    }
    paths.finish()?;
    ensure!(!files.is_empty(), "资产为空");
    Ok(files)
}
fn world_lock(root: &Path) -> Result<File> {
    let lock = safe_file(&root.join("db/LOCK"))?;
    lock.try_lock_shared()
        .map_err(|_| anyhow!("世界数据库正在占用"))?;
    Ok(lock)
}
fn validate_world(root: &Path) -> Result<()> {
    archive::validate_level(safe_file(&root.join("level.dat"))?)
        .map_err(|e| anyhow!("无效的 level.dat：{e:?}"))?;
    let manifest = archive::manifest_path(safe_file(&root.join("db/CURRENT"))?)
        .map_err(|e| anyhow!("无效的 CURRENT：{e:?}"))?;
    ensure!(
        safe_file(&root.join(manifest))?.metadata()?.len() > 0,
        "世界数据库 manifest 为空"
    );
    let world = bedrock_world::World::open(
        root,
        bedrock_world::OpenOptions {
            read_only: true,
            format: bedrock_world::WorldFormatHint::LevelDb,
        },
    )?;
    drop(world);
    Ok(())
}
fn kind_from_preview(path: &Path, wanted: Kind) -> Result<Kind> {
    if wanted.is_world() {
        return Ok(Kind::World);
    }
    let preview = import::inspect_archive(path, None)?;
    ensure!(
        preview.valid,
        "无效资源包：{}",
        preview.invalid_reason.as_deref().unwrap_or("unknown")
    );
    ensure!(
        preview.sub_packs.as_ref().is_none_or(Vec::is_empty),
        "仅支持单一独立资源包，不展开合集"
    );
    let actual = match preview.kind.as_str() {
        "Import.resourcePacks" => Kind::ResourcePack,
        "Import.behaviorPacks" => Kind::BehaviorPack,
        "Import.skinPacks" => Kind::SkinPack,
        _ => bail!("不支持的资源包类型"),
    };
    ensure!(wanted.matches(actual), "归档类型不匹配：{}", actual.label());
    Ok(actual)
}
fn checksum(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}
#[derive(Clone)]
struct Entry {
    index: usize,
    name: String,
    bytes: u64,
}
struct Plan {
    files: Vec<Entry>,
    bytes: u64,
}
fn plan<R: Read + Seek>(zip: &mut ZipArchive<R>, kind: Kind) -> Result<Plan> {
    ensure!(zip.len() <= MAX_FILES, "归档条目过多");
    let mut limits = Limits::default();
    let mut paths = Paths::default();
    let mut unique = BTreeSet::new();
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        let raw = std::str::from_utf8(f.name_raw()).context("ZIP 条目名称无效")?;
        let directory = f.is_dir();
        let name = if directory {
            raw.strip_suffix('/')
                .ok_or_else(|| anyhow!("ZIP 目录名无效"))?
        } else {
            raw
        };
        ensure!(f.name()? == raw, "ZIP 名称不是规范 UTF-8");
        let mode = f.unix_mode().map_or(0, |v| v & 0o170000);
        ensure!(
            (directory && matches!(mode, 0 | 0o040000))
                || (!directory && f.is_file() && matches!(mode, 0 | 0o100000)),
            "ZIP 含链接或非常规文件"
        );
        limits.add(name, f.size())?;
        paths.add(name, !directory)?;
        ensure!(unique.insert(name.to_lowercase()), "ZIP 重复名称");
        if directory {
            ensure!(f.size() == 0 && f.crc32() == 0, "ZIP 目录含数据或 CRC 无效");
            continue;
        }
        if kind.is_world() && name == "db/LOCK" {
            ensure!(f.size() == 0 && f.crc32() == 0, "不接受非空或损坏数据库锁");
            continue;
        }
        entries.push(Entry {
            index: i,
            name: name.to_owned(),
            bytes: f.size(),
        });
    }
    paths.finish()?;
    if kind.is_world() {
        ensure!(
            entries
                .iter()
                .any(|e| e.name == "level.dat" && (9..=MAX_PREVIEW_FILE).contains(&e.bytes))
                && entries
                    .iter()
                    .any(|e| e.name == "db/CURRENT" && e.bytes <= 128),
            "归档缺少世界根目录的 level.dat 或 db/CURRENT"
        );
        ensure!(
            entries
                .iter()
                .any(|e| e.name.starts_with("db/MANIFEST-") && e.bytes > 0),
            "归档缺少世界数据库 manifest"
        );
    } else {
        ensure!(
            entries
                .iter()
                .any(|e| e.name == "manifest.json" && e.bytes > 0 && e.bytes <= MAX_PREVIEW_FILE),
            "归档缺少根目录 manifest.json"
        );
        for e in &entries {
            ensure!(
                e.name != "level.dat" && !e.name.starts_with("db/"),
                "资源包不得包含世界数据库"
            );
            ensure!(
                !e.name.ends_with(".mcpack")
                    && !e.name.ends_with(".mcworld")
                    && !e.name.ends_with(".mcaddon"),
                "不支持嵌套资源归档"
            );
        }
    }
    let bytes = entries.iter().map(|e| e.bytes).sum();
    Ok(Plan {
        files: entries,
        bytes,
    })
}
fn extract<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    plan: &Plan,
    root: Option<&Path>,
) -> Result<()> {
    for entry in &plan.files {
        let mut f = zip
            .by_index(entry.index)?
            .take(entry.bytes.saturating_add(1));
        let copied = if let Some(root) = root {
            let path = root.join(&entry.name);
            fs::create_dir_all(path.parent().ok_or_else(|| anyhow!("归档路径缺少父目录"))?)?;
            let mut out = File::create_new(&path)?;
            let n = io::copy(&mut f, &mut out)?;
            out.sync_all()?;
            n
        } else {
            io::copy(&mut f, &mut io::sink())?
        };
        ensure!(copied == entry.bytes, "归档数据长度或 CRC 不匹配");
    }
    Ok(())
}
fn file_extent(path: &Path, kind: Kind) -> Result<()> {
    let suffix = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    ensure!(
        suffix == "zip"
            || if kind.is_world() {
                suffix == "mcworld"
            } else {
                suffix == "mcpack"
            },
        "目标归档应使用 {} 或 .zip",
        if kind.is_world() {
            ".mcworld"
        } else {
            ".mcpack"
        }
    );
    Ok(())
}
/// Export one selected world or pack. The source is never mutated.
pub(crate) fn export(source: &Path, destination: &Path, kind: Kind) -> Result<Receipt> {
    idle()?;
    let source = dir(source)?;
    let destination = output(destination)?;
    ensure!(!destination.starts_with(&source), "输出不能位于来源资产内");
    file_extent(&destination, kind)?;
    let _held = if kind.is_world() {
        Some(world_lock(&source)?)
    } else {
        None
    };
    let before = inventory(&source, kind)?;
    if kind.is_world() {
        validate_world(&source)?
    } else {
        ensure!(before.contains_key("manifest.json"), "来源不是单独资源包")
    };
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow!("目标父目录不存在"))?;
    let mut staged = Builder::new()
        .prefix(".bmcbl-backup-")
        .suffix(if kind.is_world() {
            ".mcworld"
        } else {
            ".mcpack"
        })
        .tempfile_in(parent)?;
    {
        let mut zip = ZipWriter::new(staged.as_file_mut());
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1))
            .unix_permissions(0o600);
        for (name, (size, _)) in &before {
            let path = source.join(name);
            ensure!(
                fs::canonicalize(&path)?.starts_with(&source),
                "来源文件越出资产目录"
            );
            let file = safe_file(&path)?;
            zip.start_file(name, options.large_file(*size >= u64::from(u32::MAX)))?;
            ensure!(
                io::copy(&mut file.take(size.saturating_add(1)), &mut zip)? == *size,
                "来源文件在备份期间变化"
            );
        }
        zip.finish()?.sync_all()?;
    }
    idle()?;
    ensure!(
        before == inventory(&source, kind)?,
        "来源文件在备份期间变化，取消发布"
    );
    let bytes = staged.as_file().metadata()?.len();
    ensure!(bytes <= MAX_ARCHIVE, "归档大小超限");
    let checked = {
        let mut zip = ZipArchive::new(staged.reopen()?)?;
        let plan = plan(&mut zip, kind)?;
        extract(&mut zip, &plan, None)?;
        plan
    };
    let actual = kind_from_preview(staged.path(), kind)?;
    let sha256 = checksum(staged.as_file_mut())?;
    staged
        .persist_noclobber(&destination)
        .map_err(|e| e.error)?;
    Ok(Receipt {
        kind: actual,
        path: destination,
        files: checked.files.len(),
        content_bytes: checked.bytes,
        archive_bytes: bytes,
        sha256,
    })
}
/// Import a validated archive into a new directory. No merge/replacement path exists.
pub(crate) fn restore(
    input: &Path,
    destination: &Path,
    wanted: Kind,
    check_collection: bool,
) -> Result<Receipt> {
    idle()?;
    let input = std::path::absolute(input)?;
    dir(input.parent().ok_or_else(|| anyhow!("归档路径无父目录"))?)?;
    let mut file = safe_file(&input)?;
    let archive_bytes = file.metadata()?.len();
    ensure!(archive_bytes <= MAX_ARCHIVE, "归档大小超限");
    file_extent(&input, wanted)?;
    let destination = output(destination)?;
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow!("目标父目录不存在"))?;
    let staged = TempDir::new_in(parent)?;
    let sha256 = checksum(&mut file)?;
    file.rewind()?;
    let mut zip = ZipArchive::new(file.try_clone()?)?;
    let entries = plan(&mut zip, wanted)?;
    extract(&mut zip, &entries, Some(staged.path()))?;
    drop(zip);
    let actual = kind_from_preview(&input, wanted)?;
    if actual.is_world() {
        validate_world(staged.path())?;
        File::create_new(staged.path().join("db/LOCK"))?.sync_all()?;
    } else {
        // Prevent restoring two copies of a pack with the same UUID into the
        // same destination collection. No account or profile reads.
        if check_collection {
            check_pack_conflict(staged.path(), parent)?;
        }
    }
    ensure!(checksum(&mut file)? == sha256, "输入归档在校验期间发生改变");
    idle()?;
    repository::move_directory(staged.path(), &destination)
        .map_err(|e| anyhow!("无法原子发布新资产目录，可能已存在：{e:?}"))?;
    Ok(Receipt {
        kind: actual,
        path: destination,
        files: entries.files.len(),
        content_bytes: entries.bytes,
        archive_bytes,
        sha256,
    })
}
fn check_pack_conflict(staged: &Path, parent: &Path) -> Result<()> {
    let manifest =
        super::skin_packs::read_manifest(staged)?.ok_or_else(|| anyhow!("资源包缺少 manifest"))?;
    let id = manifest
        .pointer("/header/uuid")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow!("资源包缺少 UUID"))?;
    let uuid = uuid::Uuid::parse_str(id)?;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let path = entry.path();
        if path == staged
            || !entry.file_type()?.is_dir()
            || archive::link(&fs::symlink_metadata(&path)?)
        {
            continue;
        }
        let manifest_path = path.join("manifest.json");
        let Ok(meta) = fs::symlink_metadata(&manifest_path) else {
            continue;
        };
        if !meta.is_file() || archive::link(&meta) || meta.len() > MAX_PREVIEW_FILE {
            continue;
        }
        if let Ok(Some(value)) = super::skin_packs::read_manifest(&path)
            && value
                .pointer("/header/uuid")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                == Some(uuid)
        {
            bail!("目标集合已存在相同 UUID 的资源包，不会创建重复包");
        }
    }
    Ok(())
}
