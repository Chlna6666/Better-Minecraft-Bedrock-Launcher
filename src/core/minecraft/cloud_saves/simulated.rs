//! Remote XGameSave cloud saves stored by BLoader on its custom upstream.
//!
//! BLoader replaces the game's `XGameSave` provider and stores its containers
//! directly on a configured WebDAV/S3/folder upstream, without a local WGS
//! cache. Remote access uses only the selected in-memory connection.

use super::{Credentials, Failure, S3Config, s3, webdav};
use crate::core::minecraft::xbox_saves::{parse_blob_contents, safe_inner_path};
use base64::Engine as _;
use std::sync::Arc;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Failure>;

const MAX_BLOB: u64 = 512 * 1024 * 1024;
const MAX_TOTAL: u64 = 16 * 1024 * 1024 * 1024;
const MAX_META: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 10_000;

#[derive(Clone)]
enum Backend {
    Folder {
        root: PathBuf,
    },
    S3 {
        config: S3Config,
        auth: Arc<Credentials>,
    },
    WebDav {
        address: String,
        auth: Arc<Credentials>,
    },
}

#[derive(Clone)]
pub(crate) struct SimulatedWorld {
    pub title: String,
    pub world_id: String,
    pub modified: SystemTime,
    pub size: u64,
    pub blobs: usize,
    base_key: String,
    meta: BTreeMap<String, u64>,
    backend: Backend,
}

#[derive(Debug, Deserialize)]
struct LoaderMeta {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    modified: u64,
    #[serde(default)]
    blobs: BTreeMap<String, LoaderBlobMeta>,
}

#[derive(Debug, Deserialize)]
struct LoaderBlobMeta {
    #[serde(default)]
    size: u64,
}

use crate::core::minecraft::player_directory::Evidence;

fn read_config(instance_dir: &Path, storage: Option<&super::Connection>) -> Result<(String, Backend)> {
    use super::Destination;
    if let Some(store) = storage {
        return match &store.destination {
            Destination::Folder(root) => Ok((String::new(), Backend::Folder { root: root.clone() })),
            Destination::WebDav(url) => {
                let address = format!("{}/bloader/", url.trim_end_matches('/'));
                let auth = store.auth.clone().ok_or(Failure::Authentication)?;
                Ok(("WebDAV".into(), Backend::WebDav { address, auth }))
            }
            Destination::S3(config) => {
                let auth = store.auth.clone().ok_or(Failure::Authentication)?;
                Ok(("S3".into(), Backend::S3 { config: config.clone(), auth }))
            }
        };
    }
    let value = crate::core::version::settings::read_json_object(&instance_dir.join("config.json"))
        .map_err(|_| Failure::Profile)?;
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str).unwrap_or("").trim();
    if !text("custom_cloud_saves_webdav_endpoint").is_empty() || !text("custom_cloud_saves_s3_endpoint").is_empty() {
        return Err(Failure::Authentication);
    }
    let root_setting = text("custom_cloud_saves_root");
    let root = if root_setting.is_empty() {
        instance_dir.join("CloudSaves")
    } else {
        let configured = PathBuf::from(&root_setting);
        if configured.is_absolute() {
            configured
        } else {
            instance_dir.join(configured)
        }
    };
    Ok((format!("文件夹 · {}", root.display()), Backend::Folder { root }))
}

