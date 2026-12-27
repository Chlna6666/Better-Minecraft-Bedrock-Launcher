//! Explicit Bedrock world snapshots; independent of GDK/Education account sync.
//! Storage selection is explicit; no launch or shutdown callbacks.
pub(super) mod archive;
mod http;
pub(crate) mod profiles;
pub(super) mod repository;
mod s3;
pub(crate) mod simulated;
mod webdav;

pub(crate) use repository::IncrementalStats;
pub(crate) use s3::S3Config;

use crate::core::version::{game_info::write_json_atomically, settings::read_json_object};
use super::paths::{BuildType, GameDataRoot, GameTargetDir};
use chrono::{Local, TimeZone, Utc};
use secrecy::zeroize::Zeroizing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Seek,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub(crate) fn remove_plaintext_credentials(object: &mut serde_json::Map<String, serde_json::Value>) {
    for field in [
        "custom_cloud_saves_webdav_username", "custom_cloud_saves_webdav_password",
        "custom_cloud_saves_s3_access_key", "custom_cloud_saves_s3_secret_key",
    ] {
        object.remove(field);
    }
}

pub(crate) fn apply_storage(
    object: &mut serde_json::Map<String, serde_json::Value>,
    profile: &profiles::Profile,
) -> Result<()> {
    remove_plaintext_credentials(object);
    for key in ["credential", "root", "webdav_endpoint", "webdav_prefix", "s3_endpoint",
        "s3_bucket", "s3_region", "s3_path_style", "s3_prefix"] {
        object.remove(&format!("custom_cloud_saves_{key}"));
    }
    object.entry("custom_cloud_saves_isolate_users").or_insert(true.into());
    let mut set = |field: &str, value| {
        object.insert(format!("custom_cloud_saves_{field}"), value);
    };
    match &profile.destination {
        Destination::Folder(directory) => set("root", directory.to_string_lossy().into_owned().into()),
        Destination::WebDav(url) => {
            set("credential", profile.credential_id()?.into());
            set("webdav_endpoint", url.clone().into());
            set("webdav_prefix", "bloader".into());
        }
        Destination::S3(config) => {
            set("credential", profile.credential_id()?.into());
            set("s3_endpoint", config.endpoint.clone().into());
            set("s3_bucket", config.bucket.clone().into());
            set("s3_region", config.region.clone().into());
            set("s3_path_style", config.path_style.into());
            set("s3_prefix", config.game_prefix().into());
        }
    }
    Ok(())
}

/// Key and sealed record exactly as the vault stores them, for a loader that
/// cannot read this OS keyring. It opens the record with the same
/// storage-bound AAD it uses for its own vault; plaintext never leaves here.
#[cfg(target_os = "linux")]
pub(crate) struct SealedMaterial {
    key: Zeroizing<Vec<u8>>,
    record: Zeroizing<Vec<u8>>,
}

#[cfg(target_os = "linux")]
impl SealedMaterial {
    const KEY_FIELD: &'static str = "cloud_saves_key_b64";
    const RECORD_FIELD: &'static str = "cloud_saves_record_b64";

    /// Session document fields carrying the sealed record over the loader's
    /// one-shot session channel.
    pub(crate) fn session_fields(&self) -> [(String, serde_json::Value); 2] {
        use base64::Engine as _;
        let encode = |bytes: &[u8]| {
            serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
        };
        [
            (Self::KEY_FIELD.to_owned(), encode(&self.key)),
            (Self::RECORD_FIELD.to_owned(), encode(&self.record)),
        ]
    }
}

/// Applies the launcher's storage selection to a BLoader config root before a
/// launch. `catalog` is only read when custom saves are enabled; `folder_root`
/// rewrites the folder backend location into the loader's path namespace.
/// Returns sealed credentials for remote backends.
#[cfg(target_os = "linux")]
pub(crate) fn apply_launch_storage(
    object: &mut serde_json::Map<String, serde_json::Value>,
    catalog: impl FnOnce() -> Result<profiles::Catalog>,
    mut folder_root: impl FnMut(&Path) -> Result<String>,
) -> Result<Option<SealedMaterial>> {
    remove_plaintext_credentials(object);
    if object
        .get("enable_custom_cloud_saves")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return Ok(None);
    }
    let catalog = catalog()?;
    let profile = catalog.selected().ok_or(Failure::Profile)?;
    apply_storage(object, profile)?;
    match &profile.destination {
        Destination::Folder(directory) => {
            let root = folder_root(directory)?;
            object.insert("custom_cloud_saves_root".into(), root.into());
            Ok(None)
        }
        Destination::WebDav(_) | Destination::S3(_) => vault::sealed_material(profile),
    }
}

