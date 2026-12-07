//! Persistent, app-private Android game instance metadata.
//!
//! A compatible ABI is metadata only. It does not grant entitlement, install a
//! package, or make desktop mods usable on Android.
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod content;
mod native_mods;
pub(crate) mod runtime;

const MANIFEST: &str = "instance.json";
const SCHEMA: u8 = 1;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
const MAX_PACKAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    Apk,
    Apks,
}

impl PackageKind {
    fn file_name(self) -> &'static str {
        match self {
            Self::Apk => "game.apk",
            Self::Apks => "game.apks",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveSigner {
    #[default]
    NotRecorded,
    Mojang,
    ThirdParty,
    // No verifiable base signer was reported; never an execution credential.
    Unverified,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedPackage {
    pub kind: PackageKind,
    pub source_name: String,
    pub parts: u32,
    #[serde(default)]
    pub signer: ArchiveSigner,
    bytes: u64,
    #[serde(default)]
    from_installed_snapshot: bool,
}

impl ArchivedPackage {
    fn validate(&self) -> Result<()> {
        let valid_parts = match self.kind {
            PackageKind::Apk => self.parts == 1,
            PackageKind::Apks => (2..=64).contains(&self.parts),
        };
        ensure!(valid_parts, "invalid archived package part count");
        ensure!(
            (1..=MAX_PACKAGE_BYTES).contains(&self.bytes),
            "invalid archived package size"
        );
        ensure!(
            !self.source_name.is_empty()
                && self.source_name.len() <= 1024
                && !self.source_name.contains(char::is_control),
            "invalid archive display name"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum Abi {
    #[serde(rename = "arm64-v8a")]
    Arm64V8a,
    #[serde(rename = "armeabi-v7a")]
    ArmeabiV7a,
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "x86")]
    X86,
}

impl Abi {
    pub fn name(self) -> &'static str {
        match self {
            Self::Arm64V8a => "arm64-v8a",
            Self::ArmeabiV7a => "armeabi-v7a",
            Self::X86_64 => "x86_64",
            Self::X86 => "x86",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameVersion {
    pub version_name: String,
    pub version_code: u64,
    /// ABIs present in the selected package and its splits, not host ABIs.
    pub abis: Vec<Abi>,
}

impl GameVersion {
    /// Chooses according to Android's ordered supported ABI list.
    pub fn preferred_abi(&self, device_abis: &[Abi]) -> Option<Abi> {
        device_abis
            .iter()
            .copied()
            .find(|abi| self.abis.contains(abi))
    }

    fn validate(&self, archived: bool) -> Result<()> {
        ensure!(
            !self.version_name.trim().is_empty()
                && self.version_name.len() <= 128
                && !self.version_name.contains(char::is_control),
            "invalid Android game version name"
        );
        ensure!(self.version_code > 0, "invalid Android game version code");
        ensure!(
            (archived || !self.abis.is_empty())
                && self
                    .abis
                    .iter()
                    .enumerate()
                    .all(|(index, abi)| !self.abis[..index].contains(abi)),
            "Android game version must declare unique ABIs"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u8,
    id: String,
    game: GameVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<ArchivedPackage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

#[derive(Debug)]
pub struct Instance {
    root: PathBuf,
    id: Uuid,
    game: GameVersion,
    archive: Option<ArchivedPackage>,
    display_name: Option<String>,
}

impl Instance {
    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    fn manifest(&self) -> Manifest {
        Manifest {
            schema: SCHEMA,
            id: self.id.to_string(),
            game: self.game.clone(),
            archive: self.archive.clone(),
            display_name: self.display_name.clone(),
        }
    }
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn game(&self) -> &GameVersion {
        &self.game
    }

    pub fn archived_package(&self) -> Option<&ArchivedPackage> {
        self.archive.as_ref()
    }

    pub fn worlds(&self) -> PathBuf {
        self.root.join("worlds")
    }

    pub fn resource_packs(&self) -> PathBuf {
        self.root.join("resource_packs")
    }

    pub fn behavior_packs(&self) -> PathBuf {
        self.root.join("behavior_packs")
    }

    /// Reserved for Android-compatible mods; not an executable load path yet.
    pub fn mods(&self) -> PathBuf {
        self.root.join("mods")
    }

    fn directories(&self) -> [PathBuf; 4] {
        [
            self.worlds(),
            self.resource_packs(),
            self.behavior_packs(),
            self.mods(),
        ]
    }
}

/// An unreadable instance should not hide the rest of the version library.
#[derive(Debug)]
pub struct Catalog {
    pub instances: Vec<Instance>,
    pub unavailable: Vec<UnavailableInstance>,
}

#[derive(Debug)]
pub struct UnavailableInstance {
    pub id: Uuid,
    pub error: anyhow::Error,
}

/// Stores UUID-addressed instances inside Android's Application.filesDir.
/// Do not pass a shared-storage path or untrusted SAF mount.
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(files_dir: &Path) -> Result<Self> {
        ensure!(
            files_dir.is_absolute(),
            "Application.filesDir must be absolute"
        );
        ensure_plain_directory(files_dir)?;
        let app = files_dir.join("BMCBL");
        ensure_private_directory(&app)?;
        let root = app.join("instances");
        ensure_private_directory(&root)?;
        Ok(Self { root })
    }

    pub fn create(&self, game: GameVersion) -> Result<Instance> {
        self.publish(game, None)
    }

    /// Retains the source as inert bytes, without claiming split or runtime verification.
    pub fn archive_package(
        &self,
        game: GameVersion,
        kind: PackageKind,
        source_name: String,
        parts: u32,
        source: &Path,
        signer: ArchiveSigner,
    ) -> Result<Instance> {
        self.archive_source(game, kind, source_name, parts, source, signer, false)
    }

    fn archive_source(
        &self,
        game: GameVersion,
        kind: PackageKind,
        source_name: String,
        parts: u32,
        source: &Path,
        signer: ArchiveSigner,
        from_installed_snapshot: bool,
    ) -> Result<Instance> {
        let metadata = fs::symlink_metadata(source)?;
        ensure!(
            metadata.is_file() && !is_link(&metadata),
            "not a regular package file"
        );
        let archive = ArchivedPackage {
            kind,
            source_name,
            parts,
            signer,
            bytes: metadata.len(),
            from_installed_snapshot,
        };
        archive.validate()?;
        self.publish(game, Some((archive, source)))
    }

    /// Single-process callers serialize this operation. Reuse only a verified
    /// installed snapshot with exactly the same bytes, never a version label or
    /// a manually imported archive. Different snapshots get different profiles.
    pub(crate) fn archive_installed(
        &self,
        game: GameVersion,
        kind: PackageKind,
        parts: u32,
        source: &Path,
    ) -> Result<Instance> {
        let source_name = format!(
            "Installed Minecraft.{}",
            match kind {
                PackageKind::Apk => "apk",
                PackageKind::Apks => "apks",
            }
        );
        let metadata = fs::symlink_metadata(source)?;
        ensure!(
            metadata.is_file() && !is_link(&metadata),
            "invalid staged archive"
        );
        let size = metadata.len();
        ensure!(
            (1..=MAX_PACKAGE_BYTES).contains(&size),
            "invalid installed archive size"
        );
        for instance in self.list()?.instances {
            if instance.game != game {
                continue;
            }
            let Some(archive) = &instance.archive else {
                continue;
            };
            if archive.from_installed_snapshot
                && archive.source_name == source_name
                && archive.parts == parts
                && archive.bytes == size
                && same_archive(source, &instance.root.join(archive.kind.file_name()), size)?
            {
                return Ok(instance);
            }
        }
        self.archive_source(
            game,
            kind,
            source_name,
            parts,
            source,
            ArchiveSigner::Mojang,
            true,
        )
    }

    fn publish(
        &self,
        game: GameVersion,
        package: Option<(ArchivedPackage, &Path)>,
    ) -> Result<Instance> {
        game.validate(package.is_some())?;
        let id = Uuid::new_v4();
        let staged = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&self.root)?;
        let mut instance = Instance {
            root: staged.path().to_owned(),
            id,
            game,
            archive: None,
            display_name: None,
        };
        for dir in instance.directories() {
            fs::create_dir(dir)?;
        }
        if let Some((archive, source)) = package {
            let mut input = File::open(source)?.take(archive.bytes + 1);
            let mut output = File::options()
                .create_new(true)
                .write(true)
                .open(staged.path().join(archive.kind.file_name()))?;
            ensure!(
                std::io::copy(&mut input, &mut output)? == archive.bytes,
                "archive length changed"
            );
            output.sync_all()?;
            instance.archive = Some(archive);
        }
        let content = serde_json::to_vec(&instance.manifest())?;
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .open(staged.path().join(MANIFEST))?;
        file.write_all(&content)?;
        file.sync_all()?;
        drop(file);
        let root = self.root.join(id.to_string());
        fs::rename(staged.path(), &root).context("publish Android game instance")?;
        // The staging name is no longer ours after publication.
        let _ = staged.keep();
        instance.root = root;
        Ok(instance)
    }

    /// Only published UUIDs are visible. Staging folders and unrelated files are ignored.
    /// Sort by version code and UUID, never collapse instances that share a game build.
    pub fn list(&self) -> Result<Catalog> {
        ensure_plain_directory(&self.root)?;
        let mut catalog = Catalog {
            instances: Vec::new(),
            unavailable: Vec::new(),
        };
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Ok(id) = Uuid::parse_str(name) else {
                continue;
            };
            if name != id.hyphenated().to_string() {
                continue;
            }
            match self.load(id) {
                Ok(instance) => catalog.instances.push(instance),
                Err(error) => catalog.unavailable.push(UnavailableInstance { id, error }),
            }
        }
        catalog.instances.sort_unstable_by(|a, b| {
            b.game
                .version_code
                .cmp(&a.game.version_code)
                .then_with(|| a.id.cmp(&b.id))
        });
        catalog.unavailable.sort_unstable_by_key(|item| item.id);
        Ok(catalog)
    }

    /// Changes only the label; the UUID, archived package and game data remain intact.
    pub fn rename(&self, id: Uuid, name: &str) -> Result<Instance> {
        let mut instance = self.load(id)?;
        let name = name.trim();
        validate_display_name(name)?;
        instance.display_name = Some(name.to_owned());
        let mut file = tempfile::NamedTempFile::new_in(&instance.root)?;
        serde_json::to_writer(file.as_file_mut(), &instance.manifest())?;
        file.as_file().sync_all()?;
        file.persist(instance.root.join(MANIFEST))
            .context("publish Android instance name")?;
        Ok(instance)
    }

    pub fn load(&self, id: Uuid) -> Result<Instance> {
        let root = self.root.join(id.to_string());
        ensure_plain_directory(&root)?;
        let path = root.join(MANIFEST);
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && !is_link(&metadata),
            "Android instance manifest is not a regular file"
        );
        let mut content = Vec::new();
        File::open(path)?
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut content)?;
        ensure!(
            content.len() as u64 <= MAX_MANIFEST_BYTES,
            "Android instance manifest too large"
        );
        let manifest: Manifest = serde_json::from_slice(&content)?;
        ensure!(
            manifest.schema == SCHEMA,
            "unsupported Android instance manifest schema"
        );
        ensure!(
            manifest.id == id.to_string(),
            "Android instance manifest belongs to another instance"
        );
        manifest.game.validate(manifest.archive.is_some())?;
        if let Some(name) = &manifest.display_name {
            validate_display_name(name)?;
        }
        if let Some(archive) = &manifest.archive {
            archive.validate()?;
            let metadata = fs::symlink_metadata(root.join(archive.kind.file_name()))?;
            ensure!(
                metadata.is_file() && !is_link(&metadata) && metadata.len() == archive.bytes,
                "stored package missing or invalid"
            );
        }
        let instance = Instance {
            root,
            id,
            game: manifest.game,
            archive: manifest.archive,
            display_name: manifest.display_name,
        };
        for dir in instance.directories() {
            ensure_plain_directory(&dir)?;
        }
        Ok(instance)
    }
}

fn validate_display_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && name.chars().count() <= 64 && !name.contains(char::is_control),
        "invalid Android instance display name"
    );
    Ok(())
}

fn same_archive(first: &Path, second: &Path, mut remaining: u64) -> Result<bool> {
    let mut first = File::open(first)?;
    let mut second = File::open(second)?;
    let mut a = vec![0; 128 * 1024];
    let mut b = vec![0; a.len()];
    while remaining > 0 {
        let length = remaining.min(a.len() as u64) as usize;
        first.read_exact(&mut a[..length])?;
        second.read_exact(&mut b[..length])?;
        if a[..length] != b[..length] {
            return Ok(false);
        }
        remaining -= length as u64;
    }
    Ok(first.read(&mut a[..1])? == 0 && second.read(&mut b[..1])? == 0)
}

fn ensure_private_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error.into()),
        _ => {}
    }
    ensure_plain_directory(path)
}

