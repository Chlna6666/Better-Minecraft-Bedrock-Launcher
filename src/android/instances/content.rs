//! Imports user-selected Bedrock content into one app-private Android instance.
//! This only manages files owned by the launcher. It does not write into another
//! app's sandbox or activate content inside an independently installed game.
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use uuid::Uuid;
use zip::ZipArchive;

use super::{Abi, Instance, ensure_plain_directory, native_mods};

const MIB: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 512 * MIB;
const MAX_TOTAL: u64 = 2048 * MIB;
const MAX_ENTRY: u64 = 256 * MIB;
const MAX_MANIFEST: u64 = MIB;
const MAX_ENTRIES: usize = 32_768;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportKind {
    Pack,
    World,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentKind {
    ResourcePack,
    BehaviorPack,
    World,
    NativeMod,
}

impl ContentKind {
    fn directory(self, instance: &Instance) -> PathBuf {
        match self {
            Self::World => instance.worlds(),
            Self::NativeMod => instance.mods(),
            Self::ResourcePack => instance.resource_packs(),
            Self::BehaviorPack => instance.behavior_packs(),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::World => "mcworld",
            Self::NativeMod => "so",
            Self::ResourcePack | Self::BehaviorPack => "mcpack",
        }
    }
}

#[derive(Debug)]
pub struct Entry {
    pub id: Uuid,
    pub kind: ContentKind,
    pub name: String,
    pub abi: Option<Abi>,
}

/// Reads only direct, fully published entries in this instance.
pub fn list(instance: &Instance, language: &str) -> Result<Vec<Entry>> {
    ensure_plain_directory(&instance.root)?;
    let mut rows = Vec::new();
    for kind in [
        ContentKind::World,
        ContentKind::ResourcePack,
        ContentKind::BehaviorPack,
        ContentKind::NativeMod,
    ] {
        let parent = kind.directory(instance);
        ensure_plain_directory(&parent)?;
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Ok(id) = Uuid::parse_str(name) else {
                continue;
            };
            if name == id.to_string()
                && let Ok(row) = describe(instance, kind, id, language)
            {
                rows.push(row);
            }
        }
    }
    rows.sort_unstable_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(rows)
}

pub(crate) fn describe(instance: &Instance, kind: ContentKind, id: Uuid, language: &str) -> Result<Entry> {
    if kind == ContentKind::NativeMod {
        let library = native_mods::read(instance, id)?;
        return Ok(Entry { id, kind, name: library.name, abi: Some(library.abi) });
    }
    let parent = kind.directory(instance);
    ensure_plain_directory(&parent)?;
    let root = parent.join(id.to_string());
    ensure_plain_directory(&root)?;
    let name = match kind {
        ContentKind::World => {
            let (document, _) = check_world(&root)?;
            world_name(&document)
                .map(str::to_owned)
                .or_else(|| read_bounded(&root.join("levelname.txt"), 4 * 1024)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .map(|name| name.trim_start_matches('\u{feff}').trim().to_owned()))
        }
        ContentKind::NativeMod => unreachable!(),
        _ => {
            let (actual, uuid, name) = read_pack(&root)?;
            ensure!(
                actual == kind && uuid == id,
                "pack metadata does not match its directory"
            );
            Some(pack_name(&root, name, language))
        }
    };
    let name = name.map(|text| {
        text.chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect::<String>()
    });
    let name = name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_string());
    Ok(Entry { id, kind, name, abi: None })
}