/// Read BLoader custom XGameSave switches from an instance root config.json.
pub(crate) fn load_bloader_custom_cloud_flags(instance_dir: &Path) -> (bool, bool) {
    let text = fs::read_to_string(instance_dir.join("config.json")).unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({}));
    let enabled = value
        .get("enable_custom_cloud_saves")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let isolate = value
        .get("custom_cloud_saves_isolate_users")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    (enabled, isolate)
}

/// Update instance switches and remove obsolete plaintext credentials.
pub(crate) fn save_bloader_custom_cloud_flags(
    instance_dir: &Path,
    enabled: bool,
    isolate: bool,
) -> Result<()> {
    let path = instance_dir.join("config.json");
    let mut root = read_json_object(&path).map_err(|_| Failure::Storage)?;
    remove_plaintext_credentials(&mut root);
    let object = &mut root;
    object.insert("enable_custom_cloud_saves".into(), serde_json::Value::Bool(enabled));
    object.insert(
        "custom_cloud_saves_isolate_users".into(),
        serde_json::Value::Bool(isolate),
    );
    write_json_atomically(&path, &root).map_err(|_| Failure::Storage)
}

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Failure>;

/// Never surface HTTP bodies, URLs containing private path components or OS secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Endpoint,
    Authentication,
    Network,
    Response,
    AlreadyExists,
    Storage,
    UnsafePath,
    Busy,
    InvalidWorld,
    InvalidArchive,
    Integrity,
    Limit,
    Changed,
    CopyChanged,
    Profile,
    SnapshotName,
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            _ => Self::Storage,
        }
    }
}
impl From<zip::result::ZipError> for Failure {
    fn from(_: zip::result::ZipError) -> Self {
        Self::InvalidArchive
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Destination {
    Folder(PathBuf),
    WebDav(String),
    S3(S3Config),
}

impl Destination {
    pub fn normalized(self) -> Result<Self> {
        match self {
            Self::Folder(dir) if dir.is_absolute() => Ok(Self::Folder(dir)),
            Self::Folder(_) => Err(Failure::UnsafePath),
            Self::WebDav(address) => Connection::endpoint(&address).map(Self::WebDav),
            Self::S3(config) => config.validated().map(Self::S3),
        }
    }
}

pub(crate) struct Credentials {
    pub username: String,
    pub password: Zeroizing<String>,
}

#[derive(Clone)]
pub(crate) struct Connection {
    destination: Destination,
    auth: Option<Arc<Credentials>>,
}

impl Drop for Credentials {
    fn drop(&mut self) {
        use secrecy::zeroize::Zeroize as _;
        self.username.zeroize();
    }
}

impl profiles::Profile {
    fn credential_id(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&self.destination).map_err(|_| Failure::Profile)?;
        Ok(format!("{}-{}", self.id, hex::encode(Sha256::digest(bytes))))
    }

    pub(crate) fn restore_connection(&self) -> Result<Option<Connection>> {
        if let Destination::Folder(path) = &self.destination {
            return Ok(Some(Connection::folder(path.clone())));
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        return Ok(None);
        #[cfg(any(windows, target_os = "linux"))]
        vault::load(self)
    }
}

#[cfg(any(windows, target_os = "linux"))]
mod vault;

impl Connection {
    pub fn folder(path: PathBuf) -> Self {
        Self {
            destination: Destination::Folder(path),
            auth: None,
        }
    }
    pub fn endpoint(url: &str) -> Result<String> {
        webdav::endpoint(url).map(String::from)
    }
    pub fn webdav(url: &str, credentials: Credentials) -> Result<Self> {
        if credentials.username.is_empty()
            || credentials.username.contains(':')
            || credentials.username.chars().any(char::is_control)
            || credentials.password.is_empty()
        {
            return Err(Failure::Authentication);
        }
        Ok(Self {
            destination: Destination::WebDav(Self::endpoint(url)?),
            auth: Some(Arc::new(credentials)),
        })
    }
    pub fn s3(config: S3Config, credentials: Credentials) -> Result<Self> {
        let config = config.validated()?;
        s3::validate_auth(&credentials)?;
        Ok(Self {
            destination: Destination::S3(config),
            auth: Some(Arc::new(credentials)),
        })
    }

    pub fn test(&self) -> Result<()> {
        match &self.destination {
            Destination::Folder(folder) => archive::check_folder(folder),
            Destination::WebDav(url) => self.dav(url)?.test(),
            Destination::S3(config) => self.s3_client(config)?.test(),
        }
    }

    fn s3_client<'a>(&'a self, config: &'a S3Config) -> Result<s3::Client<'a>> {
        s3::Client::new(config, self.auth.as_deref().ok_or(Failure::Authentication)?)
    }

    fn dav(&self, url: &str) -> Result<webdav::Client<'_>> {
        webdav::Client::new(url, self.auth.as_deref().ok_or(Failure::Authentication)?)
    }
}

/// Portable namespaces separate instances and selected players; a local ID also
/// distinguishes installations of identically named instances on different drives.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    instance_id: String,
    prefix: String,
}