pub(crate) fn list_worlds(instance_dir: &Path, storage: Option<&super::Connection>, player: Option<Evidence>) -> Result<(String, Vec<SimulatedWorld>)> {
    let (source, backend) = read_config(instance_dir, storage)?;
    let mut bases = BTreeSet::new();
    match &backend {
        Backend::Folder { root } => {
            if root.is_dir() {
                let mut visited = 0usize;
                scan_folder(root, "", &mut bases, &mut visited)?;
            }
        }
        Backend::S3 { config, auth } => {
            let client = s3::Client::new(config, auth)?;
            for key in client.list_raw()? {
                if let Some(base) = container_base(&key) {
                    bases.insert(base.to_string());
                }
            }
        }
        Backend::WebDav { address, auth } => {
            let client = webdav::Client::new(address, auth)?;
            for base in client.list_simulated_containers()? {
                bases.insert(base);
            }
        }
    }

    // Shared stores have no users segment. Isolated stores use the decimal XUID.
    bases.retain(|base| belongs_to_player(base, player));
    let mut worlds = Vec::new();
    match &backend {
        Backend::Folder { root } => {
            for base in bases {
                let meta_path = root.join(base.replace('/', std::path::MAIN_SEPARATOR_STR)).join("meta.json");
                let mut bytes = Vec::new();
                super::archive::regular_file(&meta_path)?.take(MAX_META as u64 + 1).read_to_end(&mut bytes)?;
                if bytes.len() > MAX_META {
                    continue;
                }
                if let Ok(Some(world)) = build_world(&base, &bytes, &backend) {
                    worlds.push(world);
                }
            }
        }
        Backend::S3 { config, auth } => {
            let client = s3::Client::new(config, auth)?;
            let mut temp = NamedTempFile::new()?;
            for base in bases {
                let key = format!("{base}/meta.json");
                let Some(bytes) = read_remote_meta(&mut temp, |file| {
                    client.get_key_bounded(&key, file, MAX_META as u64)
                })?
                else {
                    continue;
                };
                if let Ok(Some(world)) = build_world(&base, &bytes, &backend) {
                    worlds.push(world);
                }
            }
        }
        Backend::WebDav { address, auth } => {
            let client = webdav::Client::new(address, auth)?;
            let mut temp = NamedTempFile::new()?;
            for base in bases {
                let key = format!("{base}/meta.json");
                let Some(bytes) = read_remote_meta(&mut temp, |file| {
                    client.get_key_bounded(&key, file, MAX_META as u64)
                })?
                else {
                    continue;
                };
                if let Ok(Some(world)) = build_world(&base, &bytes, &backend) {
                    worlds.push(world);
                }
            }
        }
    }
    worlds.sort_by(|left, right| right.modified.cmp(&left.modified));
    Ok((source, worlds))
}

fn scan_folder(
    root: &Path,
    relative: &str,
    out: &mut BTreeSet<String>,
    visited: &mut usize,
) -> Result<()> {
    *visited += 1;
    if *visited > 4096 {
        return Err(Failure::Limit);
    }
    let path = if relative.is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
    };
    super::archive::directories(&path)?;
    let entries = fs::read_dir(&path)?;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "blobs" {
            continue;
        }
        let child = if relative.is_empty() {
            name.to_string()
        } else {
            format!("{relative}/{name}")
        };
        if name == "containers" {
            super::archive::directories(&entry.path())?;
            if let Ok(children) = fs::read_dir(entry.path()) {
                for child_entry in children.flatten() {
                    if !child_entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        continue;
                    }
                    let child_name = child_entry.file_name();
                    let child_name = child_name.to_string_lossy();
                    let base = format!("{child}/{child_name}");
                    if container_base(&format!("{base}/meta.json")).is_some()
                        && child_entry.path().join("meta.json").is_file()
                    {
                        out.insert(base);
                    }
                }
            }
            continue;
        }
        if child.matches('/').count() <= 6 {
            scan_folder(root, &child, out, visited)?;
        }
    }
    Ok(())
}

fn belongs_to_player(base: &str, player: Option<Evidence>) -> bool {
    let mut parts = base.rsplit('/').skip(2);
    let id = parts.next();
    if parts.next() != Some("users") { return true; }
    id.and_then(|id| id.parse::<u64>().ok())
        .is_some_and(|id| id != 0 && player.is_some_and(|p| p.matches(id)))
}

fn container_base(key: &str) -> Option<&str> {
    let base = key.strip_suffix("/meta.json")?;
    let segments = base.split('/').collect::<Vec<_>>();
    if segments.len() >= 2
        && segments[segments.len() - 2] == "containers"
        && valid_hex(segments[segments.len() - 1])
    {
        Some(base)
    } else {
        None
    }
}

