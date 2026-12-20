//! Read-only view of the official Xbox Connected Storage (WGS) cache.
//!
//! The game keeps synchronized Xbox cloud saves in the per-package WGS store.
//! This module parses that local cache for launcher management; it never
//! modifies the WGS store or the game's Xbox synchronization state.

use super::cloud_saves::Failure;
use base64::Engine as _;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Failure>;

pub(crate) const PACKAGE_FAMILY: &str = "Microsoft.MinecraftUWP_8wekyb3d8bbwe";

const INDEX_VERSION: u32 = 14;
const CONTAINER_VERSION: u32 = 4;
const MAX_INDEX: u64 = 16 * 1024 * 1024;
const MAX_CONTAINER_FILE: u64 = 4 * 1024 * 1024;
const MAX_BLOB: u64 = 512 * 1024 * 1024;
const MAX_TOTAL: u64 = 16 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 200_000;
const MAX_CONTAINERS: usize = 1024;
const MAX_BLOBS: usize = 4096;
const MAX_NAME: usize = 1024;
const BLOB_HEADER: usize = 13;
const BLOB_ENTRY: usize = 160;

#[derive(Clone, Debug)]
struct XboxFile {
    name: String,
    path: PathBuf,
    size: u64,
}

/// One synced world available in an Xbox Connected Storage cache.
#[derive(Clone, Debug)]
pub(crate) struct XboxWorld {
    pub world_id: String,
    pub title: String,
    pub modified: SystemTime,
    pub size: u64,
    pub blobs: usize,
    files: Vec<XboxFile>,
}

impl XboxWorld {
    pub(crate) fn date(&self) -> String {
        chrono::DateTime::<chrono::Local>::from(self.modified)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    /// Write the world as a portable `.mcworld` archive. The archive is
    /// verified against the cached blob headers before publication.
    pub(crate) fn export_mcworld(&self, destination: &Path) -> Result<()> {
        match fs::symlink_metadata(destination) {
            Ok(_) => return Err(Failure::AlreadyExists),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let parent = destination.parent().ok_or(Failure::UnsafePath)?;
        let parent_meta = fs::metadata(parent)?;
        if !parent_meta.is_dir() {
            return Err(Failure::UnsafePath);
        }
        let mut archive = NamedTempFile::new_in(parent)?;
        {
            let mut writer = zip::ZipWriter::new(archive.as_file_mut());
            let options = zip::write::SimpleFileOptions::default();
            for file in &self.files {
                let payload = read_blob_payload(&file.path, &file.name, file.size)?;
                writer
                    .start_file(file.name.as_str(), options)
                    .map_err(|_| Failure::InvalidArchive)?;
                writer.write_all(&payload)?;
            }
            writer.finish().map_err(|_| Failure::InvalidArchive)?;
        }
        archive.as_file().sync_all()?;
        archive
            .persist_noclobber(destination)
            .map_err(|error| Failure::from(error.error))?;
        Ok(())
    }

    /// Materialize the world into an existing empty directory. This is used to
    /// stage a snapshot upload; it never writes into a game world directory.
    pub(crate) fn extract_to(&self, directory: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(directory)?;
        if !meta.is_dir() {
            return Err(Failure::UnsafePath);
        }
        if fs::read_dir(directory)?.next().is_some() {
            return Err(Failure::AlreadyExists);
        }
        for file in &self.files {
            if !safe_inner_path(&file.name) {
                return Err(Failure::UnsafePath);
            }
            let relative = file.name.replace('/', std::path::MAIN_SEPARATOR_STR);
            let target = directory.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let payload = read_blob_payload(&file.path, &file.name, file.size)?;
            let mut output = File::create(&target)?;
            output.write_all(&payload)?;
            output.sync_all()?;
        }
        Ok(())
    }
}

fn export_filename(world: &XboxWorld) -> String {
    let title: String = world
        .title
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .take(32)
        .collect();
    let title = if title.trim().is_empty() {
        "World".to_string()
    } else {
        title.trim().to_string()
    };
    let world_id: String = world
        .world_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(24)
        .collect();
    format!("{title}-{world_id}-{}.mcworld", Uuid::new_v4().simple())
}

/// Export a world to a user-selected existing directory.
pub(crate) fn export_to_directory(world: &XboxWorld, directory: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(directory)?;
    if !meta.is_dir() {
        return Err(Failure::UnsafePath);
    }
    let path = directory.join(export_filename(world));
    world.export_mcworld(&path)?;
    Ok(path)
}

/// Export a world to a launcher-owned staging path suitable for the standard
/// import preview. The directory is separate from game world directories.
pub(crate) fn staged_export(world: &XboxWorld) -> Result<PathBuf> {
    let dir = crate::utils::file_ops::bmcbl_subdir("cloud-saves").join("xbox-export");
    fs::create_dir_all(&dir)?;
    let path = dir.join(export_filename(world));
    world.export_mcworld(&path)?;
    Ok(path)
}

/// Enumerate all synced worlds from Minecraft Xbox (WGS) stores on this device.
pub(crate) fn list_worlds() -> Result<Vec<XboxWorld>> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let Some(local) = local else {
        return Ok(Vec::new());
    };
    let packages = local.join("Packages");
    if !packages.is_dir() {
        return Ok(Vec::new());
    }
    let mut worlds = Vec::new();
    let mut found_store = false;
    let mut last_error = None;
    let entries = match fs::read_dir(&packages) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries.flatten() {
        let package = entry.file_name();
        let package = package.to_string_lossy();
        if !package.starts_with("Microsoft.Minecraft") {
            continue;
        }
        let wgs = entry.path().join("SystemAppData").join("wgs");
        let stores = match fs::read_dir(&wgs) {
            Ok(stores) => stores,
            Err(_) => continue,
        };
        for store in stores.flatten() {
            let store_dir = store.path();
            if !store_dir.join("containers.index").is_file() {
                continue;
            }
            found_store = true;
            match parse_store(&store_dir) {
                Ok(mut parsed) => worlds.append(&mut parsed),
                Err(error) => last_error = Some(error),
            }
        }
    }
    if worlds.is_empty()
        && found_store
        && let Some(error) = last_error
    {
        return Err(error);
    }
    worlds.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.world_id.cmp(&right.world_id))
    });
    Ok(worlds)
}