/// Writes into private staging before the Android save picker opens.
pub fn export(instance: &Instance, kind: ContentKind, id: Uuid, mut file: File) -> Result<()> {
    if kind == ContentKind::NativeMod {
        native_mods::export(instance, id, &mut file)?;
        file.sync_all()?;
        return Ok(());
    }
    ensure_plain_directory(&instance.root)?;
    describe(instance, kind, id, "en-US")?;
    let root = kind.directory(instance).join(id.to_string());
    let mut archive = zip::ZipWriter::new(file);
    let mut stack = vec![(root, String::new())];
    let mut total = 0;
    let mut count = 0;
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    while let Some((folder, prefix)) = stack.pop() {
        ensure_plain_directory(&folder)?;
        for child in fs::read_dir(folder)? {
            let child = child?;
            count += 1;
            ensure!(count <= MAX_ENTRIES, "archive entry limit exceeded");
            let name = child.file_name();
            let name = name.to_str().context("invalid content file name")?;
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = fs::symlink_metadata(child.path())?;
            ensure!(!super::is_link(&metadata), "cannot export links");
            validate_path(&path, metadata.is_dir())?;
            if metadata.is_dir() {
                archive.add_directory(format!("{path}/"), options)?;
                stack.push((child.path(), path));
            } else if metadata.is_file() {
                let bytes = metadata.len();
                ensure!(
                    bytes <= MAX_ENTRY && bytes <= MAX_TOTAL - total,
                    "content export size limit exceeded"
                );
                archive.start_file(path, options)?;
                let written =
                    io::copy(&mut File::open(child.path())?.take(bytes + 1), &mut archive)?;
                ensure!(written == bytes, "content file changed during export");
                total += written;
            } else {
                bail!("cannot export a special file");
            }
        }
    }
    let file = archive.finish()?;
    ensure!(
        file.metadata()?.len() <= MAX_ARCHIVE,
        "export archive exceeds the import limit"
    );
    file.sync_all()?;
    Ok(())
}

#[derive(Debug)]
pub struct ImportedContent {
    pub id: Uuid,
    pub kind: ContentKind,
    pub directory: PathBuf,
}

pub fn import_native_mod(instance: &Instance, name: &str, reader: impl Read + Seek) -> Result<ImportedContent> {
    let (id, directory) = native_mods::import(instance, name, reader)?;
    Ok(ImportedContent { id, kind: ContentKind::NativeMod, directory })
}

/// An already selected SAF stream, materialized as a seekable reader by the
/// caller. Pass the format chosen by the user; archive contents are validated
/// independently. Call off the UI thread.
pub fn import(
    instance: &Instance,
    kind: ImportKind,
    mut reader: impl Read + Seek,
) -> Result<ImportedContent> {
    ensure!(
        reader.seek(io::SeekFrom::End(0))? <= MAX_ARCHIVE,
        "selected archive exceeds size limit"
    );
    reader.rewind()?;
    ensure_plain_directory(&instance.root)?;
    // Same filesystem as all final destinations; only published paths are visible
    // under worlds/resource_packs/behavior_packs.
    let staging = tempfile::Builder::new()
        .prefix(".content-")
        .tempdir_in(&instance.root)?;
    extract(reader, staging.path())?;
    let (kind, id, destination, source) = match kind {
        ImportKind::Pack => {
            let (kind, id, _) = read_pack(staging.path())?;
            let root = match kind {
                ContentKind::ResourcePack => instance.resource_packs(),
                ContentKind::BehaviorPack => instance.behavior_packs(),
                ContentKind::World | ContentKind::NativeMod => unreachable!(),
            };
            (kind, id, root, staging.path().to_owned())
        }
        ImportKind::World => {
            let source = find_world_root(staging.path())?;
            check_world(&source)?;
            (
                ContentKind::World,
                Uuid::new_v4(),
                instance.worlds(),
                source,
            )
        }
    };
    ensure_plain_directory(&destination)?;
    let directory = destination.join(id.to_string());
    match fs::symlink_metadata(&directory) {
        Ok(_) => bail!("content already exists in this instance"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // A concurrently published content directory is non-empty on Unix, so a
    // racing importer cannot replace it. Windows also rejects an existing target.
    fs::rename(&source, &directory).context("publish imported content")?;
    if source == staging.path() {
        let _ = staging.keep();
    }
    Ok(ImportedContent {
        id,
        kind,
        directory,
    })
}

fn extract(reader: impl Read + Seek, staging: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(reader).context("open Bedrock content ZIP")?;
    ensure!(
        !archive.is_empty() && archive.len() <= MAX_ENTRIES,
        "invalid archive entry count"
    );
    let mut total = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        ensure!(
            !entry.encrypted(),
            "encrypted content archives are not supported"
        );
        let mode = entry.unix_mode().unwrap_or_default() & 0o170000;
        let entry_is_dir = entry.is_dir();
        ensure!(
            match mode {
                0 => true,
                0o040000 => entry_is_dir,
                0o100000 => !entry_is_dir,
                _ => false,
            },
            "archive contains a link or unsupported entry type"
        );
        let path = staging.join(validate_path(entry.name()?.as_ref(), entry_is_dir)?);
        if entry_is_dir {
            ensure!(entry.size() == 0, "zip directory contains data");
            fs::create_dir_all(path)?;
            continue;
        }
        let remaining = MAX_TOTAL - total;
        let allowed = remaining.min(MAX_ENTRY);
        let stated = entry.size();
        ensure!(stated <= allowed, "archive expanded size limit exceeded");
        fs::create_dir_all(path.parent().expect("file is below staging"))?;
        let mut file = File::options().create_new(true).write(true).open(&path)?;
        let actual = io::copy(&mut (&mut entry).take(stated + 1), &mut file)?;
        ensure!(
            actual == stated,
            "archive entry size does not match its directory"
        );
        total += actual;
    }
    Ok(())
}

fn validate_path(name: &str, directory: bool) -> Result<PathBuf> {
    let name = if directory {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    ensure!(
        !name.is_empty() && name.len() <= 1024,
        "invalid archive path length"
    );
    let mut path = PathBuf::new();
    for (depth, part) in name.split('/').enumerate() {
        ensure!(
            depth < 32
                && !part.is_empty()
                && part.len() <= 255
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c.is_control()
                    || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')),
            "unsafe archive entry path"
        );
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !["COM", "LPT"]
                .iter()
                .any(|prefix| base.strip_prefix(prefix).is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })),
            "reserved archive entry name"
        );
        let extension = part
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        ensure!(
            !matches!(
                extension.as_deref(),
                Some("dll" | "so" | "dylib" | "exe" | "apk" | "dex")
            ),
            "native executables are not supported as Bedrock content"
        );
        path.push(part);
    }
    Ok(path)
}