fn valid_hex(text: &str) -> bool {
    !text.is_empty() && text.len() <= 512 && text.len() % 2 == 0 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_remote_meta(
    temp: &mut NamedTempFile,
    fetch: impl FnOnce(&mut File) -> Result<()>,
) -> Result<Option<Vec<u8>>> {
    temp.as_file_mut().set_len(0)?;
    temp.as_file_mut().rewind()?;
    match fetch(temp.as_file_mut()) {
        Ok(()) => {}
        Err(Failure::Response | Failure::Storage) => return Ok(None),
        Err(error) => return Err(error),
    }
    temp.as_file_mut().rewind()?;
    let mut bytes = Vec::new();
    temp.as_file_mut().read_to_end(&mut bytes)?;
    if bytes.len() > MAX_META {
        return Err(Failure::Limit);
    }
    Ok(Some(bytes))
}

fn build_world(base: &str, meta_bytes: &[u8], backend: &Backend) -> Result<Option<SimulatedWorld>> {
    let meta: LoaderMeta = serde_json::from_slice(meta_bytes).map_err(|_| Failure::Response)?;
    let Some(hex_name) = base.rsplit('/').next() else {
        return Ok(None);
    };
    let Some(name_bytes) = hex_decode(hex_name) else {
        return Ok(None);
    };
    let Ok(container) = String::from_utf8(name_bytes) else {
        return Ok(None);
    };
    if !container.starts_with("WORLD") {
        return Ok(None);
    }
    let mut blobs = BTreeMap::new();
    let mut total = 0u64;
    for (name, info) in meta.blobs {
        if name.is_empty()
            || name.len() > 1024
            || info.size > MAX_BLOB
        {
            return Err(Failure::Limit);
        }
        total = total.checked_add(info.size).ok_or(Failure::Limit)?;
        if total > MAX_TOTAL {
            return Err(Failure::Limit);
        }
        blobs.insert(name, info.size);
    }
    if blobs.len() > MAX_FILES {
        return Err(Failure::Limit);
    }
    let modified = UNIX_EPOCH
        .checked_add(Duration::from_secs(meta.modified))
        .unwrap_or(UNIX_EPOCH);
    let title = {
        let trimmed = meta.display_name.trim();
        if trimmed.is_empty() {
            decode_title(&container).unwrap_or_else(|| container.clone())
        } else {
            trimmed.to_string()
        }
    };
    Ok(Some(SimulatedWorld {
        title,
        world_id: container,
        modified,
        size: total,
        blobs: blobs.len(),
        base_key: base.to_string(),
        meta: blobs,
        backend: backend.clone(),
    }))
}

fn decode_title(container: &str) -> Option<String> {
    let suffix = container.strip_prefix("WORLD")?;
    let mut padded = suffix.to_string();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(padded).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_string())
}