fn ensure_plain_directory(path: &Path) -> Result<()> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    ensure!(
        metadata.is_dir() && !is_link(&metadata),
        "not a plain directory: {}",
        path.display()
    );
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_archive_reuses_exact_snapshot_but_not_manual_import_or_changed_bytes() -> Result<()>
    {
        let private = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let source = private.path().join("snapshot");
        let game = GameVersion {
            version_name: "1.26.60".into(),
            version_code: 1,
            abis: Vec::new(),
        };
        fs::write(&source, b"original")?;
        let manual = store.archive_package(
            game.clone(),
            PackageKind::Apks,
            "Installed Minecraft.apks".into(),
            2,
            &source,
            ArchiveSigner::Mojang,
        )?;
        let first = store.archive_installed(game.clone(), PackageKind::Apks, 2, &source)?;
        let duplicate = store.archive_installed(game.clone(), PackageKind::Apks, 2, &source)?;
        assert_ne!(manual.id(), first.id());
        assert_eq!(duplicate.id(), first.id());
        assert_eq!(
            Store::open(private.path())?
                .archive_installed(game.clone(), PackageKind::Apks, 2, &source,)?
                .id(),
            first.id()
        );
        fs::write(&source, b"different")?;
        let changed_size = store.archive_installed(game.clone(), PackageKind::Apks, 2, &source)?;
        assert_ne!(changed_size.id(), first.id());
        fs::write(&source, b"replaced")?;
        let changed_bytes = store.archive_installed(game, PackageKind::Apks, 2, &source)?;
        assert_ne!(changed_bytes.id(), first.id());
        assert_eq!(store.list()?.instances.len(), 4);
        Ok(())
    }

    fn version() -> GameVersion {
        GameVersion {
            version_name: "1.26.60".into(),
            version_code: 1,
            abis: vec![Abi::X86_64, Abi::Arm64V8a],
        }
    }

    #[test]
    fn reopens_distinct_instances_of_a_single_game_build() -> Result<()> {
        let private = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let first = store.create(version())?;
        let second = store.create(version())?;
        assert_ne!(first.id(), second.id());
        fs::write(first.worlds().join("world"), b"test world")?;
        assert!(!second.worlds().join("world").exists());
        let reopened = Store::open(private.path())?.load(first.id())?;
        assert_eq!(reopened.game(), &version());
        assert!(reopened.mods().is_dir());
        assert_eq!(fs::read(reopened.worlds().join("world"))?, b"test world");
        Ok(())
    }

    #[test]
    fn catalogs_two_profiles_for_one_build_and_ignores_incomplete_import() -> Result<()> {
        let private = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let one = store.create(version())?;
        let two = store.create(version())?;
        let broken = store.create(version())?;
        let pending = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&store.root)?;
        fs::write(pending.path().join(MANIFEST), b"unfinished transaction")?;
        fs::write(broken.root.join(MANIFEST), b"damaged metadata")?;
        fs::write(one.worlds().join("world"), b"only profile one")?;
        fs::write(two.resource_packs().join("pack"), b"only profile two")?;

        let catalog = Store::open(private.path())?.list()?;
        let mut ids = [one.id(), two.id()];
        ids.sort_unstable();
        assert_eq!(
            catalog
                .instances
                .iter()
                .map(Instance::id)
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(catalog.unavailable.len(), 1);
        assert_eq!(catalog.unavailable[0].id, broken.id());
        assert!(!one.resource_packs().join("pack").exists());
        assert!(!two.worlds().join("world").exists());
        Ok(())
    }

    #[test]
    fn inert_archive_is_published_with_isolated_data_and_reopened() -> Result<()> {
        let private = tempfile::tempdir()?;
        let path = private.path().join("source.apks");
        fs::write(&path, b"archive bytes")?;
        let store = Store::open(private.path())?;
        let mut game = version();
        game.abis.clear();
        assert!(store.create(game.clone()).is_err());
        let first = store.archive_package(
            game.clone(),
            PackageKind::Apks,
            "source.apks".into(),
            2,
            &path,
            ArchiveSigner::ThirdParty,
        )?;
        let second = store.archive_package(
            game,
            PackageKind::Apks,
            "source.apks".into(),
            2,
            &path,
            ArchiveSigner::Unverified,
        )?;
        assert_ne!(first.id(), second.id());
        fs::write(first.worlds().join("example"), b"one")?;
        assert!(!second.worlds().join("example").exists());
        let unverified = store.load(second.id())?;
        assert_eq!(unverified.archived_package().unwrap().signer, ArchiveSigner::Unverified);
        assert_eq!(unverified.game().preferred_abi(&[Abi::Arm64V8a, Abi::X86_64]), None);
        assert_eq!(fs::read(&path)?, b"archive bytes");
        let reopened = store.load(first.id())?;
        assert_eq!(reopened.archived_package().unwrap().parts, 2);
        assert_eq!(
            reopened.archived_package().unwrap().signer,
            ArchiveSigner::ThirdParty
        );
        assert_eq!(fs::read(reopened.root.join("game.apks"))?, b"archive bytes");
        fs::write(reopened.root.join("game.apks"), b"broken")?;
        assert!(store.load(first.id()).is_err());
        assert_eq!(store.list()?.instances.len(), 1);
        Ok(())
    }

    #[test]
    fn selects_only_packaged_device_abis_in_device_order() {
        let game = version();
        assert_eq!(
            game.preferred_abi(&[Abi::Arm64V8a, Abi::X86_64]),
            Some(Abi::Arm64V8a)
        );
        assert_eq!(
            game.preferred_abi(&[Abi::ArmeabiV7a, Abi::X86_64]),
            Some(Abi::X86_64)
        );
        assert_eq!(game.preferred_abi(&[Abi::X86]), None);
        assert_eq!(game.preferred_abi(&[]), None);
    }

    #[test]
    fn rejects_invalid_duplicate_and_misbound_metadata() -> Result<()> {
        let private = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let mut invalid = version();
        invalid.abis.push(Abi::X86_64);
        assert!(store.create(invalid).is_err());
        assert_eq!(fs::read_dir(&store.root)?.count(), 0);
        let first = store.create(version())?;
        let second = store.create(version())?;
        fs::copy(first.root.join(MANIFEST), second.root.join(MANIFEST))?;
        assert!(
            store
                .load(second.id())
                .unwrap_err()
                .to_string()
                .contains("another instance")
        );
        Ok(())
    }

    #[test]
    fn rejects_oversized_manifest() -> Result<()> {
        let private = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let instance = store.create(version())?;
        File::create(instance.root.join(MANIFEST))?.set_len(MAX_MANIFEST_BYTES + 1)?;
        assert!(
            store
                .load(instance.id())
                .unwrap_err()
                .to_string()
                .contains("too large")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_instance_directories() -> Result<()> {
        let private = tempfile::tempdir()?;
        let external = tempfile::tempdir()?;
        let store = Store::open(private.path())?;
        let instance = store.create(version())?;
        fs::remove_dir(instance.mods())?;
        std::os::unix::fs::symlink(external.path(), instance.mods())?;
        assert!(
            store
                .load(instance.id())
                .unwrap_err()
                .to_string()
                .contains("not a plain directory")
        );
        Ok(())
    }
}