#[derive(Deserialize)]
struct PackManifest {
    header: PackHeader,
    modules: Vec<PackModule>,
}

#[derive(Deserialize)]
struct PackHeader {
    uuid: String,
    name: String,
}

#[derive(Deserialize)]
struct PackModule {
    #[serde(rename = "type")]
    kind: String,
}

fn read_pack(root: &Path) -> Result<(ContentKind, Uuid, String)> {
    let bytes = read_bounded(&root.join("manifest.json"), MAX_MANIFEST)
        .context("a .mcpack must contain a root manifest.json")?;
    let manifest: PackManifest = serde_json::from_slice(&bytes)?;
    let id = Uuid::parse_str(&manifest.header.uuid).context("invalid Bedrock pack UUID")?;
    ensure!(
        !id.is_nil() && !manifest.header.name.trim().is_empty(),
        "invalid Bedrock pack header"
    );
    let mut current = None;
    for module in manifest.modules {
        let kind = match module.kind.as_str() {
            "resources" => ContentKind::ResourcePack,
            "data" | "script" => ContentKind::BehaviorPack,
            // Unknown module types must not be silently registered under the
            // wrong category. Bundle formats need their own import transaction.
            _ => bail!("unsupported Bedrock pack module type: {}", module.kind),
        };
        ensure!(
            current.is_none_or(|previous| previous == kind),
            "mixed pack types are unsupported"
        );
        current = Some(kind);
    }
    Ok((
        current.context("pack has no modules")?,
        id,
        manifest.header.name,
    ))
}

fn pack_name(root: &Path, name: String, language: &str) -> String {
    if !name.contains('.')
        || name.len() > 200
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return name;
    }
    let texts = root.join("texts");
    if ensure_plain_directory(&texts).is_err() {
        return name;
    }
    let locale = language.replace('-', "_");
    let valid = !locale.is_empty() && locale.len() <= 16
        && locale.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    for locale in [valid.then_some(locale.as_str()), (locale != "en_US").then_some("en_US")]
        .into_iter().flatten()
    {
        let Ok(bytes) = read_bounded(&texts.join(format!("{locale}.lang")), MAX_MANIFEST) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for line in text.trim_start_matches('\u{feff}').lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            if key.trim() == name {
                let value = value.split_once("##").map_or(value, |(name, _)| name).trim();
                if !value.is_empty() {
                    return value.to_owned();
                }
            }
        }
    }
    name
}

/// Find one exported world, either at the archive root or in a top-level
/// folder from a file-manager backup. Never infer one out of a multi-world ZIP.
fn find_world_root(staging: &Path) -> Result<PathBuf> {
    let mut root = None;
    if staging.join("level.dat").try_exists()? {
        root = Some(staging.to_owned());
    }
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || entry.file_name() == "__MACOSX" {
            continue;
        }
        let path = entry.path();
        if path.join("level.dat").try_exists()? {
            ensure!(root.is_none(), "archive contains multiple Bedrock worlds");
            root = Some(path);
        }
    }
    root.context("archive does not contain Bedrock level.dat at its root or in one folder")
}