fn key(tag: &str, instance: &str, player: Option<&str>) -> String {
    let digest =
        Sha256::digest(format!("{tag}\0{instance}\0{}", player.unwrap_or_default()).as_bytes());
    hex::encode(&digest[..12])
}

impl Scope {
    pub fn new(instance: &str, directory: &str, player: Option<&str>) -> Self {
        let id = key("settings", directory, player);
        let namespace = key("world-v1", instance, player);
        Self {
            instance_id: id,
            prefix: format!("bmcbl-{namespace}-"),
        }
    }

    pub fn history(&self, store: &Connection) -> Result<Vec<Snapshot>> {
        let mut found: Vec<_> = repository::Store::new(store)?
            .names(&self.prefix)?
            .iter()
            .filter_map(|name| self.parse(name))
            .collect();
        found.sort_unstable_by(|a, b| b.filename.cmp(&a.filename));
        found.dedup_by(|a, b| a.filename == b.filename);
        Ok(found)
    }

    /// No index overwrite: every PUT has its own ID and content digest.
    pub fn upload(&self, store: &Connection, world: &Path, title: &str) -> Result<Snapshot> {
        repository::upload(self, store, world, title)
    }

    pub fn restore(&self, store: &Connection, entry: &Snapshot, dir: &Path) -> Result<PathBuf> {
        repository::restore(self, store, entry, dir)
    }

    #[cfg(test)]
    fn publish(&self, store: &Connection, mut zip: NamedTempFile, title: &str) -> Result<Snapshot> {
        let snapshot = self.snapshot(title, archive::digest(zip.as_file_mut())?);
        match &store.destination {
            Destination::Folder(dir) => {
                // tempfile calls MoveFileExW directly. A canonical (verbatim)
                // directory avoids MAX_PATH failures for long snapshot names.
                let dir = fs::canonicalize(dir)?;
                let mut tmp = NamedTempFile::new_in(&dir)?;
                zip.as_file_mut().rewind()?;
                std::io::copy(zip.as_file_mut(), tmp.as_file_mut())?;
                tmp.as_file().sync_all()?;
                if archive::digest(tmp.as_file_mut())? != snapshot.sha256 {
                    return Err(Failure::Integrity);
                }
                persist(tmp, &dir.join(&snapshot.filename))?;
            }
            Destination::WebDav(url) => store.dav(url)?.put(&snapshot.filename, zip.reopen()?)?,
            Destination::S3(config) => {
                store.s3_client(config)?.put(
                    &snapshot.filename,
                    &snapshot.sha256,
                    zip.reopen()?,
                )?;
            }
        }
        Ok(snapshot)
    }

