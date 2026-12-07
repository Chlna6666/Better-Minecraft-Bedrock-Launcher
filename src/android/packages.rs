//! Android package inspection is separate from Windows import and Android installation.
use std::{
    path::Path,
    sync::{Mutex, OnceLock},
};

pub const EXTENSIONS: &[&str] = &["apk", "apks"];

pub struct Inspection {
    pub version: String,
    pub parts: u32,
    pub signer: String,
    pub version_code: u64,
}

#[derive(Clone)]
pub struct Installed {
    pub version: String,
    pub version_code: i64,
    pub signer: String,
}

impl Installed {
    pub fn has_known_signer(&self) -> bool {
        self.signer == MOJANG_SIGNER_SHA256
    }
}

pub const MOJANG_SIGNER_SHA256: &str =
    "31be40096f931cd7f11d5e262d2b2c437c44385fb4ecbc1013d95a7435816f9c";

pub enum LaunchOutcome {
    HandedOff,
    Missing,
    Changed,
    UnknownSigner,
    Denied,
    Unavailable,
}

pub trait Reader: Send + Sync {
    fn installed(&self) -> anyhow::Result<Option<Installed>>;
    fn open_play_games(&self) -> anyhow::Result<bool>;
    fn launch_installed(
        &self,
        version_code: i64,
        required_signer: &str,
    ) -> anyhow::Result<LaunchOutcome>;
    fn inspect(&self, path: &Path) -> anyhow::Result<Option<Inspection>>;
    /// Copies the PackageManager-verified currently installed set into a
    /// freshly allocated, app-private archive path. No entitlement is inferred.
    fn stage_installed(
        &self,
        destination: &Path,
        version_code: i64,
        required_signer: &str,
    ) -> anyhow::Result<(String, u32)>;
}

static READER: OnceLock<Box<dyn Reader>> = OnceLock::new();
static INSTALLED_ARCHIVE: Mutex<()> = Mutex::new(());

pub fn install_reader(reader: Box<dyn Reader>) {
    let _ = READER.set(reader);
}

pub(crate) fn installed() -> anyhow::Result<Option<Installed>> {
    READER
        .get()
        .ok_or_else(|| anyhow::anyhow!("Android package reader unavailable"))?
        .installed()
}

pub(crate) fn open_play_games() -> anyhow::Result<bool> {
    READER
        .get()
        .ok_or_else(|| anyhow::anyhow!("Android package reader unavailable"))?
        .open_play_games()
}

pub(crate) fn launch_installed(version_code: Option<i64>) -> anyhow::Result<LaunchOutcome> {
    READER
        .get()
        .ok_or_else(|| anyhow::anyhow!("Android package reader unavailable"))?
        .launch_installed(version_code.unwrap_or(0), MOJANG_SIGNER_SHA256)
}

pub(crate) fn archive_installed(
    expected_version: i64,
) -> anyhow::Result<super::instances::Instance> {
    use super::instances::{GameVersion, PackageKind};
    anyhow::ensure!(expected_version > 0, "invalid installed game build");
    let _archive = INSTALLED_ARCHIVE
        .lock()
        .map_err(|_| anyhow::anyhow!("Android installed archive operation unavailable"))?;
    let reader = READER
        .get()
        .ok_or_else(|| anyhow::anyhow!("Android package reader unavailable"))?;
    let stage = tempfile::Builder::new()
        .prefix(".installed-package-")
        .tempdir_in(crate::utils::file_ops::bmcbl_dir())?;
    let destination = stage.path().join("snapshot");
    let (version_name, parts) =
        reader.stage_installed(&destination, expected_version, MOJANG_SIGNER_SHA256)?;
    let kind = match parts {
        1 => PackageKind::Apk,
        2..=64 => PackageKind::Apks,
        _ => anyhow::bail!("invalid installed package part count"),
    };
    let game = GameVersion {
        version_name,
        version_code: expected_version.try_into()?,
        abis: Vec::new(),
    };
    super::instance_store()?.archive_installed(game, kind, parts, &destination)
}

pub(crate) enum Import {
    Archived(super::instances::Instance),
    Inspected(Inspection),
    Unreadable,
}

pub(crate) fn import(path: &Path) -> anyhow::Result<Import> {
    let result = import_staged(path);
    // This entry accepts only freshly staged SAF copies. Do not modify the original Download.
    if let Some(batch) = path.parent().filter(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("batch-"))
            && p.parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == "gpui-import")
    }) {
        if std::fs::remove_file(path).is_ok() {
            let _ = std::fs::remove_dir(batch);
        }
    }
    result
}

fn import_staged(path: &Path) -> anyhow::Result<Import> {
    use super::instances::{ArchiveSigner, GameVersion, PackageKind};
    let reader = READER
        .get()
        .ok_or_else(|| anyhow::anyhow!("Android package reader unavailable"))?;
    let Some(info) = reader.inspect(path)? else {
        return Ok(Import::Unreadable);
    };
    let signer = match info.signer.as_str() {
        MOJANG_SIGNER_SHA256 => ArchiveSigner::Mojang,
        value if value.len() == 64 && value.bytes().all(|value| value.is_ascii_hexdigit()) => {
            ArchiveSigner::ThirdParty
        }
        "multiple" => ArchiveSigner::ThirdParty,
        // Android may omit the fingerprint for absent or invalid signatures.
        // Preserve the validated package structure as data, not as an installed game.
        "" => ArchiveSigner::Unverified,
        _ => return Ok(Import::Inspected(info)),
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("Android package file name unavailable"))?;
    let kind = if name.to_ascii_lowercase().ends_with(".apks") {
        PackageKind::Apks
    } else {
        PackageKind::Apk
    };
    let game = GameVersion {
        version_name: info.version,
        version_code: info.version_code,
        // The archive is inert. Never infer a runtime ABI from the file name or host.
        abis: Vec::new(),
    };
    let instance = super::instance_store()?.archive_package(
        game,
        kind,
        name.into(),
        info.parts,
        path,
        signer,
    )?;
    Ok(Import::Archived(instance))
}
