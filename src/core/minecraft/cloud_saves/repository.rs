//! BMCBL's versioned directory snapshots. Object bytes are raw in format v1.
use super::*;
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
};
use tempfile::TempDir;

const CHUNK: usize = 256 * 1024;
const METADATA: u64 = 16 * 1024 * 1024;
const DATA: u64 = 16 * 1024 * 1024 * 1024;
const FILES: usize = 100_000;
const BLOCKS: usize = 165_536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IncrementalStats {
    pub bytes: u64,
    pub delta: Option<i64>,
    pub transferred: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    world: String,
    stats: IncrementalStats,
    files: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    size: u64,
    chunks: Vec<String>,
}

pub(super) enum Store<'a> {
    Folder(PathBuf),
    Dav(webdav::Client<'a>),
    S3(s3::Client<'a>),
}

impl<'a> Store<'a> {
    pub(super) fn new(connection: &'a Connection) -> Result<Self> {
        Ok(match &connection.destination {
            Destination::Folder(path) => {
                archive::check_folder(path)?;
                Self::Folder(fs::canonicalize(path)?)
            }
            Destination::WebDav(url) => Self::Dav(connection.dav(url)?),
            Destination::S3(cfg) => Self::S3(connection.s3_client(cfg)?),
        })
    }

    pub(super) fn names(&self, prefix: &str) -> Result<Vec<String>> {
        match self {
            Self::Dav(c) => c.list_names(prefix),
            Self::S3(c) => c.list_names(prefix),
            Self::Folder(root) => {
                let mut out = Vec::new();
                for item in fs::read_dir(root)? {
                    let item = item?;
                    let name = item.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if name.starts_with(prefix)
                        && (name.ends_with(".snapshot") || name.ends_with(".mcworld"))
                    {
                        archive::check_file(&item.path())?;
                        out.push(name.to_owned());
                        if out.len() > 10_000 {
                            return Err(Failure::Limit);
                        }
                    }
                }
                Ok(out)
            }
        }
    }

    fn has(&self, name: &str) -> Result<bool> {
        match self {
            Self::Dav(c) => c.has(name),
            Self::S3(c) => c.has(name),
            Self::Folder(root) => {
                let target = root.join(name);
                if target.try_exists()? {
                    archive::regular_file(&target)?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    fn put(&self, name: &str, sha: &str, input: &Path) -> Result<()> {
        match self {
            Self::Dav(c) => c.put(name, fs::File::open(input)?),
            Self::S3(c) => c.put(name, sha, fs::File::open(input)?),
            Self::Folder(root) => {
                let mut file = NamedTempFile::new_in(root)?;
                std::io::copy(&mut fs::File::open(input)?, file.as_file_mut())?;
                file.as_file().sync_all()?;
                persist(file, &root.join(name))
            }
        }
    }

    fn get(&self, name: &str, limit: u64) -> Result<Vec<u8>> {
        match self {
            Self::Folder(root) => {
                let mut buf = Vec::new();
                archive::regular_file(&root.join(name))?
                    .take(limit + 1)
                    .read_to_end(&mut buf)?;
                if buf.len() as u64 > limit {
                    return Err(Failure::Limit);
                }
                Ok(buf)
            }
            _ => {
                let mut temp = tempfile::tempfile()?;
                match self {
                    Self::Dav(c) => c.get_bounded(name, &mut temp, limit)?,
                    Self::S3(c) => c.get_bounded(name, &mut temp, limit)?,
                    _ => unreachable!(),
                }
                temp.rewind()?;
                let mut buf = Vec::new();
                temp.take(limit + 1).read_to_end(&mut buf)?;
                if buf.len() as u64 > limit {
                    return Err(Failure::Limit);
                }
                Ok(buf)
            }
        }
    }
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hash_key(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn object(scope: &Scope, hash: &str) -> String {
    format!("{}c-{hash}.block", scope.prefix)
}

fn validate_world(world: &Path, inventory: &archive::Inventory) -> Result<()> {
    archive::validate_level(archive::regular_file(&world.join("level.dat"))?)?;
    let pointer = archive::manifest_path(archive::regular_file(&world.join("db/CURRENT"))?)?;
    if inventory.get(&pointer).is_none_or(|(n, _)| *n == 0) {
        return Err(Failure::InvalidWorld);
    }
    Ok(())
}

fn stage(
    world: &Path,
    dir: &Path,
    idle: impl Fn() -> Result<()>,
) -> Result<(BTreeMap<String, Entry>, BTreeMap<String, u64>)> {
    idle()?;
    if !world
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|s| s.eq_ignore_ascii_case("minecraftWorlds"))
    {
        return Err(Failure::InvalidWorld);
    }
    archive::directories(&world.join("db"))?;
    let root = fs::canonicalize(world)?;
    let lock = world.join("db/LOCK");
    let held = if lock.try_exists()? {
        let file = archive::regular_file(&lock).map_err(|_| Failure::Busy)?;
        file.try_lock().map_err(|_| Failure::Busy)?;
        Some(file)
    } else {
        None
    };
    let before = archive::inventory(world)?;
    validate_world(world, &before)?;
    let mut files = BTreeMap::new();
    let mut blocks = BTreeMap::new();
    let mut buffer = vec![0; CHUNK];
    for (name, &(size, _)) in &before {
        let path = world.join(name);
        if !fs::canonicalize(&path)?.starts_with(&root) {
            return Err(Failure::UnsafePath);
        }
        let mut file = archive::regular_file(&path)?;
        let mut chunks = Vec::new();
        let mut remaining = size;
        while remaining != 0 {
            let n = remaining.min(CHUNK as u64) as usize;
            file.read_exact(&mut buffer[..n])
                .map_err(|_| Failure::Changed)?;
            remaining -= n as u64;
            let hash = digest(&buffer[..n]);
            if !blocks.contains_key(&hash) {
                if blocks.len() >= BLOCKS {
                    return Err(Failure::Limit);
                }
                fs::write(dir.join(&hash), &buffer[..n])?;
                blocks.insert(hash.clone(), n as u64);
            }
            chunks.push(hash);
        }
        if file.read(&mut buffer[..1])? != 0 {
            return Err(Failure::Changed);
        }
        files.insert(name.clone(), Entry { size, chunks });
    }
    idle()?;
    if before != archive::inventory(world)? || held.is_some() != lock.try_exists()? {
        return Err(Failure::Changed);
    }
    Ok((files, blocks))
}

pub(super) fn upload(
    scope: &Scope,
    connection: &Connection,
    world: &Path,
    title: &str,
) -> Result<Snapshot> {
    let store = Store::new(connection)?;
    upload_with(scope, &store, world, title, archive::game_closed)
}

fn upload_with(
    scope: &Scope,
    store: &Store<'_>,
    world: &Path,
    title: &str,
    idle: impl Fn() -> Result<()>,
) -> Result<Snapshot> {
    if let Store::Folder(dir) = store
        && dir.starts_with(fs::canonicalize(world)?)
    {
        return Err(Failure::UnsafePath);
    }
    let tmp = TempDir::new()?;
    let (files, blocks) = stage(world, tmp.path(), idle)?;
    let world_id = key(
        "directory-v1",
        world
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or(Failure::InvalidWorld)?,
        None,
    );
    let previous = store
        .names(&scope.prefix)?
        .iter()
        .filter_map(|n| scope.parse(n))
        .filter(|s| s.world_id.as_deref() == Some(&world_id))
        .max_by(|a, b| a.filename.cmp(&b.filename));
    let bytes = files.values().map(|f| f.size).sum::<u64>();
    let mut stats = IncrementalStats {
        bytes,
        delta: previous
            .and_then(|s| s.incremental)
            .map(|s| bytes as i64 - s.bytes as i64),
        transferred: 0,
    };
    for (hash, size) in blocks {
        let name = object(scope, &hash);
        if !store.has(&name)? {
            match store.put(&name, &hash, &tmp.path().join(&hash)) {
                Ok(()) => stats.transferred += size,
                Err(Failure::AlreadyExists) => {
                    let raw = store.get(&name, size)?;
                    if raw.len() as u64 != size || digest(&raw) != hash {
                        return Err(Failure::Integrity);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
    let manifest = Manifest {
        version: 1,
        world: world_id,
        stats,
        files,
    };
    manifest.validate()?;
    let content = serde_json::to_vec(&manifest).map_err(|_| Failure::Storage)?;
    if content.len() as u64 > METADATA {
        return Err(Failure::Limit);
    }
    let sha = digest(&content);
    let row = scope.directory_snapshot(title, &sha, &manifest.world, &manifest.stats)?;
    let path = tmp.path().join("manifest");
    fs::write(&path, content)?;
    // Publication is the final operation; incomplete uploads leave only
    // unreferenced blocks, never a partially published history entry.
    store.put(&row.filename, &sha, &path)?;
    Ok(row)
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        if self.version != 1
            || self.files.len() > FILES
            || self.stats.bytes > DATA
            || self.stats.transferred > self.stats.bytes
        {
            return Err(Failure::Limit);
        }
        let mut unique = HashSet::new();
        let mut total = 0u64;
        let mut chunks = 0usize;
        for (name, file) in &self.files {
            archive::safe_path(name)?;
            if name.eq_ignore_ascii_case("db/LOCK") || !unique.insert(name.to_lowercase()) {
                return Err(Failure::UnsafePath);
            }
            total = total.checked_add(file.size).ok_or(Failure::Limit)?;
            chunks = chunks
                .checked_add(file.chunks.len())
                .ok_or(Failure::Limit)?;
            if total > DATA
                || chunks > BLOCKS
                || file.size.div_ceil(CHUNK as u64) != file.chunks.len() as u64
                || !file.chunks.iter().all(|h| hash_key(h))
            {
                return Err(Failure::InvalidArchive);
            }
        }
        if total != self.stats.bytes {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

pub(super) fn restore(
    scope: &Scope,
    connection: &Connection,
    entry: &Snapshot,
    dir: &Path,
) -> Result<PathBuf> {
    let store = Store::new(connection)?;
    restore_with(scope, &store, entry, dir)
}

fn restore_with(scope: &Scope, store: &Store<'_>, entry: &Snapshot, dir: &Path) -> Result<PathBuf> {
    let entry = scope.parse(&entry.filename).ok_or(Failure::UnsafePath)?;
    let stats = entry.incremental.as_ref().ok_or(Failure::InvalidArchive)?;
    archive::check_folder(dir)?;
    let dir = fs::canonicalize(dir)?;
    let raw = store.get(&entry.filename, METADATA)?;
    if digest(&raw) != entry.sha256 {
        return Err(Failure::Integrity);
    }
    let manifest: Manifest = serde_json::from_slice(&raw).map_err(|_| Failure::InvalidArchive)?;
    manifest.validate()?;
    if &manifest.stats != stats || entry.world_id.as_deref() != Some(&manifest.world) {
        return Err(Failure::Integrity);
    }
    let staged = TempDir::new_in(&dir)?;
    let cache = TempDir::new()?;
    let mut verified = HashSet::new();
    for (name, file) in &manifest.files {
        let path = staged.path().join(name);
        fs::create_dir_all(path.parent().ok_or(Failure::UnsafePath)?)?;
        let mut out = fs::File::create_new(&path)?;
        let mut left = file.size;
        for hash in &file.chunks {
            let size = left.min(CHUNK as u64);
            let cached = cache.path().join(hash);
            if verified.insert(hash.clone()) {
                let block = store.get(&object(scope, hash), size)?;
                if block.len() as u64 != size || digest(&block) != *hash {
                    return Err(Failure::Integrity);
                }
                fs::write(&cached, block)?;
            }
            let mut block = fs::File::open(&cached)?;
            if block.metadata()?.len() != size || std::io::copy(&mut block, &mut out)? != size {
                return Err(Failure::Integrity);
            }
            left -= size;
        }
        out.sync_all()?;
    }
    let files = archive::inventory(staged.path())?;
    validate_world(staged.path(), &files)?;
    let dest = dir.join(format!("BMCBL-{}-{}", entry.id, Uuid::new_v4().simple()));
    // The random destination never contains a user-chosen path. On Windows
    // MoveFileEx without REPLACE_EXISTING provides no-clobber publication.
    move_directory(staged.path(), &dest)?;
    Ok(dest)
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Publish a verified directory with Windows no-replace rename"
)]
pub(in crate::core::minecraft) fn move_directory(source: &Path, dest: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW},
        core::PCWSTR,
    };
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (s, d) = (wide(source), wide(dest));
    // SAFETY: live, NUL-terminated paths; same parent and no replace flag.
    unsafe { MoveFileExW(PCWSTR(s.as_ptr()), PCWSTR(d.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|_| Failure::Storage)
}
#[cfg(target_os = "linux")]
pub(in crate::core::minecraft) fn move_directory(source: &Path, dest: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, dest, RenameFlags::NOREPLACE)
        .map_err(|err| Failure::from(std::io::Error::from_raw_os_error(err.raw_os_error())))
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(in crate::core::minecraft) fn move_directory(_source: &Path, _dest: &Path) -> Result<()> {
    Err(Failure::Storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn content(path: &Path) -> BTreeMap<String, String> {
        archive::inventory(path)
            .unwrap()
            .keys()
            .map(|name| (name.clone(), digest(&fs::read(path.join(name)).unwrap())))
            .collect()
    }

    #[test]
    #[ignore = "scripts/test-cloud-saves-tls.py --repository provides loopback credentials and ephemeral CA"]
    fn test_private_tls() {
        use secrecy::zeroize::Zeroizing;
        let port = std::env::var("BMCBL_TEST_DAV_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let pem = std::env::var("BMCBL_TEST_DAV_CA").unwrap();
        let ca = || reqwest::Certificate::from_pem(pem.as_bytes()).unwrap();
        let dav = Credentials {
            username: "fixture".into(),
            password: Zeroizing::new("fixture-password".into()),
        };
        let s3 = Credentials {
            username: "BMCBLFIXTURE".into(),
            password: Zeroizing::new("fixture-s3-secret".into()),
        };
        let config = S3Config {
            endpoint: format!("https://127.0.0.1:{port}/"),
            bucket: "sandbox".into(),
            region: "us-east-1".into(),
            prefix: "test/worlds".into(),
            path_style: true,
        };
        let stores = [
            Store::Dav(
                webdav::Client::private_tls(
                    &format!("https://127.0.0.1:{port}/saves/"),
                    &dav,
                    ca(),
                )
                .unwrap(),
            ),
            Store::S3(s3::Client::private_tls(&config, &s3, ca()).unwrap()),
        ];
        for store in stores {
            let temp = TempDir::new().unwrap();
            let export = TempDir::new().unwrap();
            let world = super::super::tests::sample(temp.path());
            let scope = Scope::new("RepoTLS", "fixture", Some("1"));
            let a = upload_with(&scope, &store, &world, "first", || Ok(())).unwrap();
            let b = upload_with(&scope, &store, &world, "repeat", || Ok(())).unwrap();
            assert_eq!(b.incremental.as_ref().unwrap().transferred, 0);
            assert_eq!(store.names(&scope.prefix).unwrap().len(), 2);
            assert_eq!(
                content(&world),
                content(&restore_with(&scope, &store, &a, export.path()).unwrap())
            );
            assert_eq!(
                content(&world),
                content(&restore_with(&scope, &store, &b, export.path()).unwrap())
            );
        }
    }

    #[test]
    fn directory_versions_deduplicate_and_restore_without_archive() {
        let src = TempDir::new().unwrap();
        let remote = TempDir::new().unwrap();
        let restored = TempDir::new().unwrap();
        let world = super::super::tests::sample(src.path());
        let conn = Connection::folder(remote.path().to_owned());
        let store = Store::new(&conn).unwrap();
        let scope = Scope::new("proof", "fixture", Some("1"));
        let extra = world.join("fixture.bin");
        fs::write(&extra, vec![17; CHUNK * 3]).unwrap();
        let a = upload_with(&scope, &store, &world, "first", || Ok(())).unwrap();
        let identical = upload_with(&scope, &store, &world, "repeat", || Ok(())).unwrap();
        assert_eq!(identical.incremental.as_ref().unwrap().transferred, 0);
        assert_eq!(identical.incremental.as_ref().unwrap().delta, Some(0));
        let before = content(&world);
        let mut revised = fs::read(&extra).unwrap();
        revised[CHUNK + 5] = 42;
        fs::write(&extra, revised).unwrap();
        let b = upload_with(&scope, &store, &world, "second", || Ok(())).unwrap();
        assert_eq!(b.incremental.as_ref().unwrap().transferred, CHUNK as u64);
        assert_eq!(scope.history(&conn).unwrap().len(), 3);
        assert!(
            fs::read_dir(remote.path())
                .unwrap()
                .all(|e| e.unwrap().path().extension().unwrap() != "mcworld")
        );
        let r1 = restore(&scope, &conn, &a, restored.path()).unwrap();
        assert_eq!(before, content(&r1));
        let r2 = restore(&scope, &conn, &b, restored.path()).unwrap();
        assert_eq!(content(&world), content(&r2));
        assert_ne!(r1, r2);

        let manifest: Manifest =
            serde_json::from_slice(&store.get(&b.filename, METADATA).unwrap()).unwrap();
        let hash = &manifest.files["fixture.bin"].chunks[1];
        let path = remote.path().join(object(&scope, hash));
        fs::write(&path, vec![0; CHUNK]).unwrap();
        assert_eq!(
            restore(&scope, &conn, &b, restored.path()),
            Err(Failure::Integrity)
        );
        fs::remove_file(path).unwrap();
        assert!(restore(&scope, &conn, &b, restored.path()).is_err());
        assert_eq!(fs::read_dir(restored.path()).unwrap().count(), 2);
        assert_eq!(content(&world), content(&r2));
    }
}
