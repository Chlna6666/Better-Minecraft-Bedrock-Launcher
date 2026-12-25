//! Stream to private temporary files. Never follow a link or unpack provider data.
use super::{Failure, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek},
    path::Path,
    time::SystemTime,
};
#[cfg(test)]
use tempfile::NamedTempFile;
#[cfg(test)]
use zip::write::SimpleFileOptions;

const MAX_FILES: usize = 100_000;
const MAX_LEVEL: u64 = 16 * 1024 * 1024;
const MAX_POINTER: u64 = 128;
const MAX_CONTENT: u64 = 16 * 1024 * 1024 * 1024;
pub(super) const MAX_ARCHIVE: u64 = MAX_CONTENT + 256 * 1024 * 1024;

pub(in crate::core::minecraft) fn link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

pub(in crate::core::minecraft) fn directories(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(Failure::UnsafePath);
    }
    for ancestor in path.ancestors() {
        let m = fs::symlink_metadata(ancestor)?;
        if !m.is_dir() || link(&m) {
            return Err(Failure::UnsafePath);
        }
    }
    Ok(())
}

pub(super) fn check_folder(path: &Path) -> Result<()> {
    directories(path)?;
    if path
        .components()
        .any(|s| s.as_os_str().eq_ignore_ascii_case("minecraftWorlds"))
    {
        return Err(Failure::UnsafePath);
    }
    Ok(())
}

pub(in crate::core::minecraft) fn check_file(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || link(&m) {
        return Err(Failure::UnsafePath);
    }
    Ok(())
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Check the opened file's link count using a borrowed, live Windows handle"
)]
pub(in crate::core::minecraft) fn one_link(file: &File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the caller owns the file and info is writable for the duration of the call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| Failure::Storage)?;
    Ok(info.nNumberOfLinks == 1)
}

#[cfg(unix)]
pub(in crate::core::minecraft) fn one_link(file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

pub(in crate::core::minecraft) fn regular_file(path: &Path) -> Result<File> {
    check_file(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the reparse point itself, deny writes and deletion while reading.
        options.custom_flags(0x0020_0000).share_mode(1);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || link(&meta) || !one_link(&file)? {
        return Err(Failure::UnsafePath);
    }
    Ok(file)
}

pub(in crate::core::minecraft) fn safe_path(name: &str) -> Result<()> {
    if name.len() > 1024 || name.split('/').count() > 48 {
        return Err(Failure::Limit);
    }
    for segment in name.split('/') {
        let stem = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        if segment.is_empty()
            || segment.ends_with([' ', '.'])
            || segment.len() > 255
            || segment.contains(['\\', ':', '<', '>', '|', '"', '?', '*'])
            || segment.chars().any(char::is_control)
            || matches!(
                stem.as_str(),
                "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|s| {
                stem.strip_prefix(s).is_some_and(|end| {
                    end.chars().count() == 1 && end.chars().all(char::is_numeric)
                })
            })
        {
            return Err(Failure::UnsafePath);
        }
    }
    Ok(())
}

pub(super) type Inventory = BTreeMap<String, (u64, SystemTime)>;

pub(super) fn inventory(world: &Path) -> Result<Inventory> {
    let mut files = Inventory::new();
    let mut names = HashSet::new();
    let mut bytes = 0_u64;
    for entry in walkdir::WalkDir::new(world)
        .follow_root_links(false)
        .min_depth(1)
    {
        let entry = entry.map_err(|_| Failure::Storage)?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if link(&metadata) || !(metadata.is_dir() || metadata.is_file()) {
            return Err(Failure::UnsafePath);
        }
        let relative = entry
            .path()
            .strip_prefix(world)
            .map_err(|_| Failure::UnsafePath)?;
        let name = relative
            .to_str()
            .ok_or(Failure::UnsafePath)?
            .replace(std::path::MAIN_SEPARATOR, "/");
        safe_path(&name)?;
        if !names.insert(name.to_lowercase()) {
            return Err(Failure::UnsafePath);
        }
        if names.len() > MAX_FILES {
            return Err(Failure::Limit);
        }
        if metadata.is_dir() || name == "db/LOCK" {
            continue;
        }
        bytes = bytes.saturating_add(metadata.len());
        if bytes > MAX_CONTENT {
            return Err(Failure::Limit);
        }
        files.insert(name, (metadata.len(), metadata.modified()?));
    }
    if files
        .get("level.dat")
        .is_none_or(|(n, _)| !(9..=MAX_LEVEL).contains(n))
        || !files.contains_key("db/CURRENT")
        || !files.keys().any(|s| s.starts_with("db/MANIFEST-"))
    {
        return Err(Failure::InvalidWorld);
    }
    Ok(files)
}

/// A valid SHA verifies transit, not world structure. Reject corrupt metadata
/// both before publication and before offering an import to the user.
pub(in crate::core::minecraft) fn validate_level(file: impl Read) -> Result<()> {
    let mut data = Vec::new();
    file.take(MAX_LEVEL + 1).read_to_end(&mut data)?;
    if !(9..=MAX_LEVEL).contains(&(data.len() as u64)) {
        return Err(Failure::InvalidWorld);
    }
    let declared = u32::from_le_bytes(data[4..8].try_into().expect("8-byte header"));
    if declared as usize != data.len() - 8 {
        return Err(Failure::InvalidWorld);
    }
    bedrock_nbt::visit_nbt_events(&data[8..], |_| std::ops::ControlFlow::Continue(()))
        .map_err(|_| Failure::InvalidWorld)
}

pub(in crate::core::minecraft) fn manifest_path(file: impl Read) -> Result<String> {
    let mut pointer = Vec::new();
    file.take(MAX_POINTER + 1).read_to_end(&mut pointer)?;
    if pointer.len() as u64 > MAX_POINTER {
        return Err(Failure::InvalidWorld);
    }
    let name = std::str::from_utf8(&pointer)
        .map_err(|_| Failure::InvalidWorld)?
        .trim_end_matches(['\n', '\r']);
    if !name
        .strip_prefix("MANIFEST-")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(Failure::InvalidWorld);
    }
    Ok(format!("db/{name}"))
}