    /// Returns a new, verified file only. Never unpack remotely supplied paths
    /// or write into a running instance. Import stays a separate user action.
    pub fn save_copy(&self, store: &Connection, entry: &Snapshot, dir: &Path) -> Result<PathBuf> {
        let row = self
            .parse(&entry.filename)
            .filter(|s| s.incremental.is_none())
            .ok_or(Failure::UnsafePath)?;
        archive::check_folder(dir)?;
        let output = dir.join(row.copy_name());
        if output.try_exists()? {
            return Err(Failure::AlreadyExists);
        }
        let physical = fs::canonicalize(dir)?;
        let mut tmp = NamedTempFile::new_in(&physical)?;
        match &store.destination {
            Destination::Folder(folder) => {
                archive::check_folder(folder)?;
                let input = folder.join(&row.filename);
                archive::check_file(&input)?;
                let file = archive::regular_file(&input)?;
                if file.metadata()?.len() > archive::MAX_ARCHIVE {
                    return Err(Failure::Limit);
                }
                archive::receive(file, tmp.as_file_mut())?;
            }
            Destination::WebDav(url) => store.dav(url)?.get(&row.filename, tmp.as_file_mut())?,
            Destination::S3(config) => store
                .s3_client(config)?
                .get(&row.filename, tmp.as_file_mut())?,
        }
        if archive::digest(tmp.as_file_mut())? != row.sha256 {
            return Err(Failure::Integrity);
        }
        tmp.as_file_mut().rewind()?;
        archive::verify(tmp.as_file_mut())?;
        tmp.as_file().sync_all()?;
        persist(tmp, &physical.join(row.copy_name()))?;
        Ok(output)
    }

    /// The user may have edited, replaced or moved the downloaded file while
    /// we were displaying the preview action. Only hand the verified copy to
    /// the standard import confirmation, never a different package type.
    pub fn preview(&self, entry: &Snapshot, path: PathBuf) -> Result<PathBuf> {
        let row = self.parse(&entry.filename).ok_or(Failure::UnsafePath)?;
        archive::check_folder(path.parent().ok_or(Failure::UnsafePath)?)?;
        let mut file = archive::regular_file(&path)?;
        if file.metadata()?.len() > archive::MAX_ARCHIVE
            || archive::digest(&mut file)? != row.sha256
        {
            return Err(Failure::CopyChanged);
        }
        file.rewind()?;
        let mut zip = zip::ZipArchive::new(file)?;
        let (kind, _, _, _) = crate::core::minecraft::import::analyze_archive(
            &mut zip,
            Path::new("snapshot.mcworld"),
        )
        .map_err(|_| Failure::InvalidWorld)?;
        if kind != crate::core::minecraft::import::ImportTargetType::World {
            return Err(Failure::InvalidWorld);
        }
        Ok(path)
    }

    #[cfg(test)]
    fn snapshot(&self, title: &str, sha256: String) -> Snapshot {
        let safe = title
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
            .take(44)
            .collect::<String>();
        let safe = &safe[..safe.floor_char_boundary(44)];
        let encoded = hex::encode(if safe.trim().is_empty() {
            "World"
        } else {
            safe.trim()
        });
        let millis = Utc::now().timestamp_millis();
        let id = Uuid::new_v4().simple();
        let filename = format!(
            "{}{millis:013}-{encoded}-{id}-{sha256}.mcworld",
            self.prefix
        );
        self.parse(&filename)
            .expect("generated snapshot name is valid")
    }

    fn directory_snapshot(
        &self,
        title: &str,
        sha: &str,
        world: &str,
        stats: &IncrementalStats,
    ) -> Result<Snapshot> {
        let title: String = title
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
            .collect();
        let shortened = title[..title.floor_char_boundary(20)].trim();
        let encoded = hex::encode(if shortened.is_empty() {
            "World"
        } else {
            shortened
        });
        let now = Utc::now().timestamp_millis();
        let id = Uuid::new_v4().simple().to_string();
        let delta = stats.delta.map_or(0, |v| ((v << 1) ^ (v >> 63)) as u64 + 1);
        let filename = format!(
            "{}{now:013}-{encoded}-{}-{sha}-{world}-{:x}-{delta:x}-{:x}.snapshot",
            self.prefix,
            &id[..16],
            stats.bytes,
            stats.transferred
        );
        self.parse(&filename).ok_or(Failure::InvalidArchive)
    }

