//! Private, inert package storage for official Windows-on-ARM release assets.
//! Do not load these DLLs, copy them to Windows or change WOW64 registration.
use crate::utils::windows_pe;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};

pub(super) const MAX_ARCHIVE: u64 = 16 * 1024 * 1024;
const MAX_DLL: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST: u64 = 4096;
const SCHEMA: u32 = 1;
const OWNER: &str = "https://github.com/ptitSeb/box64/releases/download";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Component {
    Box64Ec,
    WowBox64,
}

impl Component {
    pub(crate) const ALL: [Self; 2] = [Self::Box64Ec, Self::WowBox64];

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Box64Ec => "Box64EC",
            Self::WowBox64 => "WOWBox64",
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Box64Ec => "box64ec",
            Self::WowBox64 => "wowbox64",
        }
    }

    pub(super) const fn asset_name(self) -> &'static str {
        match self {
            Self::Box64Ec => "box64ec-WoA.zip",
            Self::WowBox64 => "wowbox64-WoA.zip",
        }
    }

    pub(super) const fn entry(self) -> &'static str {
        match self {
            Self::Box64Ec => "box64ec.dll",
            Self::WowBox64 => "wowbox64.dll",
        }
    }

    fn pinned_digest(self, tag: &str) -> Option<&'static str> {
        // Published SHA-256 verified against the official v0.4.6 asset bytes.
        if tag != "v0.4.6" {
            return None;
        }
        Some(match self {
            Self::Box64Ec => "d0f8ee7ff1af09e9c7289a96d66e93949dd66406b103394de6f65a3e8aa772ac",
            Self::WowBox64 => "022ba9a1877033ca8eca7996666f754285fe3d31b3f691da6e6aad669766c19b",
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum PreparedState {
    Missing,
    Verified { version: String, directory: PathBuf },
    Damaged { detail: String },
}

#[derive(Deserialize)]
pub(super) struct Release {
    pub tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Artifact {
    pub tag: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

fn version(tag: &str) -> Result<semver::Version> {
    ensure!(tag.len() <= 48, "Invalid release tag");
    let parsed = semver::Version::parse(tag.strip_prefix('v').context("Invalid release tag")?)?;
    ensure!(
        parsed.pre.is_empty() && parsed.build.is_empty() && format!("v{parsed}") == tag,
        "Not a canonical stable release"
    );
    Ok(parsed)
}

fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_identity(component: Component, tag: &str, sha256: &str, size: u64) -> Result<()> {
    version(tag)?;
    ensure!(digest_valid(sha256), "Missing or invalid SHA-256");
    ensure!((1..=MAX_ARCHIVE).contains(&size), "Invalid package size");
    if let Some(expected) = component.pinned_digest(tag) {
        ensure!(sha256 == expected, "Official pinned SHA-256 mismatch");
    }
    Ok(())
}

pub(super) fn select_release(component: Component, response: Release) -> Result<Artifact> {
    ensure!(
        !response.draft && !response.prerelease,
        "Not a stable official release"
    );
    version(&response.tag_name)?;
    let mut candidates = response
        .assets
        .into_iter()
        .filter(|a| a.name == component.asset_name());
    let asset = candidates
        .next()
        .context("Official Windows-on-ARM asset not published")?;
    ensure!(candidates.next().is_none(), "Duplicate release asset");
    let canonical = format!("{OWNER}/{}/{}", response.tag_name, component.asset_name());
    ensure!(
        asset.browser_download_url == canonical,
        "Unexpected official asset URL"
    );
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .context("Official release has no SHA-256")?;
    validate_identity(component, &response.tag_name, sha256, asset.size)?;
    Ok(Artifact {
        tag: response.tag_name,
        url: canonical,
        size: asset.size,
        sha256: sha256.into(),
    })
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn validate_dll(component: Component, bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes
            .get(64..80)
            .is_some_and(|stub| stub == b"Wine builtin DLL"),
        "Wine builtin DLL is not a native Windows-on-ARM package"
    );
    let image = windows_pe::inspect_bytes(bytes)?;
    let correct = match component {
        Component::Box64Ec => {
            image.dll && image.hybrid && matches!(image.machine, windows_pe::X64 | 0xa641)
        }
        Component::WowBox64 => image.dll && !image.hybrid && image.machine == windows_pe::ARM64,
    };
    ensure!(correct, "Unexpected DLL architecture or image format");
    Ok(())
}

fn unpack(component: Component, archive: &[u8]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))?;
    ensure!(zip.len() == 1, "Unexpected archive contents");
    let mut entry = zip.by_index(0)?;
    ensure!(
        entry.name()? == component.entry()
            && entry.is_file()
            && entry
                .unix_mode()
                .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000))
            && (1..=MAX_DLL).contains(&entry.size()),
        "Invalid archive entry"
    );
    let expected_size = entry.size();
    let mut dll = Vec::with_capacity(expected_size as usize);
    entry
        .by_ref()
        .take(expected_size + 1)
        .read_to_end(&mut dll)?;
    ensure!(
        dll.len() as u64 == expected_size,
        "Incorrect extracted DLL size"
    );
    validate_dll(component, &dll)?;
    Ok(dll)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    component: Component,
    tag: String,
    archive_size: u64,
    archive_sha256: String,
    dll_size: u64,
    dll_sha256: String,
}

