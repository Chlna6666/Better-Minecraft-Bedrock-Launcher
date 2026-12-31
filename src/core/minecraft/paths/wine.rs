//! The Windows shell folders of the active user in a launcher-owned Wine prefix.
//! UMU's Wine and upstream Proton need not use the same Windows username.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

#[derive(Clone, Default)]
pub(super) struct Folders {
    pub(super) roaming: Option<PathBuf>,
    pub(super) local: Option<PathBuf>,
}

type Signature = (SystemTime, u64);
type Cache = HashMap<PathBuf, (Option<Signature>, Folders)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

pub(super) fn folders(prefix: &Path) -> Folders {
    // Event handlers consume the snapshot primed by the local-version worker.
    // Never open the registry or enumerate directories from a GPUI callback.
    if crate::utils::ui_thread::is_event_loop_thread() {
        return CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(prefix)
            .map(|(_, folders)| folders.clone())
            .unwrap_or_default();
    }
    let registry = prefix.join("user.reg");
    let signature = fs::metadata(&registry)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|m| Some((m.modified().ok()?, m.len())));
    if let Some((_, hit)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(prefix)
        .filter(|(stamp, _)| stamp == &signature)
    {
        return hit.clone();
    }
    let folders = if signature.is_some() {
        File::open(registry)
            .ok()
            .map(|file| read(prefix, file))
            .unwrap_or_default()
    } else {
        Folders::default()
    };
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(prefix.to_owned(), (signature, folders.clone()));
    folders
}

fn read(prefix: &Path, input: impl Read) -> Folders {
    const SECTION: &str = r"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders";
    let mut folders = Folders::default();
    let mut active = false;
    let mut bytes = Vec::new();
    // Only two expanded known-folder entries are consumed; never log registry contents.
    let mut input = BufReader::new(input.take(16 * 1024 * 1024));
    while let Ok(n) = input.read_until(b'\n', &mut bytes) {
        if n == 0 {
            break;
        }
        if let Ok(line) = std::str::from_utf8(&bytes) {
            let line = line.trim_end_matches(['\n', '\r']);
            if let Some(section) = line.strip_prefix('[').and_then(|s| s.split_once(']')) {
                if active {
                    break;
                }
                active = section.0.eq_ignore_ascii_case(SECTION);
            } else if active && let Some((key, value)) = line.split_once('=') {
                let slot = if key.eq_ignore_ascii_case("\"AppData\"") {
                    &mut folders.roaming
                } else if key.eq_ignore_ascii_case("\"Local AppData\"") {
                    &mut folders.local
                } else {
                    bytes.clear();
                    continue;
                };
                *slot = value
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .and_then(|s| host_path(prefix, s));
                if folders.roaming.is_some() && folders.local.is_some() {
                    break;
                }
            }
        }
        bytes.clear();
    }
    folders
}

fn host_path(prefix: &Path, encoded: &str) -> Option<PathBuf> {
    // Wine exports escaped backslashes. Reject expressions, UNC, device or
    // relative paths rather than treating an inactive user's folders as current.
    let (drive, tail) = encoded.split_once(r":\\")?;
    let drive = drive.as_bytes();
    if drive.len() != 1 || !drive[0].is_ascii_alphabetic() {
        return None;
    }
    let drive = char::from(drive[0].to_ascii_lowercase());
    let mut path = if drive == 'c' {
        prefix.join("drive_c")
    } else {
        let mapped = prefix.join("dosdevices").join(format!("{drive}:"));
        if !mapped.is_dir() {
            return None;
        }
        mapped
    };
    for part in tail.split(r"\\") {
        if matches!(part, "" | "." | "..") || part.contains(['/', '\\', ':', '\0', '"']) {
            return None;
        }
        let exact = path.join(part);
        if exact.is_dir() {
            path = exact;
            continue;
        }
        // A registry can spell a Windows directory differently than the host.
        let mut matching = fs::read_dir(&path)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .as_encoded_bytes()
                    .eq_ignore_ascii_case(part.as_bytes())
            });
        let found = matching.next();
        if matching.next().is_some() {
            return None;
        }
        path = found.map_or(exact, |entry| entry.path());
    }
    Some(path)
}

#[cfg(test)]
mod tests;
