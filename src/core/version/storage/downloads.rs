//! The cleanup list is built locally and never deserialized from the usage report.
use super::is_link;
use crate::core::minecraft::game_package::Reservation;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Default)]
pub(crate) struct Snapshot {
    pub bytes: u64,
    files: Vec<Package>,
}

struct Package {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
    game: bool,
}

#[derive(Default)]
pub(crate) struct Cleanup {
    pub removed: u64,
    pub skipped: usize,
    pub games_changed: bool,
}

pub(crate) fn inspect(partial: &mut bool) -> Snapshot {
    scan(&crate::utils::file_ops::downloads_dir(), partial)
}

fn plain_directory(path: &Path) -> bool {
    path.ancestors()
        .all(|dir| fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)))
}

fn scan(root: &Path, partial: &mut bool) -> Snapshot {
    let mut snapshot = Snapshot::default();
    if matches!(root.try_exists(), Ok(false)) {
        return snapshot;
    }
    if !plain_directory(root) {
        *partial = true;
        return snapshot;
    }
    // Only direct package files and verified/<digest>/<filename> are caches.
    // In particular, curseforge/standalone is the user's export destination.
    let mut entries = walkdir::WalkDir::new(root)
        .follow_root_links(false)
        .min_depth(1)
        .max_depth(4)
        .into_iter();
    while let Some(entry) = entries.next() {
        let Ok(entry) = entry else {
            *partial = true;
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            *partial = true;
            if entry.file_type().is_dir() {
                entries.skip_current_dir();
            }
            continue;
        };
        let relative = entry
            .path()
            .strip_prefix(root)
            .expect("walk starts at downloads");
        if meta.is_dir() {
            let allowed = match entry.depth() {
                1 => matches!(
                    entry.file_name().to_str(),
                    Some("game" | "mod" | "curseforge")
                ),
                2 => relative == Path::new("mod/verified"),
                3 => entry
                    .file_name()
                    .to_str()
                    .is_some_and(crate::downloads::verified::valid_sha256),
                _ => false,
            };
            if !allowed || is_link(&meta) {
                entries.skip_current_dir();
            }
            continue;
        }
        if !matches!(entry.depth(), 2 | 4) || !meta.is_file() || is_link(&meta) {
            continue;
        }
        let game = relative.starts_with("game");
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };
        let ext = entry
            .path()
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let package = if game {
            matches!(ext.as_str(), "appx" | "msixvc")
        } else {
            matches!(
                ext.as_str(),
                "zip" | "mcpack" | "mcaddon" | "mcworld" | "mctemplate" | "dll" | "so" | "bmcblx"
            )
        };
        if !package || name.starts_with('.') || meta.len() == 0 {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            *partial = true;
            continue;
        };
        snapshot.bytes = snapshot.bytes.saturating_add(meta.len());
        snapshot.files.push(Package {
            path: entry.into_path(),
            bytes: meta.len(),
            modified,
            game,
        });
    }
    snapshot
}

impl Snapshot {
    pub(crate) fn clear(self) -> Cleanup {
        let mut result = Cleanup::default();
        for file in self.files {
            if file.remove() {
                result.removed += file.bytes;
                result.games_changed |= file.game;
            } else {
                result.skipped += 1;
            }
        }
        result
    }
}

impl Package {
    fn remove(&self) -> bool {
        let _reservation = if self.game {
            let name = self
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("scanned package");
            let Ok(reservation) = Reservation::new(name) else {
                return false;
            };
            Some(reservation)
        } else {
            None
        };
        // A refresh or a directory replacement may have happened during confirmation.
        if !self.path.parent().is_some_and(plain_directory) {
            return false;
        }
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return false;
        };
        meta.is_file()
            && !is_link(&meta)
            && meta.len() == self.bytes
            && meta.modified().ok() == Some(self.modified)
            && fs::remove_file(&self.path).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_only_removes_unchanged_downloads_from_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let verified = format!("mod/verified/{}/plugin.bmcblx", "a".repeat(64));
        let packages = [
            "game/cached.appx",
            "mod/asset.zip",
            "curseforge/cache.mcpack",
            &verified,
        ];
        let protected = [
            "game/cached.appx.tmp",
            "mod/.temp.zip",
            "mod/readme.txt",
            "game/save.mcworld",
            "mod/verified/invalid/module.dll",
            "curseforge/standalone/user.mcpack",
            "update/update.zip",
            "runtime/installer.zip",
        ];
        for name in packages.into_iter().chain(protected) {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"abc").unwrap();
        }
        let mut partial = false;
        let preview = scan(root, &mut partial);
        assert!(!partial);
        assert_eq!(preview.bytes, 12);
        fs::write(root.join("mod/new.zip"), b"new").unwrap();
        fs::write(root.join("mod/asset.zip"), b"replacement").unwrap();
        let result = preview.clear();
        assert_eq!(
            (result.removed, result.skipped, result.games_changed),
            (9, 1, true)
        );
        assert!(protected.iter().all(|name| root.join(name).is_file()));
        assert_eq!(scan(root, &mut partial).bytes, 14);
    }

    #[test]
    fn active_game_package_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("game")).unwrap();
        let path = dir.path().join("game/storage-reserved.msixvc");
        fs::write(&path, b"active").unwrap();
        let _guard = Reservation::new("storage-reserved.msixvc").unwrap();
        let result = scan(dir.path(), &mut false).clear();
        assert_eq!((result.removed, result.skipped), (0, 1));
        assert!(path.exists());
    }
}