fn parse_store(store_dir: &Path) -> Result<Vec<XboxWorld>> {
    let raw = read_bounded(&store_dir.join("containers.index"), MAX_INDEX)?;
    let mut cursor = Cursor::new(&raw);
    if cursor.u32()? != INDEX_VERSION {
        return Err(Failure::Storage);
    }
    let count = cursor.u32()? as usize;
    if count > MAX_CONTAINERS {
        return Err(Failure::Limit);
    }
    let _flags = cursor.u32()?;
    let aumid = cursor.utf16()?;
    if aumid.is_empty() || aumid.len() > 256 {
        return Err(Failure::Storage);
    }
    let _created = cursor.u64()?;
    let _unknown = cursor.u32()?;
    let _store_id = cursor.utf16()?;
    let _a = cursor.u32()?;
    let _b = cursor.u32()?;

    let mut worlds = Vec::new();
    for _ in 0..count {
        let name = cursor.utf16()?;
        let display_name = cursor.utf16()?;
        let _primary_id = cursor.utf16()?;
        let number = cursor.u8()?;
        let version = cursor.u32()?;
        let raw_guid = cursor.bytes(16)?;
        let modified = cursor.u64()?;
        let _zero = cursor.u64()?;
        let _size = cursor.u64()?;
        if version != 1 {
            continue;
        }
        let Some(suffix) = name.strip_prefix("WORLD") else {
            continue;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(suffix) else {
            continue;
        };
        let Ok(world_id) = String::from_utf8(decoded) else {
            continue;
        };
        if !safe_world_id(&world_id) {
            continue;
        }
        let folder = Uuid::from_bytes_le(raw_guid.try_into().map_err(|_| Failure::Storage)?)
            .simple()
            .to_string()
            .to_uppercase();
        let container_dir = store_dir.join(folder);
        match load_world(
            &container_dir,
            number,
            world_id,
            display_name,
            filetime(modified),
        ) {
            Ok(Some(world)) => worlds.push(world),
            Ok(None) => {}
            Err(_) => {}
        }
    }
    if cursor.remaining() != 0 {
        return Err(Failure::Storage);
    }
    Ok(worlds)
}

fn load_world(
    container_dir: &Path,
    number: u8,
    world_id: String,
    display_name: String,
    modified: SystemTime,
) -> Result<Option<XboxWorld>> {
    let container_path = container_dir.join(format!("container.{number}"));
    let raw = read_bounded(&container_path, MAX_CONTAINER_FILE)?;
    let mut cursor = Cursor::new(&raw);
    if cursor.u32()? != CONTAINER_VERSION {
        return Err(Failure::Storage);
    }
    let count = cursor.u32()? as usize;
    if count > MAX_BLOBS {
        return Err(Failure::Limit);
    }
    let expected = 8usize
        .checked_add(count.checked_mul(BLOB_ENTRY).ok_or(Failure::Limit)?)
        .ok_or(Failure::Limit)?;
    if raw.len() < expected {
        return Err(Failure::Storage);
    }
    let mut files = BTreeMap::new();
    let mut seen_blobs = BTreeMap::new();
    for _ in 0..count {
        let _entry_name = cursor.utf16_fixed(98)?;
        let _reserved = cursor.bytes(30)?;
        let raw_blob = cursor.bytes(16)?;
        let _duplicate = cursor.bytes(16)?;
        let blob_name = Uuid::from_bytes_le(raw_blob.try_into().map_err(|_| Failure::Storage)?)
            .simple()
            .to_string()
            .to_uppercase();
        if seen_blobs.insert(blob_name.clone(), ()).is_some() {
            continue;
        }
        let blob_path = container_dir.join(&blob_name);
        if !blob_path.is_file() {
            return Err(Failure::Storage);
        }
        let (inner_name, payload_size) = blob_info(&blob_path)?;
        if !safe_inner_path(&inner_name) {
            return Err(Failure::UnsafePath);
        }
        if files.len() >= MAX_FILES {
            return Err(Failure::Limit);
        }
        let key = inner_name.to_lowercase();
        if files.insert(key, (inner_name, blob_path, payload_size)).is_some() {
            return Err(Failure::UnsafePath);
        }
    }
    if cursor.remaining() != 0 {
        return Err(Failure::Storage);
    }
    let title = files
        .iter()
        .find_map(|(key, (_, path, size))| {
            (*key == "levelname.txt")
                .then(|| read_blob_payload(path, "levelname.txt", *size).ok())
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        })
        .or_else(|| {
            let trimmed = display_name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .unwrap_or_else(|| world_id.clone());
    let mut total = 0u64;
    let mut list = Vec::with_capacity(files.len());
    for (name, path, size) in files.into_values() {
        total = total.checked_add(size).ok_or(Failure::Limit)?;
        if total > MAX_TOTAL {
            return Err(Failure::Limit);
        }
        list.push(XboxFile { name, path, size });
    }
    let blobs = list.len();
    Ok(Some(XboxWorld {
        world_id,
        title,
        modified,
        size: total,
        blobs,
        files: list,
    }))
}

fn blob_info(path: &Path) -> Result<(String, u64)> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len < BLOB_HEADER as u64 + 1 || len > MAX_BLOB {
        return Err(Failure::Limit);
    }
    let mut head = vec![0u8; len.min(1400) as usize];
    let mut file = file;
    file.read_exact(&mut head)?;
    let (name_len, header_len) = parse_blob_header(&head)?;
    let end = header_len.checked_add(name_len).ok_or(Failure::Limit)?;
    if end > len as usize {
        return Err(Failure::Storage);
    }
    let name = String::from_utf8(head[header_len..end].to_vec()).map_err(|_| Failure::Storage)?;
    Ok((name, len - end as u64))
}

fn read_blob_payload(path: &Path, expected_name: &str, expected_size: u64) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_BLOB {
        return Err(Failure::Limit);
    }
    let mut raw = Vec::with_capacity(len as usize);
    file.read_to_end(&mut raw)?;
    parse_blob_payload(&raw, expected_name, expected_size)
}

pub(crate) fn parse_blob_payload(
    raw: &[u8],
    expected_name: &str,
    expected_size: u64,
) -> Result<Vec<u8>> {
    let (payload, end) = parse_blob_raw_with_end(raw, expected_name)?;
    if raw.len() - end != expected_size as usize {
        return Err(Failure::Integrity);
    }
    Ok(payload)
}

pub(crate) fn parse_blob_raw(raw: &[u8], expected_name: &str) -> Result<Vec<u8>> {
    parse_blob_raw_with_end(raw, expected_name).map(|(payload, _)| payload)
}

pub(crate) fn parse_blob_contents(raw: &[u8]) -> Result<(String, Vec<u8>)> {
    if raw.len() as u64 > MAX_BLOB {
        return Err(Failure::Limit);
    }
    let (name_len, header_len) = parse_blob_header(raw)?;
    let end = header_len.checked_add(name_len).ok_or(Failure::Limit)?;
    if end > raw.len() {
        return Err(Failure::Storage);
    }
    let name = String::from_utf8(raw[header_len..end].to_vec()).map_err(|_| Failure::Storage)?;
    Ok((name, raw[end..].to_vec()))
}

fn parse_blob_raw_with_end(raw: &[u8], expected_name: &str) -> Result<(Vec<u8>, usize)> {
    if raw.len() as u64 > MAX_BLOB {
        return Err(Failure::Limit);
    }
    let (name_len, header_len) = parse_blob_header(raw)?;
    let end = header_len.checked_add(name_len).ok_or(Failure::Limit)?;
    if end > raw.len() {
        return Err(Failure::Storage);
    }
    let name = String::from_utf8(raw[header_len..end].to_vec()).map_err(|_| Failure::Storage)?;
    if name != expected_name {
        return Err(Failure::Integrity);
    }
    Ok((raw[end..].to_vec(), end))
}

fn parse_blob_header(raw: &[u8]) -> Result<(usize, usize)> {
    if raw.len() < BLOB_HEADER + 2 {
        return Err(Failure::Storage);
    }
    let mut pos = BLOB_HEADER;
    let mut length = 0usize;
    let mut shift = 0u32;
    loop {
        let byte = *raw.get(pos).ok_or(Failure::Storage)?;
        pos += 1;
        if shift >= 32 {
            return Err(Failure::Storage);
        }
        length |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    if length == 0 || length > MAX_NAME {
        return Err(Failure::UnsafePath);
    }
    Ok((length, pos))
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > limit {
        return Err(Failure::Limit);
    }
    let mut data = Vec::with_capacity(len as usize);
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(Failure::Limit);
    }
    Ok(data)
}

fn filetime(raw: u64) -> SystemTime {
    if raw == 0 {
        return UNIX_EPOCH;
    }
    let seconds = raw / 10_000_000;
    let nanos = (raw % 10_000_000) * 100;
    let unix_seconds = seconds.saturating_sub(11_644_473_600);
    UNIX_EPOCH
        .checked_add(Duration::new(unix_seconds, nanos as u32))
        .unwrap_or(UNIX_EPOCH)
}

fn safe_world_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value.trim() == value
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

pub(crate) fn safe_inner_path(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME || name.trim() != name {
        return false;
    }
    if name.starts_with('/') || name.starts_with('\\') || name.ends_with('/') {
        return false;
    }
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        let stem = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        if segment.ends_with([' ', '.'])
            || segment.len() > 255
            || segment.contains(['\\', ':', '<', '>', '|', '"', '?', '*'])
            || segment.chars().any(char::is_control)
            || matches!(
                stem.as_str(),
                "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(prefix).is_some_and(|rest| {
                    rest.chars().count() == 1 && rest.chars().all(|c| c.is_ascii_digit())
                })
            })
        {
            return false;
        }
    }
    true
}

