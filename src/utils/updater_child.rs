#[cfg(any(windows, test))]
use anyhow::Context;
use anyhow::Result;
#[cfg(windows)]
use anyhow::ensure;
use std::fs;
#[cfg(any(windows, test))]
use std::io;
use std::path::Path;
#[cfg(windows)]
use std::process::Command;
use std::time::Duration;
#[cfg(any(windows, test))]
use std::time::Instant;
use tracing::info;

/// The parent has already verified and staged the new image on the target
/// volume. Never unlink the installed file to make space for its replacement.
#[cfg(windows)]
pub fn run_updater_child(src: &Path, dst: &Path, timeout: Duration) -> Result<()> {
    let dir = dst.parent().context("missing target directory")?;
    ensure!(src.parent() == Some(dir) && src != dst && src.file_name()
        .and_then(|n|n.to_str()).is_some_and(|n|n.starts_with(super::updater::STAGE_PREFIX) && n.ends_with(".tmp")),
        "expected a verified local update staging file");
    // Recheck both PE machines in the runner as well. The staged path and
    // destination may have changed since the parent verified the download.
    super::updater::verify_current_image(src).context("staged executable architecture mismatch")?;
    super::updater::verify_current_image(dst)
        .context("installed executable architecture mismatch")?;
    let staged = tempfile::TempPath::try_from_path(src.to_path_buf())?;
    replace_and_launch(&staged, dst, timeout, |path| {
        Command::new(path).current_dir(dir).spawn().map(|_| ())
    })
}

#[cfg(not(windows))]
pub fn run_updater_child(_src: &Path, _dst: &Path, _timeout: Duration) -> Result<()> {
    anyhow::bail!("The in-place launcher updater is Windows-only")
}

#[cfg(any(windows, test))]
fn replace_and_launch(
    staged: &Path,
    dst: &Path,
    timeout: Duration,
    launch: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    let dir = dst.parent().context("missing target directory")?;
    let backup_dir = tempfile::Builder::new()
        .prefix(".bmcbl-rollback-")
        .tempdir_in(dir)?;
    let backup = backup_dir.path().join("original.exe");
    if fs::hard_link(dst, &backup).is_err() {
        fs::copy(dst, &backup).context("back up original executable")?;
    }
    let start = Instant::now();
    loop {
        // On Windows Rust uses MoveFileExW(REPLACE_EXISTING); a sharing
        // violation leaves the original directory entry intact.
        match fs::rename(staged, dst) {
            Ok(()) => break,
            Err(e)
                if start.elapsed() < timeout
                    && (e.kind() == io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(32 | 33))) =>
            {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(e) => return Err(e).context("replace update without removing original"),
        }
    }
    if let Err(error) = launch(dst) {
        if let Err(rollback) = fs::rename(&backup, dst) {
            let saved = backup_dir.keep();
            anyhow::bail!(
                "failed to start new executable: {error}; could not restore original: {rollback}; backup: {}",
                saved.display()
            );
        }
        return Err(error).context("failed to launch update; original restored");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_replace_or_launch_preserves_installed_bytes() {
        let d = tempfile::tempdir().unwrap();
        let dst = d.path().join("app");
        let next = d.path().join("stage");
        fs::write(&dst, b"old").unwrap();
        assert!(replace_and_launch(&next, &dst, Duration::ZERO, |_| Ok(())).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"old");
        fs::write(&next, b"new").unwrap();
        assert!(
            replace_and_launch(&next, &dst, Duration::ZERO, |_| Err(io::Error::other(
                "spawn failed"
            )))
            .is_err()
        );
        assert_eq!(fs::read(&dst).unwrap(), b"old");
        fs::write(&next, b"new").unwrap();
        replace_and_launch(&next, &dst, Duration::ZERO, |p| {
            assert_eq!(fs::read(p)?, b"new");
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
pub fn clean_old_versions() {
    let downloads_dir = crate::utils::file_ops::update_downloads_dir();
    if !downloads_dir.exists() {
        return;
    }

    let pid = std::process::id();
    let entries = match fs::read_dir(downloads_dir) {
        Ok(e) => e,
        Err(e) => {
            info!("clean_old_versions: read_dir failed: {}", e);
            return;
        }
    };

    for entry_res in entries {
        let Ok(entry) = entry_res else { continue };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();

        if file_name.starts_with("updater_runner_") && file_name.ends_with(".exe") {
            if let Some(pid_str) = file_name
                .strip_prefix("updater_runner_")
                .and_then(|s| s.strip_suffix(".exe"))
            {
                if pid_str == pid.to_string() {
                    continue;
                }
            }
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !["exe", "msi", "zip", "7z", "bin"].contains(&ext.as_str()) {
            continue;
        }

        match fs::remove_file(&path) {
            Ok(_) => info!("removed old version file: {}", path.display()),
            Err(e) => info!("remove failed: {} ; err={}", path.display(), e),
        }
    }
}