#[derive(Debug)]
pub(super) struct Verified {
    pub version: String,
    pub directory: PathBuf,
    pub archive_sha256: String,
    pub dll_sha256: String,
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn ensure_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !is_reparse(&metadata),
        "Unsafe managed directory"
    );
    Ok(())
}

fn create_child(parent: &Path, name: &str) -> Result<PathBuf> {
    ensure_directory(parent)?;
    let directory = parent.join(name);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure_directory(&directory)?;
    Ok(directory)
}

fn directory(root: &Path, component: Component, create: bool) -> Result<PathBuf> {
    if create {
        fs::create_dir_all(root)?;
        return create_child(
            &create_child(root, "windows-arm-emulation")?,
            component.id(),
        );
    }
    ensure_directory(root)?;
    let shared = root.join("windows-arm-emulation");
    ensure_directory(&shared)?;
    let child = shared.join(component.id());
    ensure_directory(&child)?;
    Ok(child)
}

pub(super) fn read_file(path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !is_reparse(&metadata) && metadata.len() <= max,
        "Unsafe or oversized file"
    );
    let file = File::open(path)?;
    let actual = file.metadata()?;
    ensure!(
        actual.is_file() && !is_reparse(&actual) && actual.len() <= max,
        "Unsafe or oversized file"
    );
    let mut bytes = Vec::with_capacity(actual.len() as usize);
    file.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max, "Oversized file");
    Ok(bytes)
}