struct Cursor<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.offset.checked_add(count).ok_or(Failure::Limit)?;
        if end > self.data.len() {
            return Err(Failure::Storage);
        }
        let slice = &self.data[self.offset..end];
        self.offset = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        let bytes: [u8; 4] = self.bytes(4)?.try_into().map_err(|_| Failure::Storage)?;
        Ok(u32::from_le_bytes(bytes))
    }
    fn u64(&mut self) -> Result<u64> {
        let bytes: [u8; 8] = self.bytes(8)?.try_into().map_err(|_| Failure::Storage)?;
        Ok(u64::from_le_bytes(bytes))
    }
    fn utf16(&mut self) -> Result<String> {
        let count = self.u32()? as usize;
        if count > 4096 {
            return Err(Failure::Limit);
        }
        self.utf16_fixed(count * 2)
    }
    fn utf16_fixed(&mut self, bytes: usize) -> Result<String> {
        if bytes % 2 != 0 || bytes > 8192 {
            return Err(Failure::Storage);
        }
        let raw = self.bytes(bytes)?;
        let mut units = Vec::with_capacity(bytes / 2);
        for pair in raw.chunks_exact(2) {
            let value = u16::from_le_bytes([pair[0], pair[1]]);
            if value == 0 {
                break;
            }
            units.push(value);
        }
        String::from_utf16(&units).map_err(|_| Failure::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(value: &str) -> Vec<u8> {
        let mut out = (value.chars().count() as u32).to_le_bytes().to_vec();
        for unit in value.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn fixed_utf16(value: &str, bytes: usize) -> Vec<u8> {
        let mut out = vec![0u8; bytes];
        for (index, unit) in value.encode_utf16().take(bytes / 2).enumerate() {
            out[index * 2..index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out
    }

    fn filetime(seconds_since_unix: u64) -> u64 {
        (seconds_since_unix + 11_644_473_600) * 10_000_000
    }

    fn blob(inner: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 13];
        out[0..4].copy_from_slice(&[0, 2, 0, 0]);
        out[6] = 1;
        let mut length = inner.len();
        loop {
            let mut byte = (length & 0x7f) as u8;
            length >>= 7;
            if length != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if length == 0 {
                break;
            }
        }
        out.extend_from_slice(inner.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn container_file(entries: &[(&str, Uuid)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&CONTAINER_VERSION.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (name, guid) in entries {
            out.extend_from_slice(&fixed_utf16(name, 98));
            out.extend_from_slice(&[0u8; 30]);
            out.extend_from_slice(&guid.to_bytes_le());
            out.extend_from_slice(&guid.to_bytes_le());
        }
        out
    }

    fn fixture(root: &Path) -> (String, String, Vec<(String, Vec<u8>)>) {
        let store_id = "286b98a7-2b86-4bd1-be35-76dd01d7a818";
        let world_id = "m01dYFjHRYI=";
        let container_name = format!(
            "WORLD{}",
            base64::engine::general_purpose::STANDARD.encode(world_id)
        );
        let folder_guid = "FE68D0CA-C4FF-4021-87E5-31847EAD1301"
            .parse::<Uuid>()
            .unwrap();
        let folder = folder_guid.simple().to_string().to_uppercase();
        let uploads = vec![
            ("level.dat".to_string(), b"level-payload".to_vec()),
            ("db/CURRENT".to_string(), b"MANIFEST-000002\n".to_vec()),
            (
                "db/MANIFEST-000002".to_string(),
                b"manifest-payload".to_vec(),
            ),
            ("levelname.txt".to_string(), "我的世界".as_bytes().to_vec()),
            (
                "world_icon.jpeg".to_string(),
                b"\xff\xd8\xff\xe0icon".to_vec(),
            ),
        ];
        let mut entries = Vec::new();
        let mut blobs = Vec::new();
        let folder_path = root.join(&folder);
        fs::create_dir_all(&folder_path).unwrap();
        for (index, (name, payload)) in uploads.iter().enumerate() {
            let guid = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_0000 + index as u128);
            let file_name = guid.simple().to_string().to_uppercase();
            fs::write(folder_path.join(&file_name), blob(name, payload)).unwrap();
            entries.push(("EMBEDDED_test", guid));
            blobs.push((name.clone(), payload.clone()));
        }
        fs::write(
            folder_path.join("container.2"),
            container_file(&entries),
        )
        .unwrap();
        let mut index = Vec::new();
        index.extend_from_slice(&INDEX_VERSION.to_le_bytes());
        index.extend_from_slice(&2u32.to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        index.extend_from_slice(&string("Microsoft.MinecraftUWP_8wekyb3d8bbwe!Game"));
        index.extend_from_slice(&filetime(1_700_000_000).to_le_bytes());
        index.extend_from_slice(&1u32.to_le_bytes());
        index.extend_from_slice(&string(store_id));
        index.extend_from_slice(&0u32.to_le_bytes());
        index.extend_from_slice(&1u32.to_le_bytes());
        // SETTINGS container.
        index.extend_from_slice(&string("SETTINGS"));
        index.extend_from_slice(&string("SETTINGS"));
        index.extend_from_slice(&string("\"0x123\""));
        index.push(1);
        index.extend_from_slice(&1u32.to_le_bytes());
        index.extend_from_slice(Uuid::from_u128(1).to_bytes_le().as_slice());
        index.extend_from_slice(&filetime(1_700_000_000).to_le_bytes());
        index.extend_from_slice(&0u64.to_le_bytes());
        index.extend_from_slice(&10u64.to_le_bytes());
        // World container.
        index.extend_from_slice(&string(&container_name));
        index.extend_from_slice(&string(""));
        index.extend_from_slice(&string("\"0x456\""));
        index.push(2);
        index.extend_from_slice(&1u32.to_le_bytes());
        index.extend_from_slice(folder_guid.to_bytes_le().as_slice());
        index.extend_from_slice(&filetime(1_700_000_100).to_le_bytes());
        index.extend_from_slice(&0u64.to_le_bytes());
        index.extend_from_slice(&123u64.to_le_bytes());
        fs::write(root.join("containers.index"), index).unwrap();
        (store_id.to_string(), world_id.to_string(), blobs)
    }

    #[test]
    fn parses_world_containers_and_exports_mcworld() {
        let store = tempfile::tempdir().unwrap();
        let (_store_id, world_id, blobs) = fixture(store.path());
        let worlds = parse_store(store.path()).unwrap();
        assert_eq!(worlds.len(), 1);
        let world = &worlds[0];
        assert_eq!(world.world_id, world_id);
        assert_eq!(world.title, "我的世界");
        assert_eq!(world.blobs, blobs.len());
        let expected: u64 = blobs.iter().map(|(_, bytes)| bytes.len() as u64).sum();
        assert_eq!(world.size, expected);

        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("world.mcworld");
        world.export_mcworld(&archive_path).unwrap();
        assert_eq!(
            world.export_mcworld(&archive_path),
            Err(Failure::AlreadyExists)
        );
        let mut zip = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let mut names = zip
            .file_names()
            .map(|name| name.map(|name| name.into_owned()))
            .collect::<std::result::Result<Vec<String>, _>>()
            .unwrap();
        names.sort();
        let mut expected_names = blobs
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<String>>();
        expected_names.sort();
        assert_eq!(names, expected_names);
        let mut level = String::new();
        zip.by_name("level.dat")
            .unwrap()
            .read_to_string(&mut level)
            .unwrap();
        assert_eq!(level, "level-payload");

        let extracted = tempfile::tempdir().unwrap();
        world.extract_to(extracted.path()).unwrap();
        assert_eq!(
            fs::read(extracted.path().join("levelname.txt")).unwrap(),
            "我的世界".as_bytes()
        );
        assert_eq!(
            fs::read(extracted.path().join("db/CURRENT")).unwrap(),
            b"MANIFEST-000002\n"
        );
        assert_eq!(world.blobs, 5);
    }

    #[test]
    fn rejects_unsafe_inner_paths() {
        assert!(safe_inner_path("level.dat"));
        assert!(safe_inner_path("db/MANIFEST-000002"));
        for bad in [
            "",
            "../escape",
            "db/../../escape",
            "db\\file",
            "/absolute",
            "C:/drive",
            "db/NUL",
            "db/name:ads",
            "db/trailing ",
            "db/.",
        ] {
            assert!(!safe_inner_path(bad), "{bad}");
        }
        assert!(!safe_world_id("../bad"));
        assert!(!safe_world_id("a/b"));
        assert!(safe_world_id("m01dYFjHRYI="));
    }

    #[test]
    fn ignores_non_world_and_incomplete_containers() {
        let store = tempfile::tempdir().unwrap();
        let _ = fixture(store.path());
        // Remove a blob to emulate an incomplete container; the launcher skips
        // that world instead of presenting a partial copy.
        let raw = fs::read(store.path().join("containers.index")).unwrap();
        let mut cursor = Cursor::new(&raw);
        assert_eq!(cursor.u32().unwrap(), INDEX_VERSION);
        // Find the world folder via the deterministic fixture layout.
        let folder = store
            .path()
            .join("FE68D0CAC4FF402187E531847EAD1301");
        let removed = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name != "container.2")
            })
            .unwrap();
        fs::remove_file(removed).unwrap();
        let worlds = parse_store(store.path()).unwrap();
        assert!(worlds.is_empty());
    }
}