pub(in crate::core::minecraft) fn game_closed() -> Result<()> {
    #[cfg(windows)]
    for process in [
        "Minecraft.Windows.exe",
        "Minecraft.Education.exe",
        "Minecraft.exe",
    ] {
        if !crate::core::minecraft::launcher::start::process_ids_by_name(process).is_empty() {
            return Err(Failure::Busy);
        }
    }
    #[cfg(target_os = "linux")]
    {
        for proc in fs::read_dir("/proc")? {
            let proc = proc?;
            if !proc
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
            {
                continue;
            }
            if fs::read_to_string(proc.path().join("comm"))
                .is_ok_and(|n| n.trim().to_ascii_lowercase().starts_with("minecraft"))
            {
                return Err(Failure::Busy);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn package(world: &Path) -> Result<NamedTempFile> {
    package_checked(world, game_closed)
}

#[cfg(test)]
pub(super) fn package_checked(
    world: &Path,
    idle: impl Fn() -> Result<()>,
) -> Result<NamedTempFile> {
    idle()?;
    if !world
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|s| s.eq_ignore_ascii_case("minecraftWorlds"))
    {
        return Err(Failure::InvalidWorld);
    }
    directories(&world.join("db"))?;
    let lock = world.join("db/LOCK");
    // Do not create or truncate a lock file in the source world. Detect a
    // concurrently opened database even if no game process was found.
    let held = if lock.try_exists()? {
        let f = regular_file(&lock).map_err(|_| Failure::Busy)?;
        f.try_lock().map_err(|_| Failure::Busy)?;
        Some(f)
    } else {
        None
    };
    let files = inventory(world)?;
    validate_level(regular_file(&world.join("level.dat"))?)?;
    let manifest = manifest_path(regular_file(&world.join("db/CURRENT"))?)?;
    if files.get(&manifest).is_none_or(|(n, _)| *n == 0) {
        return Err(Failure::InvalidWorld);
    }
    let root = fs::canonicalize(world)?;
    let mut output = NamedTempFile::new()?;
    let mut writer = zip::ZipWriter::new(output.as_file_mut());
    let settings = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1))
        .unix_permissions(0o600);
    for (name, (expected, _)) in &files {
        let path = world.join(name);
        let file = regular_file(&path)?;
        if !fs::canonicalize(&path)?.starts_with(&root) {
            return Err(Failure::UnsafePath);
        }
        writer.start_file(name, settings.large_file(*expected >= u64::from(u32::MAX)))?;
        if io::copy(&mut file.take(expected + 1), &mut writer)? != *expected {
            return Err(Failure::Changed);
        }
    }
    writer.finish()?.sync_all()?;
    idle()?;
    if files != inventory(world)? || held.is_some() != lock.try_exists()? {
        return Err(Failure::Changed);
    }
    if output.as_file().metadata()?.len() > MAX_ARCHIVE {
        return Err(Failure::Limit);
    }
    Ok(output)
}

pub(super) fn receive(reader: impl Read, dest: &mut File) -> Result<()> {
    receive_bounded(reader, dest, MAX_ARCHIVE)
}

pub(super) fn receive_bounded(reader: impl Read, dest: &mut File, limit: u64) -> Result<()> {
    if io::copy(&mut reader.take(limit + 1), dest)? > limit {
        return Err(Failure::Limit);
    }
    Ok(())
}

pub(super) fn digest(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
    }
    Ok(hex::encode(sha.finalize()))
}

