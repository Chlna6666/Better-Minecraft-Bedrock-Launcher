//! The BLoader updater contract is a bounded Zstandard frame containing a
//! versioned header, JSON manifest and two native PE files. No ZIP extraction,
//! paths or executable code are interpreted during validation.
use crate::utils::windows_pe;
use anyhow::{Context, Result, ensure};
use pelite::pe64::{Pe, PeFile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, Cursor, Read, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"BLOADER1";
pub(super) const MAX_ASSET: u64 = 16 * 1024 * 1024;
const MAX_BINARY: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_DECODED: u64 = MAX_BINARY * 2 + MAX_MANIFEST as u64 + 12;
const DLL: &str = "BLoader.dll";
const LOGGER: &str = "BLoaderCrashLogger.exe";
const RELEASE_BASE: &str = "https://github.com/Chlna6666/BLoader/releases/download";
const LEGACY_VERSION: &str = "0.2.136";
// Exact pair distributed by BMCBL 0.3.0. Hashes only, never embedded payloads.
const LEGACY_DLL_SHA: &str = "a976fb1dce8324ad64134d8ba3b0e0931e3363a5b856409c6d9d7a2408b3f005";
const LEGACY_LOGGER_SHA: &str = "f7e42349efe8127405c16db7da41a4e1c4f8d0392c192449a3bd310ceea0924b";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Architecture {
    X64,
    Arm64,
}

impl Architecture {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "arm64",
        }
    }

    const fn machine(self) -> u16 {
        match self {
            Self::X64 => windows_pe::X64,
            Self::Arm64 => windows_pe::ARM64,
        }
    }

    const fn target(self) -> &'static str {
        match self {
            Self::X64 => "x86_64-pc-windows-msvc",
            Self::Arm64 => "aarch64-pc-windows-msvc",
        }
    }

    pub(crate) fn of_game(path: &Path) -> Result<Self> {
        let image = windows_pe::inspect_path(path).context("Invalid game executable")?;
        ensure!(
            !image.dll && !image.hybrid,
            "Hybrid or non-executable game images are not supported"
        );
        match image.machine {
            windows_pe::X64 => Ok(Self::X64),
            windows_pe::ARM64 => Ok(Self::Arm64),
            _ => anyhow::bail!("BLoader does not support this game architecture"),
        }
    }

    fn filename(self, version: &str) -> String {
        format!("BLoader-v{version}.windows.{}.zst", self.label())
    }
}