pub(crate) fn world_directory(instance: &Instance, id: Uuid) -> Result<PathBuf> {
    ensure_plain_directory(&instance.root)?;
    let parent = instance.worlds();
    ensure_plain_directory(&parent)?;
    let root = parent.join(id.to_string());
    ensure_plain_directory(&root)?;
    Ok(root)
}

pub(crate) fn read_world_metadata(
    instance: &Instance,
    id: Uuid,
) -> Result<(bedrock_world::LevelDatDocument, PathBuf)> {
    let root = world_directory(instance, id)?;
    let (document, _) = check_world(&root)?;
    Ok((document, root))
}

fn world_name(document: &bedrock_world::LevelDatDocument) -> Option<&str> {
    let bedrock_world::nbt::NbtTag::Compound(root) = &document.root else {
        return None;
    };
    match root.get("LevelName") {
        Some(bedrock_world::nbt::NbtTag::String(name)) if !name.trim().is_empty() => Some(name),
        _ => None,
    }
}

pub(crate) fn save_world_metadata(
    instance: &Instance,
    id: Uuid,
    document: &bedrock_world::LevelDatDocument,
) -> Result<()> {
    let root = world_directory(instance, id)?;
    let (current, original) = check_world(&root)?;
    if current.version() == document.version() && current.root == document.root {
        return Ok(());
    }
    let encoded = bedrock_world::level::encode(document)?;
    ensure!(encoded.len() as u64 <= MAX_MANIFEST, "level.dat metadata exceeds size limit");
    let next_name = world_name(document);
    let pending_name = if next_name != world_name(&current) {
        let name = next_name.context("world name cannot be empty")?;
        ensure!(name.len() <= 4096 && !name.chars().any(char::is_control), "invalid world name");
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        file.write_all(name.as_bytes())?;
        file.as_file().sync_all()?;
        Some(file)
    } else {
        None
    };
    // Keep the previous exact bytes outside the exported world directory.
    let mut backup = tempfile::NamedTempFile::new_in(instance.worlds())?;
    backup.write_all(&original)?;
    backup.as_file().sync_all()?;
    backup.persist(instance.worlds().join(format!(".{id}.level.dat.bak")))?;
    let level_path = root.join("level.dat");
    let mut pending_level = tempfile::NamedTempFile::new_in(&root)?;
    pending_level.write_all(&encoded)?;
    pending_level.as_file().sync_all()?;
    pending_level.persist(&level_path)?;
    if let Some(file) = pending_name
        && let Err(error) = file.persist(root.join("levelname.txt"))
    {
        let mut restore = tempfile::NamedTempFile::new_in(&root)?;
        restore.write_all(&original)?;
        restore.as_file().sync_all()?;
        restore.persist(level_path).context("restore previous level.dat")?;
        return Err(error).context("update levelname.txt");
    }
    Ok(())
}

fn check_world(root: &Path) -> Result<(bedrock_world::LevelDatDocument, Vec<u8>)> {
    let level =
        read_bounded(&root.join("level.dat"), MAX_MANIFEST).context("read Bedrock level.dat")?;
    // Match the desktop world parser: metadata length disagreements are
    // non-fatal only when the actual bounded little-endian NBT parses.
    let document = bedrock_world::level::parse(&level).context("parse Bedrock level.dat")?;
    let db = root.join("db");
    ensure_plain_directory(&db).context("missing or invalid Bedrock LevelDB directory")?;
    let current =
        read_bounded(&db.join("CURRENT"), 128).context("read Bedrock LevelDB db/CURRENT")?;
    let manifest = std::str::from_utf8(&current)?.trim();
    let suffix = manifest
        .strip_prefix("MANIFEST-")
        .context("invalid Bedrock LevelDB CURRENT")?;
    ensure!(
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid Bedrock LevelDB manifest name"
    );
    let metadata =
        fs::symlink_metadata(db.join(manifest)).context("missing Bedrock LevelDB manifest")?;
    ensure!(
        metadata.is_file() && !super::is_link(&metadata),
        "invalid Bedrock LevelDB manifest"
    );
    Ok((document, level))
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !super::is_link(&metadata),
        "content metadata is not a regular file"
    );
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "content metadata exceeds size limit"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests;
