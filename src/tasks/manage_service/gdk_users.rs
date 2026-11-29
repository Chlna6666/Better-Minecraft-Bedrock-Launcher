use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures_util::stream::{self, StreamExt as _, TryStreamExt as _};

use crate::core::minecraft::paths::GameTargetDir;
use crate::tasks::runtime::BlockingTaskOptions;
use crate::tasks::runtime::blocking;

const USER_SCAN_CONCURRENCY: usize = 4;

/// Read-only metadata snapshot of a GDK `Users/<user>` directory.
#[derive(Clone, Debug)]
pub struct GdkUserDirectory {
    /// Directory name used to resolve this user's game data.
    pub folder_name: String,
    /// Whether a world folder contains a regular `level.dat` file.
    pub has_worlds: bool,
    /// Whether `games/com.mojang/Screenshots` contains a regular file.
    pub has_screenshots: bool,
    /// Whether `minecraftpe/external_servers.txt` is nonempty.
    pub has_servers: bool,
    /// Latest observed regular-file modification time. World folders use `level.dat`.
    /// Empty directories or files without readable timestamps yield `None`.
    pub last_modified: Option<SystemTime>,
}

/// Reads GDK users using bounded concurrent metadata scans on AppRuntime.
///
/// This blocking-I/O scheduling adapter reads no file contents and does not modify
/// game data. `Public` is excluded before scanning; symbolic links are not followed.
/// Unreadable entries are skipped, so timestamps describe the readable snapshot,
/// not an atomic view of a concurrently running Minecraft process. Results retain
/// name order with `Shared` last, regardless of scan completion order.
///
/// # Errors
/// Returns an error if the game root cannot be resolved, `Users` cannot be listed
/// (except when absent), or an AppRuntime blocking task fails or times out.
pub async fn load_gdk_users(users_path: PathBuf) -> Result<Vec<GdkUserDirectory>, String> {
    let directories = blocking::run(
        BlockingTaskOptions::hidden("枚举 GDK 用户"),
        move || user_directories(&users_path),
    )
    .await?;
    scan_user_directories(directories).await
}

async fn scan_user_directories(
    directories: Vec<(String, PathBuf)>,
) -> Result<Vec<GdkUserDirectory>, String> {
    let mut users = stream::iter(directories)
        .map(|(folder_name, path)| async move {
            blocking::run(
                BlockingTaskOptions::hidden("读取 GDK 用户"),
                move || Ok(scan_user_directory(folder_name, &path)),
            )
            .await
        })
        .buffer_unordered(USER_SCAN_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    sort_gdk_user_directories(&mut users);
    Ok(users)
}

fn user_directories(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("读取 GDK 用户目录失败: {error}")),
    };
    Ok(entries
        .filter_map(Result::ok)
        .filter(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("public")
        })
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_dir()))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect())
}

fn scan_user_directory(folder_name: String, root: &Path) -> GdkUserDirectory {
    let com_mojang = root.join("games").join("com.mojang");
    let worlds = com_mojang.join(GameTargetDir::MinecraftWorlds.name());
    let screenshots = com_mojang.join(GameTargetDir::Screenshots.name());
    let servers = com_mojang
        .join(GameTargetDir::MinecraftPe.name())
        .join("external_servers.txt");
    let mut user = GdkUserDirectory {
        folder_name,
        has_worlds: false,
        has_screenshots: false,
        has_servers: false,
        last_modified: None,
    };
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if directory == worlds {
                    // The map list uses the same marker. Skip the world's file tree,
                    // especially LevelDB, while choosing the default GDK user.
                    if let Ok(marker) = fs::symlink_metadata(path.join("level.dat"))
                        && marker.is_file()
                        && !entry.file_name().to_string_lossy().starts_with('.')
                    {
                        user.has_worlds = true;
                        user.last_modified = user.last_modified.max(marker.modified().ok());
                    }
                } else {
                    pending.push(path);
                }
            } else if file_type.is_file() {
                user.has_screenshots |= path.starts_with(&screenshots);
                if let Ok(metadata) = entry.metadata() {
                    user.has_servers |= path == servers && metadata.len() > 0;
                    user.last_modified = user.last_modified.max(metadata.modified().ok());
                }
            }
        }
    }
    user
}

fn sort_gdk_user_directories(users: &mut [GdkUserDirectory]) {
    users.sort_by(|left, right| {
        left.folder_name
            .eq_ignore_ascii_case("shared")
            .cmp(&right.folder_name.eq_ignore_ascii_case("shared"))
            .then_with(|| left.folder_name.cmp(&right.folder_name))
    });
}

#[cfg(test)]
mod tests;