    fn parse(&self, name: &str) -> Option<Snapshot> {
        let fields = name.strip_prefix(&self.prefix)?;
        let is_directory = fields.ends_with(".snapshot");
        let fields = if is_directory {
            fields.strip_suffix(".snapshot")?
        } else {
            fields.strip_suffix(".mcworld")?
        };
        let mut fields = fields.split('-');
        let stamp = fields.next()?;
        let text = fields.next()?;
        let id = fields.next()?;
        let sha = fields.next()?;
        let (incremental, world_id) = if is_directory {
            let world = fields.next()?;
            if world.len() != 24 || !world.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let number = |s: &str| {
                u64::from_str_radix(s, 16)
                    .ok()
                    .filter(|n| *n <= (32u64 << 30))
            };
            let bytes = number(fields.next()?)?;
            let delta = number(fields.next()?)?;
            let delta = (delta != 0).then(|| {
                let signed = delta - 1;
                ((signed >> 1) as i64) ^ -((signed & 1) as i64)
            });
            let transferred = number(fields.next()?)?;
            if transferred > bytes {
                return None;
            }
            (
                Some(IncrementalStats {
                    bytes,
                    delta,
                    transferred,
                }),
                Some(world.to_owned()),
            )
        } else {
            (None, None)
        };
        if fields.next().is_some()
            || stamp.len() != 13
            || !stamp.bytes().all(|b| b.is_ascii_digit())
            || text.is_empty()
            || text.len() > 88
            || id.len() != if is_directory { 16 } else { 32 }
            || sha.len() != 64
            || !id.bytes().chain(sha.bytes()).all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let title = String::from_utf8(hex::decode(text).ok()?).ok()?;
        if title.is_empty()
            || !title
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
        {
            return None;
        }
        let when = Local.timestamp_millis_opt(stamp.parse().ok()?).single()?;
        Some(Snapshot {
            title,
            date: when.format("%Y-%m-%d %H:%M:%S").to_string(),
            sha256: sha.to_owned(),
            filename: name.to_owned(),
            id: id[..8].to_owned(),
            incremental,
            world_id,
        })
    }
}

/// A picker can select only a native GDK local directory key, not a typed path
/// or a display name. This also avoids the generic scan's all-user fallback.
pub(crate) fn valid_player(folder: &str) -> bool {
    super::player_directory::is_shared(folder)
        || (!folder.is_empty()
            && folder.bytes().all(|b| b.is_ascii_digit())
            && folder.parse::<u64>().is_ok())
}

pub(crate) fn local_worlds(
    root: &GameDataRoot,
    selected: &str,
) -> Result<Vec<super::worlds::WorldSummary>> {
    if root.build_type != BuildType::Gdk || !valid_player(selected) {
        return Err(Failure::UnsafePath);
    }
    for dir in root.scan_dirs(GameTargetDir::MinecraftWorlds, Some(selected)) {
        if dir.try_exists()? {
            archive::directories(&dir)?;
        }
    }
    let mut worlds =
        super::worlds::list(root, Some(selected), false).map_err(|_| Failure::Storage)?;
    worlds.retain(|world| world.gdk_user.as_deref() == Some(selected));
    worlds.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.folder_name.cmp(&b.folder_name))
    });
    Ok(worlds)
}

/// Custom labels affect snapshot presentation only; directory IDs never come
/// from this input. The filename has a bounded, portable UTF-8 representation.
pub(crate) fn snapshot_title(alias: &str) -> Result<Option<&str>> {
    let alias = alias.trim();
    if alias.is_empty() {
        return Ok(None);
    }
    if alias.len() > 44
        || !alias
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
    {
        return Err(Failure::SnapshotName);
    }
    Ok(Some(alias))
}

fn persist(temp: NamedTempFile, dest: &Path) -> Result<()> {
    temp.persist_noclobber(dest)
        .map_err(|e| Failure::from(e.error))?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub title: String,
    pub date: String,
    pub sha256: String,
    filename: String,
    id: String,
    pub incremental: Option<IncrementalStats>,
    world_id: Option<String>,
}

impl Snapshot {
    pub fn copy_name(&self) -> String {
        format!(
            "{}-{}-{}.mcworld",
            self.title,
            self.date.replace([':', ' '], "-"),
            self.id
        )
    }
}