fn version(value: &str) -> Result<semver::Version> {
    ensure!(value.len() <= 32, "Invalid BLoader version");
    let v = semver::Version::parse(value)?;
    ensure!(
        v.pre.is_empty()
            && v.build.is_empty()
            && v.to_string() == value
            && v >= semver::Version::new(0, 2, 136)
            && [v.major, v.minor, v.patch]
                .into_iter()
                .all(|part| part <= u16::MAX as u64),
        "Unsupported BLoader release version"
    );
    Ok(v)
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Artifact {
    pub version: String,
    pub architecture: Architecture,
    pub size: u64,
    pub sha256: String,
}

impl Artifact {
    fn validate(&self, arch: Architecture) -> Result<()> {
        version(&self.version)?;
        ensure!(self.architecture == arch, "BLoader architecture mismatch");
        ensure!(
            (1..=MAX_ASSET).contains(&self.size) && valid_sha(&self.sha256),
            "Invalid BLoader release digest or size"
        );
        Ok(())
    }

    pub(super) fn url(&self) -> String {
        format!(
            "{RELEASE_BASE}/v{}/{}",
            self.version,
            self.architecture.filename(&self.version)
        )
    }

    pub(super) fn verify_archive(&self, data: &[u8]) -> Result<()> {
        ensure!(
            data.len() as u64 == self.size && sha(data) == self.sha256,
            "BLoader download SHA-256 or size mismatch"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
pub(super) struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}
#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

pub(super) fn select_release(release: Release, arch: Architecture) -> Result<Artifact> {
    ensure!(
        !release.draft && !release.prerelease,
        "BLoader release is not stable"
    );
    let release_version = release
        .tag_name
        .strip_prefix('v')
        .context("Invalid BLoader release tag")?;
    version(release_version)?;
    let expected = arch.filename(release_version);
    let mut matches = release
        .assets
        .into_iter()
        .filter(|asset| asset.name == expected);
    let asset = matches
        .next()
        .context("BLoader architecture-specific ZST is not published yet")?;
    ensure!(matches.next().is_none(), "Ambiguous BLoader release asset");
    let digest = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .context("Official BLoader release has no SHA-256")?;
    let artifact = Artifact {
        version: release_version.to_owned(),
        architecture: arch,
        size: asset.size,
        sha256: digest.to_owned(),
    };
    artifact.validate(arch)?;
    ensure!(
        asset.browser_download_url == artifact.url(),
        "Unexpected BLoader download URL"
    );
    Ok(artifact)
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    version: String,
    target: String,
    files: ManifestFiles,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFiles {
    #[serde(rename = "BLoader.dll")]
    dll: ManifestFile,
    #[serde(rename = "BLoaderCrashLogger.exe")]
    logger: ManifestFile,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    size: u64,
    sha256: String,
}

pub(super) fn file_version(bytes: &[u8]) -> Option<String> {
    let pe = PeFile::from_bytes(bytes).ok()?;
    let resource = pe.resources().ok()?;
    let version = resource.version_info().ok()?;
    let fixed = version.fixed()?;
    Some(fixed.dwFileVersion.to_string())
}

fn verify_image(bytes: &[u8], arch: Architecture, dll: bool, release: &str) -> Result<()> {
    let image = windows_pe::inspect_bytes(bytes)?;
    ensure!(
        image.machine == arch.machine() && image.dll == dll && !image.hybrid,
        "BLoader PE architecture or image type mismatch"
    );
    let expected = format!("{release}.0");
    ensure!(
        file_version(bytes).as_deref() == Some(expected.as_str()),
        "BLoader PE FileVersion does not match release"
    );
    Ok(())
}

#[derive(Debug)]
pub(crate) struct Payload {
    pub version: String,
    pub architecture: Architecture,
    pub dll: Vec<u8>,
    pub logger: Vec<u8>,
}

fn read_binary(
    input: &mut impl Read,
    entry: ManifestFile,
    arch: Architecture,
    dll: bool,
    release: &str,
) -> Result<Vec<u8>> {
    ensure!(
        (1..=MAX_BINARY).contains(&entry.size) && valid_sha(&entry.sha256),
        "Invalid BLoader manifest file record"
    );
    let mut bytes = vec![0u8; entry.size as usize];
    input.read_exact(&mut bytes)?;
    ensure!(
        sha(&bytes) == entry.sha256,
        "BLoader manifest file SHA-256 mismatch"
    );
    verify_image(&bytes, arch, dll, release)?;
    Ok(bytes)
}

pub(super) fn decode(artifact: &Artifact, archive: &[u8]) -> Result<Payload> {
    artifact.validate(artifact.architecture)?;
    artifact.verify_archive(archive)?;
    // Single frame with complete validation, a bounded decoder and no trailing
    // bytes. The manifest is read before allocation of either PE.
    let mut decoder = zstd::stream::read::Decoder::new(Cursor::new(archive))?.single_frame();
    decoder.window_log_max(26)?;
    let mut input = (&mut decoder).take(MAX_DECODED + 1);
    let mut header = [0u8; 12];
    input.read_exact(&mut header)?;
    ensure!(&header[..8] == MAGIC, "Invalid BLoader archive magic");
    let size = u32::from_le_bytes(header[8..].try_into()?) as usize;
    ensure!(
        (1..=MAX_MANIFEST).contains(&size),
        "Invalid BLoader manifest size"
    );
    let mut bytes = vec![0u8; size];
    input.read_exact(&mut bytes)?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest.name == "BLoader"
            && manifest.version == artifact.version
            && manifest.target == artifact.architecture.target(),
        "BLoader manifest identity, version or architecture mismatch"
    );
    let dll = read_binary(
        &mut input,
        manifest.files.dll,
        artifact.architecture,
        true,
        &artifact.version,
    )?;
    let logger = read_binary(
        &mut input,
        manifest.files.logger,
        artifact.architecture,
        false,
        &artifact.version,
    )?;
    let mut extra = [0u8; 1];
    ensure!(
        input.read(&mut extra)? == 0,
        "Unexpected trailing decoded BLoader data"
    );
    drop(input);
    decoder.finish_frame()?;
    ensure!(
        decoder.finish().fill_buf()?.is_empty(),
        "Unexpected trailing compressed BLoader data"
    );
    Ok(Payload {
        version: artifact.version.clone(),
        architecture: artifact.architecture,
        dll,
        logger,
    })
}

fn reparse(metadata: &fs::Metadata) -> bool {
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

fn safe_dir(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    ensure!(m.is_dir() && !reparse(&m), "Unsafe BLoader cache directory");
    Ok(())
}
fn cache_directory(root: &Path, arch: Architecture, create: bool) -> Result<PathBuf> {
    if create {
        fs::create_dir_all(root)?;
    }
    safe_dir(root)?;
    let mut path = root.to_owned();
    for name in ["bloader", arch.label()] {
        path.push(name);
        if create {
            match fs::create_dir(&path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
        }
        safe_dir(&path)?;
    }
    Ok(path)
}

fn regular_file(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(m.is_file() && !reparse(&m), "Unsafe BLoader file");
            Ok(Some(m))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn bytes_from(path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = regular_file(path)?.context("BLoader file missing")?;
    ensure!(metadata.len() <= max, "BLoader file exceeds size limit");
    let file = File::open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && !reparse(&m) && m.len() <= max,
        "Unsafe or oversized BLoader file"
    );
    let mut bytes = Vec::with_capacity(m.len() as usize);
    file.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max, "BLoader file exceeds size limit");
    Ok(bytes)
}

const CACHE_MAGIC: &[u8; 8] = b"BLCACHE1";
const CACHE_CURRENT: &str = "current.bundle";
const CACHE_MARKER: &str = "migration.state";
const CACHE_METADATA_MAX: u64 = 4096;
const CACHE_BUNDLE_MAX: u64 = 12 + CACHE_METADATA_MAX + MAX_BINARY * 2;
const CACHE_LOCK: &str = "cache.lock";
const LEGACY_POINTERS: [&str; 2] = ["current.json", "previous.json"];

#[derive(Debug)]
pub(super) struct Cached {
    /// A previously embedded, exact known pair has no remote artifact digest.
    pub artifact: Option<Artifact>,
    pub payload: Payload,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
enum CacheHeader {
    Remote { artifact: Artifact },
    Legacy {
        version: String,
        architecture: Architecture,
        dll_size: u64,
        logger_size: u64,
    },
}

fn cache_name(artifact: &Artifact) -> String {
    format!("{}-{}.zst", artifact.version, artifact.sha256)
}

fn cache_envelope(header: CacheHeader, body: &[&[u8]]) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(&header)?;
    ensure!(
        (1..=CACHE_METADATA_MAX).contains(&(json.len() as u64)),
        "BLoader cache metadata exceeds limit"
    );
    let size = body.iter().try_fold(12 + json.len(), |n, chunk| {
        n.checked_add(chunk.len()).context("BLoader cache size overflow")
    })?;
    ensure!(size as u64 <= CACHE_BUNDLE_MAX, "BLoader cache exceeds limit");
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(CACHE_MAGIC);
    bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&json);
    for chunk in body {
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

fn remote_envelope(artifact: &Artifact, archive: &[u8]) -> Result<Vec<u8>> {
    cache_envelope(CacheHeader::Remote { artifact: artifact.clone() }, &[archive])
}

fn legacy_envelope(payload: &Payload) -> Result<Vec<u8>> {
    cache_envelope(CacheHeader::Legacy {
        version: payload.version.clone(),
        architecture: payload.architecture,
        dll_size: payload.dll.len() as u64,
        logger_size: payload.logger.len() as u64,
    }, &[&payload.dll, &payload.logger])
}

fn decode_current(bytes: &[u8], arch: Architecture) -> Result<Cached> {
    ensure!(bytes.len() >= 12 && bytes.len() as u64 <= CACHE_BUNDLE_MAX
        && &bytes[..8] == CACHE_MAGIC, "Invalid BLoader cache header");
    let metadata = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(
        (1..=CACHE_METADATA_MAX).contains(&(metadata as u64)) && 12 + metadata <= bytes.len(),
        "Invalid BLoader cache metadata length"
    );
    let header: CacheHeader = serde_json::from_slice(&bytes[12..12 + metadata])?;
    let body = &bytes[12 + metadata..];
    match header {
        CacheHeader::Remote { artifact } => {
            artifact.validate(arch)?;
            let payload = decode(&artifact, body)?;
            Ok(Cached { artifact: Some(artifact), payload })
        }
        CacheHeader::Legacy { version, architecture, dll_size, logger_size } => {
            ensure!(architecture == arch && arch == Architecture::X64 && version == LEGACY_VERSION,
                "Invalid BLoader legacy cache identity");
            ensure!((1..=MAX_BINARY).contains(&dll_size)
                && (1..=MAX_BINARY).contains(&logger_size)
                && dll_size + logger_size == body.len() as u64,
                "Invalid BLoader legacy cache payload lengths");
            let (dll, logger) = body.split_at(dll_size as usize);
            let payload = verified_legacy(dll.to_vec(), logger.to_vec(), arch)?;
            Ok(Cached { artifact: None, payload })
        }
    }
}

fn read_current(dir: &Path, arch: Architecture) -> Result<Cached> {
    decode_current(&bytes_from(&dir.join(CACHE_CURRENT), CACHE_BUNDLE_MAX)?, arch)
}

/// Read-only cache inspection. Never searches the game installation, a legacy
/// pointer, another architecture, or a previous package after migration.
pub(super) fn cached(root: &Path, arch: Architecture) -> Result<Cached> {
    let dir = cache_directory(root, arch, false)?;
    read_current(&dir, arch)
}

fn stage(parent: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn persist(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    file.persist(path)
        .map_err(|error| anyhow::anyhow!(error.error))?;
    Ok(())
}

/// Serialize all cache writers across launcher processes. The empty lock
/// file is not a package; do not truncate, replace or remove it.
fn cache_lock(dir: &Path) -> Result<File> {
    let path = dir.join(CACHE_LOCK);
    if let Some(meta) = regular_file(&path)? {
        ensure!(meta.len() == 0, "Unexpected BLoader cache lock contents");
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // No DELETE sharing, and do not follow a raced reparse point.
        options.share_mode(3).custom_flags(0x0020_0000);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && !reparse(&meta) && meta.len() == 0,
        "Unsafe BLoader cache lock");
    file.try_lock().map_err(|error| anyhow::anyhow!("BLoader cache is busy: {error}"))?;
    Ok(file)
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true), // Even an invalid prior pointer prevents legacy fallback.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// This marker is monotonic for local migration. Its existence alone blocks
/// legacy discovery, even if damaged. No version is trusted from it.
fn mark_migrated(dir: &Path) -> Result<()> {
    let path = dir.join(CACHE_MARKER);
    if present(&path)? {
        return Ok(());
    }
    let mut marker = OpenOptions::new().write(true).create_new(true).open(path)?;
    marker.write_all(b"BLOADER-CURRENT-1\n")?;
    marker.sync_all()?;
    Ok(())
}

fn read_old_current(dir: &Path, arch: Architecture) -> Result<(Artifact, Vec<u8>)> {
    let artifact: Artifact = serde_json::from_slice(&bytes_from(&dir.join("current.json"), CACHE_METADATA_MAX)?)?;
    artifact.validate(arch)?;
    let archive = bytes_from(&dir.join(cache_name(&artifact)), MAX_ASSET)?;
    decode(&artifact, &archive)?;
    Ok((artifact, archive))
}

fn commit_bundle(dir: &Path, bytes: &[u8], cancelled: impl Fn() -> bool) -> Result<()> {
    let destination = dir.join(CACHE_CURRENT);
    regular_file(&destination)?;
    let candidate = stage(dir, bytes)?;
    ensure!(!cancelled(), "Cancelled");
    // Marker first: a process interruption between these operations may
    // require an official repair, but cannot re-enable legacy discovery.
    mark_migrated(dir)?;
    ensure!(!cancelled(), "Cancelled");
    persist(candidate, &destination)
}

/// Old file names are only accepted as ownership evidence if the canonical
/// version, claimed digest, bounded archive and both PE files all validate.
fn old_archive_artifact(path: &Path, arch: Architecture) -> Result<Artifact> {
    let name = path.file_name().and_then(|name| name.to_str()).context("Invalid old cache name")?;
    let (release, digest) = name.strip_suffix(".zst").and_then(|name| name.split_once('-'))
        .context("Not an old BLoader cache archive")?;
    let size = regular_file(path)?.context("Old BLoader archive missing")?.len();
    let artifact = Artifact { version: release.to_string(), architecture: arch, size, sha256: digest.to_string() };
    artifact.validate(arch)?;
    ensure!(cache_name(&artifact) == name, "Noncanonical old BLoader filename");
    let bytes = bytes_from(path, MAX_ASSET)?;
    decode(&artifact, &bytes)?;
    Ok(artifact)
}

fn remove_verified_file(path: &Path, max: u64, digest: &str) -> Result<()> {
    // Do not remove unknown/replaced files. Read the exact bytes immediately
    // before deletion (and skip any sharing violations rather than force).
    let bytes = bytes_from(path, max)?;
    ensure!(sha(&bytes) == digest, "Old BLoader cache changed during cleanup");
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Refuse files still opened by another program; no forced removal.
        let handle = OpenOptions::new().read(true).share_mode(0).custom_flags(0x0020_0000).open(path)?;
        let metadata = handle.metadata()?;
        ensure!(metadata.is_file() && !reparse(&metadata) && metadata.len() == bytes.len() as u64,
            "Old BLoader cache changed during cleanup");
        drop(handle);
    }
    fs::remove_file(path)?;
    Ok(())
}

/// Called only once a valid authoritative bundle exists, under the writer
/// lock. Invalid/reparse files and unrelated names remain untouched.
fn cleanup_old_archives(dir: &Path, arch: Architecture) {
    // Validate both old pointer and referenced archive before removing it.
    let mut protected = std::collections::HashSet::new();
    for name in LEGACY_POINTERS {
        let path = dir.join(name);
        let Ok(bytes) = bytes_from(&path, CACHE_METADATA_MAX) else { continue; };
        let Ok(artifact) = serde_json::from_slice::<Artifact>(&bytes) else { continue; };
        if artifact.validate(arch).is_err() { continue; }
        let archive_name = cache_name(&artifact);
        if !old_archive_artifact(&dir.join(&archive_name), arch).is_ok_and(|validated|
            validated.sha256 == artifact.sha256 && validated.size == artifact.size)
        {
            protected.insert(archive_name);
            continue;
        }
        if let Err(error) = remove_verified_file(&path, CACHE_METADATA_MAX, &sha(&bytes)) {
            protected.insert(archive_name);
            tracing::debug!(%error, "Skipped occupied or changed BLoader legacy metadata");
        }
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten().take(512) {
        let path = entry.path();
        // old_archive_artifact refuses noncanonical names before decoding.
        if let Ok(artifact) = old_archive_artifact(&path, arch)
            && !protected.contains(&cache_name(&artifact))
            && let Err(error) = remove_verified_file(&path, MAX_ASSET, &artifact.sha256)
        {
            tracing::debug!(%error, "Skipped occupied or changed BLoader legacy archive");
        }
    }
}

/// Called by preparation on the background worker. Previous pointers never
/// supply a payload. Only a verified old current or a pristine cache's exact
/// historical embedded pair can be installed locally, once per architecture.
/// A query without evidence does not consume that migration opportunity.
pub(super) fn migrate_cache(
    root: &Path, arch: Architecture, legacy_game_dir: Option<&Path>,
) -> Result<Option<Cached>> {
    let dir = cache_directory(root, arch, true)?;
    let _writer = cache_lock(&dir)?;
    if present(&dir.join(CACHE_CURRENT))? {
        mark_migrated(&dir)?;
        let current = read_current(&dir, arch)?;
        cleanup_old_archives(&dir, arch);
        return Ok(Some(current));
    }
    if present(&dir.join(CACHE_MARKER))? {
        return Ok(None);
    }
    if present(&dir.join("current.json"))? {
        // A damaged old current is never recovered from previous.
        let old = read_old_current(&dir, arch);
        mark_migrated(&dir)?;
        let (artifact, archive) = old?;
        let bytes = remote_envelope(&artifact, &archive)?;
        let current = decode_current(&bytes, arch)?;
        commit_bundle(&dir, &bytes, || false)?;
        cleanup_old_archives(&dir, arch);
        return Ok(Some(current));
    }
    if present(&dir.join("previous.json"))? {
        mark_migrated(&dir)?;
        return Ok(None);
    }
    // Old orphan archives, or unknown history-like artifacts, are evidence
    // that this mutable cache is not pristine. Never rediscover a legacy
    // per-instance pair on their account.
    let mut prior_archive = false;
    for (index, entry) in fs::read_dir(&dir)?.enumerate() {
        if index >= 512 { prior_archive = true; break; }
        let name = entry?.file_name();
        prior_archive |= name.to_str().and_then(|name| name.strip_suffix(".zst"))
            .and_then(|name| name.split_once('-'))
            .is_some_and(|(release, digest)| version(release).is_ok() && valid_sha(digest));
        if prior_archive { break; }
    }
    if prior_archive {
        mark_migrated(&dir)?;
        return Ok(None);
    }
    let Some(legacy_game_dir) = legacy_game_dir else { return Ok(None); };
    let Ok(payload) = legacy(legacy_game_dir, arch) else { return Ok(None); };
    let bytes = legacy_envelope(&payload)?;
    let current = decode_current(&bytes, arch)?;
    commit_bundle(&dir, &bytes, || false)?;
    Ok(Some(current))
}

pub(super) fn publish_cache(
    root: &Path,
    artifact: &Artifact,
    archive: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Payload> {
    let payload = decode(artifact, archive)?;
    ensure!(!cancelled(), "Cancelled");
    let dir = cache_directory(root, artifact.architecture, true)?;
    let _writer = cache_lock(&dir)?;
    if let Ok(existing) = read_current(&dir, artifact.architecture) {
        ensure!(version(&existing.payload.version)? <= version(&artifact.version)?,
            "Refusing BLoader downgrade");
        if existing.artifact.as_ref().is_some_and(|old| old.sha256 == artifact.sha256) {
            mark_migrated(&dir)?;
            cleanup_old_archives(&dir, artifact.architecture);
            return Ok(payload);
        }
    }
    // Check a valid pre-migration current under the same lock if a caller
    // reaches publish directly. Corrupt metadata never establishes a version.
    if !present(&dir.join(CACHE_CURRENT))? && !present(&dir.join(CACHE_MARKER))?
        && let Ok((old, _)) = read_old_current(&dir, artifact.architecture)
    {
        ensure!(version(&old.version)? <= version(&artifact.version)?, "Refusing BLoader downgrade");
    }
    let bytes = remote_envelope(artifact, archive)?;
    commit_bundle(&dir, &bytes, cancelled)?;
    cleanup_old_archives(&dir, artifact.architecture);
    Ok(payload)
}

pub(super) fn legacy(directory: &Path, arch: Architecture) -> Result<Payload> {
    ensure!(
        arch == Architecture::X64,
        "No trusted legacy payload for this architecture"
    );
    let dll = bytes_from(&directory.join(DLL), MAX_BINARY)?;
    let logger = bytes_from(&directory.join(LOGGER), MAX_BINARY)?;
    verified_legacy(dll, logger, arch)
}

fn verified_legacy(dll: Vec<u8>, logger: Vec<u8>, arch: Architecture) -> Result<Payload> {
    ensure!(arch == Architecture::X64, "No trusted legacy payload for this architecture");
    ensure!(
        sha(&dll) == LEGACY_DLL_SHA && sha(&logger) == LEGACY_LOGGER_SHA,
        "Legacy loader does not match the known embedded pair"
    );
    verify_image(&dll, arch, true, LEGACY_VERSION)?;
    verify_image(&logger, arch, false, LEGACY_VERSION)?;
    Ok(Payload {
        version: LEGACY_VERSION.into(),
        architecture: arch,
        dll,
        logger,
    })
}

fn writable(path: &Path) -> Result<()> {
    #[cfg(windows)]
    if let Some(metadata) = regular_file(path)? {
        let mut perms = metadata.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

struct InstallFile {
    path: PathBuf,
    backup: Option<tempfile::NamedTempFile>,
    replacement: tempfile::NamedTempFile,
    permissions: Option<fs::Permissions>,
}

/// Stage and validate the pair before replacing either DLL or logger. Return an
/// error without patching the game EXE if any deployment or rollback fails.
pub(super) fn deploy(game: &Path, payload: &Payload) -> Result<()> {
    ensure!(
        Architecture::of_game(game)? == payload.architecture,
        "Game architecture changed during loader preparation"
    );
    verify_image(&payload.dll, payload.architecture, true, &payload.version)?;
    verify_image(
        &payload.logger,
        payload.architecture,
        false,
        &payload.version,
    )?;
    let parent = game.parent().context("Invalid game directory")?;
    let mut updates = Vec::new();
    for (name, data) in [
        (DLL, payload.dll.as_slice()),
        (LOGGER, payload.logger.as_slice()),
    ] {
        let path = parent.join(name);
        let metadata = regular_file(&path)?;
        let previous = metadata
            .as_ref()
            .map(|_| bytes_from(&path, MAX_BINARY))
            .transpose()?;
        // Hash/byte identity, not PE FileVersion: same-version rebuilds
        // and damaged files must be replaced.
        if previous.as_deref() == Some(data) {
            continue;
        }
        let backup = previous
            .as_deref()
            .map(|bytes| stage(parent, bytes))
            .transpose()?;
        let replacement = stage(parent, data)?;
        updates.push(InstallFile {
            path,
            backup,
            replacement,
            permissions: metadata.map(|m| m.permissions()),
        });
    }
    // Check the target again immediately before modifying any selected file.
    ensure!(
        Architecture::of_game(game)? == payload.architecture,
        "Game architecture changed during loader preparation"
    );
    let mut installed: Vec<(
        PathBuf,
        Option<tempfile::NamedTempFile>,
        Option<fs::Permissions>,
    )> = Vec::new();
    for update in updates {
        let InstallFile {
            path,
            backup,
            replacement,
            permissions,
        } = update;
        let result = writable(&path).and_then(|_| persist(replacement, &path));
        if let Err(error) = result {
            if let Some(perms) = permissions {
                let _ = fs::set_permissions(&path, perms);
            }
            for (previous, backup, permissions) in installed.into_iter().rev() {
                let result = match backup {
                    Some(backup) => writable(&previous).and_then(|_| persist(backup, &previous)),
                    None => fs::remove_file(&previous).map_err(Into::into),
                };
                result.context("Failed to roll back previous BLoader file")?;
                if let Some(perms) = permissions {
                    fs::set_permissions(&previous, perms)?;
                }
            }
            return Err(error.context("Failed to deploy BLoader; game not launched"));
        }
        installed.push((path, backup, permissions));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn release_matches_exact_target_asset_and_digest() {
        let arch = Architecture::Arm64;
        let name = arch.filename("0.2.136");
        let url = format!("{RELEASE_BASE}/v0.2.136/{name}");
        let asset = json!({"name":name,"browser_download_url":url,"size":10,"digest":format!("sha256:{}","a".repeat(64))});
        let release = |assets| {
            serde_json::from_value(
                json!({"tag_name":"v0.2.136","draft":false,"prerelease":false,"assets":assets}),
            )
            .unwrap()
        };
        assert!(select_release(release(vec![asset.clone()]), arch).is_ok());
        assert!(select_release(release(vec![asset.clone()]), Architecture::X64).is_err());
        assert!(select_release(release(vec![asset.clone(), asset]), arch).is_err());
        let old = json!({"name":"BLoader-0.2.136-windows-x64.zip","browser_download_url":"https://github.com/Chlna6666/BLoader/releases/download/v0.2.136/BLoader-0.2.136-windows-x64.zip","size":10,"digest":format!("sha256:{}","a".repeat(64))});
        assert!(select_release(release(vec![old]), Architecture::X64).is_err());
    }

    #[test]
    fn empty_probe_does_not_consume_migration_and_old_history_does() {
        let root = tempfile::tempdir().unwrap();
        let arch = Architecture::X64;
        assert!(migrate_cache(root.path(), arch, None).unwrap().is_none());
        let dir = cache_directory(root.path(), arch, false).unwrap();
        assert!(!dir.join(CACHE_MARKER).exists());
        let game = tempfile::tempdir().unwrap();
        assert!(migrate_cache(root.path(), arch, Some(game.path())).unwrap().is_none());
        assert!(!dir.join(CACHE_MARKER).exists());
        fs::write(dir.join("previous.json"), b"not a verified pointer").unwrap();
        assert!(migrate_cache(root.path(), arch, Some(game.path())).unwrap().is_none());
        assert!(dir.join(CACHE_MARKER).is_file());
        assert!(dir.join("previous.json").is_file()); // not verified: keep
        fs::remove_file(dir.join("previous.json")).unwrap();
        assert!(migrate_cache(root.path(), arch, Some(game.path())).unwrap().is_none());
        assert!(!dir.join(CACHE_CURRENT).exists());
    }

    #[test]
    fn corrupted_current_never_reads_old_pointer_and_marks_migration() {
        let root = tempfile::tempdir().unwrap();
        let arch = Architecture::X64;
        let dir = cache_directory(root.path(), arch, true).unwrap();
        fs::write(dir.join(CACHE_CURRENT), b"damaged").unwrap();
        fs::write(dir.join("current.json"), b"unknown").unwrap();
        assert!(cached(root.path(), arch).is_err());
        assert!(migrate_cache(root.path(), arch, None).is_err());
        assert!(dir.join(CACHE_MARKER).is_file());
        assert_eq!(fs::read(dir.join("current.json")).unwrap(), b"unknown");
    }

    #[test]
    fn exclusive_writer_lease_and_cancelled_commit_preserve_current() {
        let root = tempfile::tempdir().unwrap();
        let arch = Architecture::Arm64;
        let dir = cache_directory(root.path(), arch, true).unwrap();
        let guard = cache_lock(&dir).unwrap();
        assert!(cache_lock(&dir).is_err());
        drop(guard);
        let _guard = cache_lock(&dir).unwrap();
        fs::write(dir.join(CACHE_CURRENT), b"old bytes").unwrap();
        assert!(commit_bundle(&dir, b"new bytes", || true).is_err());
        assert_eq!(fs::read(dir.join(CACHE_CURRENT)).unwrap(), b"old bytes");
    }

    #[test]
    fn decoder_rejects_zip_wrong_digest_and_bad_magic() {
        for bytes in [
            b"PK\x03\x04".to_vec(),
            zstd::encode_all(&b"BAD MAGIC"[..], 1).unwrap(),
        ] {
            let artifact = Artifact {
                version: "0.2.136".into(),
                architecture: Architecture::X64,
                size: bytes.len() as u64,
                sha256: sha(&bytes),
            };
            assert!(decode(&artifact, &bytes).is_err());
            let artifact = Artifact {
                sha256: "0".repeat(64),
                ..artifact
            };
            assert!(decode(&artifact, &bytes).is_err());
        }
    }
}