impl SimulatedWorld {
    pub(crate) fn date(&self) -> String {
        chrono::DateTime::<chrono::Local>::from(self.modified)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    fn for_each_blob(&self, mut callback: impl FnMut(&str, Vec<u8>) -> Result<()>) -> Result<()> {
        match &self.backend {
            Backend::Folder { root } => {
                let container_dir = root.join(self.base_key.replace('/', std::path::MAIN_SEPARATOR_STR));
                for (name, expected) in &self.meta {
                    let path = container_dir
                        .join("blobs")
                        .join(hex_encode(name.as_bytes()));
                    let mut raw = Vec::new();
                    super::archive::regular_file(&path)?.take(*expected + 1).read_to_end(&mut raw)?;
                    if raw.len() as u64 != *expected {
                        return Err(Failure::Integrity);
                    }
                    let (inner_name, payload) = parse_blob_contents(&raw)?;
                    callback(&inner_name, payload)?;
                }
            }
            Backend::S3 { config, auth } => {
                let client = s3::Client::new(config, auth)?;
                let mut temp = NamedTempFile::new()?;
                for (name, expected) in &self.meta {
                    temp.as_file_mut().set_len(0)?;
                    temp.as_file_mut().rewind()?;
                    let key = format!("{}/blobs/{}", self.base_key, hex_encode(name.as_bytes()));
                    let limit = expected.saturating_add(1).min(MAX_BLOB + 1);
                    client.get_key_bounded(&key, temp.as_file_mut(), limit)?;
                    temp.as_file_mut().rewind()?;
                    let mut raw = Vec::new();
                    temp.as_file_mut().read_to_end(&mut raw)?;
                    if raw.len() as u64 != *expected {
                        return Err(Failure::Integrity);
                    }
                    let (inner_name, payload) = parse_blob_contents(&raw)?;
                    callback(&inner_name, payload)?;
                }
            }
            Backend::WebDav { address, auth } => {
                let client = webdav::Client::new(address, auth)?;
                let mut temp = NamedTempFile::new()?;
                for (name, expected) in &self.meta {
                    temp.as_file_mut().set_len(0)?;
                    temp.as_file_mut().rewind()?;
                    let key = format!("{}/blobs/{}", self.base_key, hex_encode(name.as_bytes()));
                    let limit = expected.saturating_add(1).min(MAX_BLOB + 1);
                    client.get_key_bounded(&key, temp.as_file_mut(), limit)?;
                    temp.as_file_mut().rewind()?;
                    let mut raw = Vec::new();
                    temp.as_file_mut().read_to_end(&mut raw)?;
                    if raw.len() as u64 != *expected {
                        return Err(Failure::Integrity);
                    }
                    let (inner_name, payload) = parse_blob_contents(&raw)?;
                    callback(&inner_name, payload)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn export_mcworld(&self, destination: &Path) -> Result<()> {
        match fs::symlink_metadata(destination) {
            Ok(_) => return Err(Failure::AlreadyExists),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let parent = destination.parent().ok_or(Failure::UnsafePath)?;
        if !fs::metadata(parent)?.is_dir() {
            return Err(Failure::UnsafePath);
        }
        let mut archive = NamedTempFile::new_in(parent)?;
        {
            let mut writer = zip::ZipWriter::new(archive.as_file_mut());
            let options = zip::write::SimpleFileOptions::default();
            self.for_each_blob(|name, payload| {
                if !safe_inner_path(name) {
                    return Err(Failure::UnsafePath);
                }
                writer
                    .start_file(name, options)
                    .map_err(|_| Failure::InvalidArchive)?;
                writer.write_all(&payload)?;
                Ok(())
            })?;
            writer.finish().map_err(|_| Failure::InvalidArchive)?;
        }
        archive.as_file().sync_all()?;
        archive
            .persist_noclobber(destination)
            .map_err(|error| Failure::from(error.error))?;
        Ok(())
    }

    pub(crate) fn extract_to(&self, directory: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(directory)?;
        if !meta.is_dir() {
            return Err(Failure::UnsafePath);
        }
        if fs::read_dir(directory)?.next().is_some() {
            return Err(Failure::AlreadyExists);
        }
        self.for_each_blob(|name, payload| {
            if !safe_inner_path(name) {
                return Err(Failure::UnsafePath);
            }
            let relative = name.replace('/', std::path::MAIN_SEPARATOR_STR);
            let target = directory.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = File::create(&target)?;
            output.write_all(&payload)?;
            output.sync_all()?;
            Ok(())
        })
    }
}

fn export_filename(world: &SimulatedWorld) -> String {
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
    let id: String = world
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
    format!("{title}-{id}-{}.mcworld", Uuid::new_v4().simple())
}

pub(crate) fn export_to_directory(world: &SimulatedWorld, directory: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(directory)?;
    if !meta.is_dir() {
        return Err(Failure::UnsafePath);
    }
    let path = directory.join(export_filename(world));
    world.export_mcworld(&path)?;
    Ok(path)
}

pub(crate) fn staged_export(world: &SimulatedWorld) -> Result<PathBuf> {
    let dir = crate::utils::file_ops::bmcbl_subdir("cloud-saves").join("xgamesave-export");
    fs::create_dir_all(&dir)?;
    let path = dir.join(export_filename(world));
    world.export_mcworld(&path)?;
    Ok(path)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        output.push(((high << 4) | low) as u8);
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn blob(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 13];
        let mut len = name.len();
        loop {
            let mut byte = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if len == 0 {
                break;
            }
        }
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn folder_simulated_world_lists_and_exports() {
        let temp = tempfile::tempdir().unwrap();
        let instance = temp.path().join("instance");
        let root = instance.join("CloudSaves");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            instance.join("config.json"),
            r#"{"enable_custom_cloud_saves":true,"custom_cloud_saves_root":"CloudSaves"}"#,
        )
        .unwrap();
        let container = "WORLDQmVkcm9jayBsZXZlbA";
        let container_dir = root
            .join("4fc10100-5f7a-4470-899b-280835760c07")
            .join("containers")
            .join(hex_encode(container.as_bytes()));
        fs::create_dir_all(container_dir.join("blobs")).unwrap();
        let blob1_name = "EMBEDDED_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let blob2_name = "EMBEDDED_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let blob1 = blob("levelname.txt", b"Test World\n");
        let blob2 = blob("level.dat", &[1, 2, 3, 4]);
        fs::write(
            container_dir
                .join("blobs")
                .join(hex_encode(blob1_name.as_bytes())),
            &blob1,
        )
        .unwrap();
        fs::write(
            container_dir
                .join("blobs")
                .join(hex_encode(blob2_name.as_bytes())),
            &blob2,
        )
        .unwrap();
        let meta = serde_json::json!({
            "version": 1,
            "display_name": "Bedrock level",
            "modified": 1_700_000_000u64,
            "needs_sync": false,
            "blobs": {
                blob1_name: {"size": blob1.len()},
                blob2_name: {"size": blob2.len()}
            }
        });
        fs::write(
            container_dir.join("meta.json"),
            serde_json::to_vec_pretty(&meta).unwrap(),
        )
        .unwrap();

        let (source, worlds) = list_worlds(&instance, None, None).unwrap();
        use crate::core::minecraft::player_directory::{RecordedXuid, folder_id};
        let player = Evidence::new(&folder_id(42).to_string(), RecordedXuid::Missing);
        assert!(belongs_to_player("cfg/users/42/containers/aa", Some(player)));
        assert!(!belongs_to_player("cfg/users/43/containers/aa", Some(player)));
        assert!(!belongs_to_player("cfg/users/42/containers/aa", None));
        assert!(source.starts_with("文件夹"));
        assert_eq!(worlds.len(), 1);
        let world = &worlds[0];
        assert_eq!(world.title, "Bedrock level");
        assert_eq!(world.world_id, container);
        assert_eq!(world.blobs, 2);
        assert_eq!(world.size, (blob1.len() + blob2.len()) as u64);

        let output = temp.path().join("export");
        fs::create_dir_all(&output).unwrap();
        let archive_path = export_to_directory(world, &output).unwrap();
        let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let mut level_name = String::new();
        archive
            .by_name("levelname.txt")
            .unwrap()
            .read_to_string(&mut level_name)
            .unwrap();
        assert_eq!(level_name, "Test World\n");
        let mut level_data = Vec::new();
        archive
            .by_name("level.dat")
            .unwrap()
            .read_to_end(&mut level_data)
            .unwrap();
        assert_eq!(level_data, vec![1, 2, 3, 4]);

        let extracted = temp.path().join("extracted");
        fs::create_dir_all(&extracted).unwrap();
        world.extract_to(&extracted).unwrap();
        assert_eq!(fs::read(extracted.join("levelname.txt")).unwrap(), b"Test World\n");
        assert_eq!(fs::read(extracted.join("level.dat")).unwrap(), vec![1, 2, 3, 4]);
    }
}