pub(super) fn verify(input: &mut File) -> Result<()> {
    let mut zip = zip::ZipArchive::new(input)?;
    if zip.len() > MAX_FILES {
        return Err(Failure::Limit);
    }
    let mut names = HashSet::new();
    let mut bytes = 0u64;
    let mut preview_bytes = 0u64;
    let mut manifest = false;
    let mut current = false;
    let mut level = false;
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        let name = std::str::from_utf8(file.name_raw()).map_err(|_| Failure::UnsafePath)?;
        safe_path(name)?;
        // We only publish regular files and use canonical '/' separators.
        if !file.is_file()
            || !names.insert(name.to_lowercase())
            || file
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
            || file.name()? != name
        {
            return Err(Failure::UnsafePath);
        }
        let expected = file.size();
        // The existing import preview parses these in memory. Limit their
        // aggregate size before any input is handed over to the importer.
        let leaf = name
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            leaf.as_str(),
            "manifest.json"
                | "levelname.txt"
                | "world_icon.jpeg"
                | "world_icon.png"
                | "pack_icon.png"
                | "world_resource_packs.json"
                | "world_behavior_packs.json"
        ) || leaf.ends_with(".lang")
        {
            preview_bytes = preview_bytes.saturating_add(expected);
            if expected > MAX_LEVEL || preview_bytes > 64 * 1024 * 1024 {
                return Err(Failure::Limit);
            }
        }
        bytes = bytes.saturating_add(expected);
        if bytes > MAX_CONTENT {
            return Err(Failure::Limit);
        }
        level |= name == "level.dat" && (9..=MAX_LEVEL).contains(&expected);
        current |= name == "db/CURRENT" && expected <= MAX_POINTER;
        manifest |= name.starts_with("db/MANIFEST-");
        // Drain every entry through the CRC reader, never to provider-controlled names.
        if io::copy(&mut file.take(expected + 1), &mut io::sink())
            .map_err(|_| Failure::Integrity)?
            != expected
        {
            return Err(Failure::Integrity);
        }
    }
    if !level || !current || !manifest {
        return Err(Failure::InvalidWorld);
    }
    validate_level(zip.by_name("level.dat")?)?;
    let target = manifest_path(zip.by_name("db/CURRENT")?)?;
    if !zip
        .by_name(&target)
        .is_ok_and(|manifest| manifest.size() > 0)
    {
        return Err(Failure::InvalidWorld);
    }
    Ok(())
}