fn generation_name(name: &str) -> bool {
    let Some((prefix, nonce)) = name.rsplit_once('-') else {
        return false;
    };
    let Some((tag, hash)) = prefix.rsplit_once('-') else {
        return false;
    };
    let hex = |part: &str, len| {
        part.len() == len
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    version(tag).is_ok() && hex(hash, 12) && hex(nonce, 32)
}
fn load_generation(component: Component, directory: PathBuf) -> Result<Verified> {
    ensure_directory(&directory)?;
    let manifest: Manifest =
        serde_json::from_slice(&read_file(&directory.join("manifest.json"), MAX_MANIFEST)?)?;
    ensure!(
        manifest.schema == SCHEMA && manifest.component == component,
        "Unexpected package manifest"
    );
    validate_identity(
        component,
        &manifest.tag,
        &manifest.archive_sha256,
        manifest.archive_size,
    )?;
    ensure!(
        digest_valid(&manifest.dll_sha256) && (1..=MAX_DLL).contains(&manifest.dll_size),
        "Invalid DLL digest or size"
    );
    let archive = read_file(&directory.join(component.asset_name()), MAX_ARCHIVE)?;
    ensure!(
        archive.len() as u64 == manifest.archive_size
            && sha256(&archive) == manifest.archive_sha256,
        "Archive integrity check failed"
    );
    let archived_dll = unpack(component, &archive)?;
    let dll = read_file(&directory.join(component.entry()), MAX_DLL)?;
    ensure!(
        dll.len() as u64 == manifest.dll_size
            && sha256(&dll) == manifest.dll_sha256
            && dll == archived_dll,
        "Extracted DLL integrity check failed"
    );
    Ok(Verified {
        version: manifest.tag,
        directory,
        archive_sha256: manifest.archive_sha256,
        dll_sha256: manifest.dll_sha256,
    })
}

fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

pub(super) fn read_current(root: &Path, component: Component) -> Result<Option<Verified>> {
    let path = match directory(root, component, false) {
        Ok(path) => path,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let bytes = match read_file(&path.join("current"), 128) {
        Ok(bytes) => bytes,
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let name = std::str::from_utf8(&bytes)?;
    ensure!(generation_name(name), "Invalid current package pointer");
    let result = load_generation(component, path.join(name))?;
    Ok(Some(result))
}

pub(super) fn current_for_release(
    root: &Path,
    component: Component,
    artifact: &Artifact,
) -> Result<Option<Verified>> {
    match read_current(root, component) {
        Ok(Some(existing)) => {
            if existing.version == artifact.tag && existing.archive_sha256 == artifact.sha256 {
                Ok(Some(existing))
            } else {
                ensure!(
                    version(&existing.version)? <= version(&artifact.tag)?,
                    "Refusing release downgrade"
                );
                Ok(None)
            }
        }
        // Corrupt or incomplete data can be repaired in a new generation. No
        // existing generation is removed; unsafe directory/pointer paths still
        // fail the checked write path.
        Ok(None) | Err(_) => Ok(None),
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn prepare(
    root: &Path,
    component: Component,
    artifact: &Artifact,
    archive: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Verified> {
    validate_identity(component, &artifact.tag, &artifact.sha256, artifact.size)?;
    ensure!(
        archive.len() as u64 == artifact.size && sha256(archive) == artifact.sha256,
        "Download SHA-256 or size mismatch"
    );
    ensure!(!cancelled(), "Cancelled");
    if let Some(existing) = current_for_release(root, component, artifact)? {
        return Ok(existing);
    }
    let dll = unpack(component, archive)?;
    ensure!(!cancelled(), "Cancelled");
    let parent = directory(root, component, true)?;
    let pointer = parent.join("current");
    match fs::symlink_metadata(&pointer) {
        Ok(metadata) => ensure!(
            metadata.is_file() && !is_reparse(&metadata),
            "Unsafe current package pointer"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temp = tempfile::tempdir_in(&parent)?;
    let manifest = Manifest {
        schema: SCHEMA,
        component,
        tag: artifact.tag.clone(),
        archive_size: artifact.size,
        archive_sha256: artifact.sha256.clone(),
        dll_size: dll.len() as u64,
        dll_sha256: sha256(&dll),
    };
    write_file(&temp.path().join(component.entry()), &dll)?;
    write_file(&temp.path().join(component.asset_name()), archive)?;
    write_file(
        &temp.path().join("manifest.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    load_generation(component, temp.path().to_owned())?;
    ensure!(!cancelled(), "Cancelled");
    let name = format!(
        "{}-{}-{}",
        artifact.tag,
        &artifact.sha256[..12],
        uuid::Uuid::new_v4().simple()
    );
    let final_path = parent.join(&name);
    fs::rename(temp.path(), &final_path)?;
    // The immutable generation is complete. A cancellation or pointer write
    // failure leaves the former generation selected and usable.
    let mut next = tempfile::NamedTempFile::new_in(&parent)?;
    next.write_all(name.as_bytes())?;
    next.as_file().sync_all()?;
    ensure!(!cancelled(), "Cancelled");
    ensure_directory(&parent)?;
    next.persist(&pointer)
        .map_err(|error| anyhow::anyhow!(error.error))?;
    Ok(Verified {
        version: artifact.tag.clone(),
        directory: final_path,
        archive_sha256: artifact.sha256.clone(),
        dll_sha256: manifest.dll_sha256,
    })
}

pub(super) fn system_file_digest(path: &Path) -> Result<String> {
    Ok(sha256(&read_file(path, MAX_DLL)?))
}

/// Remove BMCBL-owned generations, never traverse or recursively delete a
/// directory. Unexpected paths are preserved, including abandoned staging
/// dirs that may be in use by another launcher process.
pub(super) fn remove_cached(
    root: &Path,
    component: Component,
    check_allowed: impl Fn() -> Result<()>,
) -> Result<()> {
    check_allowed()?;
    let parent = match directory(root, component, false) {
        Ok(path) => path,
        Err(error) if not_found(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let pointer = parent.join("current");
    let pointer_exists = match fs::symlink_metadata(&pointer) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && !is_reparse(&metadata),
                "Unsafe current package pointer"
            );
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let selected = if pointer_exists {
        read_file(&pointer, 128)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    } else {
        None
    };
    let names = [component.entry(), component.asset_name(), "manifest.json"];
    let mut generations = Vec::new();
    for entry in fs::read_dir(&parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !generation_name(name) {
            continue;
        }
        let path = entry.path();
        ensure_directory(&path)?;
        for child in fs::read_dir(&path)? {
            let child = child?;
            ensure!(
                child
                    .file_name()
                    .to_str()
                    .is_some_and(|name| names.contains(&name)),
                "Unexpected file in managed generation; no files removed"
            );
            let metadata = fs::symlink_metadata(child.path())?;
            ensure!(
                metadata.is_file() && !is_reparse(&metadata),
                "Unsafe cached file; no files removed"
            );
        }
        generations.push((selected.as_deref() == Some(name), path));
    }
    // Keep the current generation and pointer until all old data is removed.
    generations.sort_by_key(|(current, _)| *current);
    for (_, path) in generations {
        check_allowed()?;
        ensure_directory(&parent)?;
        ensure_directory(&path)?;
        for name in names {
            let file = path.join(name);
            match fs::symlink_metadata(&file) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && !is_reparse(&metadata),
                        "Unsafe cached file"
                    );
                    fs::remove_file(file)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Fails safely if unexpected content appeared; never recurse.
        fs::remove_dir(path)?;
    }
    if pointer_exists {
        check_allowed()?;
        ensure_directory(&parent)?;
        let metadata = fs::symlink_metadata(&pointer)?;
        ensure!(
            metadata.is_file() && !is_reparse(&metadata),
            "Unsafe current package pointer"
        );
        fs::remove_file(pointer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn pe(machine: u16, hybrid: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 1024];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 96;
        bytes[96..100].copy_from_slice(b"PE\0\0");
        bytes[100..102].copy_from_slice(&machine.to_le_bytes());
        bytes[102] = 1;
        bytes[116] = 240;
        bytes[118..120].copy_from_slice(&0x2002u16.to_le_bytes());
        bytes[120..122].copy_from_slice(&0x20bu16.to_le_bytes());
        if hybrid {
            bytes[228..232].copy_from_slice(&16u32.to_le_bytes());
            bytes[312..316].copy_from_slice(&0x1000u32.to_le_bytes());
            bytes[316..320].copy_from_slice(&208u32.to_le_bytes());
            bytes[372..376].copy_from_slice(&0x1000u32.to_le_bytes());
            bytes[376..380].copy_from_slice(&512u32.to_le_bytes());
            bytes[380..384].copy_from_slice(&512u32.to_le_bytes());
            bytes[512..516].copy_from_slice(&208u32.to_le_bytes());
            bytes[712..720].copy_from_slice(&0x1800_1000u64.to_le_bytes());
        }
        bytes
    }

    fn fixture(tag: &str, filename: &str, dll: &[u8]) -> (Artifact, Vec<u8>) {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(filename, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(dll).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        (
            Artifact {
                tag: tag.into(),
                url: String::new(),
                size: bytes.len() as u64,
                sha256: sha256(&bytes),
            },
            bytes,
        )
    }

    #[test]
    fn wrong_arch_wine_or_unexpected_path_is_rejected() {
        let c = Component::Box64Ec;
        let root = tempfile::tempdir().unwrap();
        let mut wine = pe(windows_pe::X64, true);
        wine[64..80].copy_from_slice(b"Wine builtin DLL");
        for (name, dll) in [
            (c.entry(), pe(windows_pe::X64, false)),
            (c.entry(), pe(windows_pe::ARM64, false)),
            (c.entry(), wine),
            ("../box64ec.dll", pe(windows_pe::X64, true)),
        ] {
            let (artifact, archive) = fixture("v1.2.3", name, &dll);
            assert!(prepare(root.path(), c, &artifact, &archive, || false).is_err());
            assert!(read_current(root.path(), c).unwrap().is_none());
        }
        let (mut artifact, archive) = fixture("v1.2.3", c.entry(), &pe(windows_pe::X64, true));
        artifact.sha256 = "0".repeat(64);
        assert!(prepare(root.path(), c, &artifact, &archive, || false).is_err());
    }

    #[test]
    fn cache_repair_and_cancel_preserve_selection_then_safe_removal() {
        let c = Component::Box64Ec;
        let root = tempfile::tempdir().unwrap();
        let (asset, bytes) = fixture("v1.2.3", c.entry(), &pe(windows_pe::X64, true));
        let first = prepare(root.path(), c, &asset, &bytes, || false).unwrap();
        assert_eq!(
            read_current(root.path(), c).unwrap().unwrap().directory,
            first.directory
        );
        let (next, next_bytes) = fixture("v1.2.4", c.entry(), &pe(windows_pe::X64, true));
        let counter = AtomicUsize::new(0);
        assert!(
            prepare(root.path(), c, &next, &next_bytes, || counter
                .fetch_add(1, Ordering::Relaxed)
                >= 3)
            .is_err()
        );
        assert_eq!(
            read_current(root.path(), c).unwrap().unwrap().directory,
            first.directory
        );
        fs::write(first.directory.join(c.entry()), b"damaged").unwrap();
        assert!(read_current(root.path(), c).is_err());
        let repaired = prepare(root.path(), c, &asset, &bytes, || false).unwrap();
        assert_ne!(first.directory, repaired.directory);
        assert!(first.directory.is_dir());
        let unmanaged = repaired.directory.join("user-data.txt");
        fs::write(&unmanaged, b"keep").unwrap();
        assert!(remove_cached(root.path(), c, || Ok(())).is_err());
        assert_eq!(fs::read(&unmanaged).unwrap(), b"keep");
        assert!(read_current(root.path(), c).unwrap().is_some());
        fs::remove_file(unmanaged).unwrap();
        assert!(remove_cached(root.path(), c, || anyhow::bail!("configured")).is_err());
        assert!(read_current(root.path(), c).unwrap().is_some());
        remove_cached(root.path(), c, || Ok(())).unwrap();
        assert!(read_current(root.path(), c).unwrap().is_none());
        assert!(!first.directory.exists() && !repaired.directory.exists());
    }
}
