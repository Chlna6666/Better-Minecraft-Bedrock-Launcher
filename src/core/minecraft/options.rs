//! Lossless, account-scoped editor for Bedrock's colon-delimited settings file.
use super::{
    cloud_saves::archive,
    paths::{BuildType, GameDataRoot},
};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub(crate) mod schema;
pub(crate) mod vocabulary;
use schema::{Field, Version};
const MAX: usize = 1024 * 1024;
const BOM: &str = "\u{feff}";
static WRITE: Mutex<()> = Mutex::new(());
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub root: GameDataRoot,
    pub user: Option<String>,
    pub version: Version,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Missing,
    Unsafe,
    Busy,
    Changed,
    Encoding,
    Storage,
    Invalid(usize),
    Protected(usize),
    Duplicate(usize),
}
type Result<T> = std::result::Result<T, Error>;
fn io_error(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::NotFound {
        Error::Missing
    } else {
        Error::Storage
    }
}
impl Target {
    fn path(&self) -> Result<PathBuf> {
        let mut path = self.root.path.to_path_buf();
        let mut parts = vec![];
        if self.root.build_type == BuildType::Gdk {
            let id = self.user.as_deref().ok_or(Error::Unsafe)?;
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                || id.eq_ignore_ascii_case("shared")
            {
                return Err(Error::Unsafe);
            }
            parts.extend(["Users", id]);
        } else if self.user.is_some() {
            return Err(Error::Unsafe);
        }
        parts.extend(["games", "com.mojang", "minecraftpe"]);
        for part in std::iter::once("").chain(parts) {
            path.push(part);
            let meta = fs::symlink_metadata(&path).map_err(io_error)?;
            if !meta.is_dir() || archive::link(&meta) {
                return Err(Error::Unsafe);
            }
        }
        Ok(path.join("options.txt"))
    }
}
#[derive(Clone)]
pub(crate) struct Document {
    pub target: Target,
    pub original: Arc<str>,
    bom: bool,
}
fn read(path: &Path) -> Result<String> {
    let m = fs::symlink_metadata(path).map_err(io_error)?;
    if archive::link(&m) || !m.is_file() || m.len() > MAX as u64 {
        return Err(Error::Unsafe);
    }
    let f = archive::regular_file(path).map_err(|_| Error::Unsafe)?;
    let mut buf = Vec::new();
    f.take(MAX as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(io_error)?;
    if buf.len() > MAX || buf.contains(&0) {
        return Err(Error::Encoding);
    }
    String::from_utf8(buf).map_err(|_| Error::Encoding)
}
pub(crate) fn load(target: Target) -> Result<Document> {
    let text = read(&target.path()?)?;
    let bom = text.starts_with(BOM);
    Ok(Document {
        target,
        original: Arc::from(text.strip_prefix(BOM).unwrap_or(&text)),
        bom,
    })
}
fn line(l: &str) -> Option<(&str, &str)> {
    let (k, v) = l.split_once(':')?;
    if k.is_empty() || k.trim() != k || k.chars().any(char::is_control) {
        return None;
    }
    Some((k, v))
}
fn reserved(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    k == "last_minecraft_id"
        || k == "last_title_account_id"
        || k.contains("passcode")
        || k.contains("password")
        || k.contains("credential")
        || k.contains("secret")
        || k.starts_with("options_version_")
        || k.ends_with("_uuid")
        || k == "last_xuid"
        || k.contains("token")
        || k.contains("identity")
        || k.contains("xuid")
        || k.starts_with("old_game_version_")
        || k.starts_with("game_has") && k.contains("xbl")
}
fn rows(text: &str) -> HashMap<&str, Vec<(usize, &str)>> {
    let mut map = HashMap::<_, Vec<_>>::new();
    for (i, l) in text.lines().enumerate() {
        if let Some((k, v)) = line(l) {
            map.entry(k).or_default().push((i + 1, v));
        }
    }
    map
}
pub(crate) fn fields(text: &str, version: Version) -> Vec<(&'static Field, &str)> {
    let map = rows(text);
    schema::FIELDS
        .iter()
        .filter_map(|f| {
            let vals = map.get(f.key)?;
            (f.available(version) && vals.len() == 1).then(|| (f, vals[0].1))
        })
        .collect()
}
/// Ambiguous, duplicate and account/credential records are deliberately not offered in the single-field editor.
pub(crate) fn other_rows<'a>(
    text: &'a str,
    typed: &std::collections::HashSet<&'static str>,
) -> Vec<(&'a str, &'a str)> {
    let mut values: Vec<_> = rows(text)
        .into_iter()
        .filter(|(key, vs)| !typed.contains(key) && !reserved(key) && vs.len() == 1)
        .map(|(key, vs)| (key, vs[0].1))
        .collect();
    values.sort_unstable_by(|a, b| a.0.cmp(b.0));
    values
}
pub(crate) fn replace(text: &str, key: &str, value: &str) -> Option<String> {
    if value.contains(['\r', '\n', '\0']) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut found = false;
    for l in text.split_inclusive('\n') {
        let bare = l
            .strip_suffix("\r\n")
            .or_else(|| l.strip_suffix('\n'))
            .unwrap_or(l);
        if line(bare).is_some_and(|(k, _)| k == key) {
            if found {
                return None;
            }
            found = true;
            out.push_str(key);
            out.push(':');
            out.push_str(value);
            out.push_str(&l[bare.len()..]);
        } else {
            out.push_str(l)
        }
    }
    found.then_some(out)
}
pub(crate) fn validate(doc: &Document, text: &str) -> Result<()> {
    if text.trim().is_empty() || text.len() > MAX || text.contains(['\0', '\u{feff}']) {
        return Err(Error::Invalid(1));
    }
    let before = rows(&doc.original);
    let after = rows(text);
    let mut opaque = HashMap::new();
    for l in doc
        .original
        .lines()
        .filter(|l| !l.is_empty() && line(l).is_none())
    {
        *opaque.entry(l).or_insert(0usize) += 1;
    }
    for (n, l) in text.lines().enumerate() {
        if l.is_empty() {
            continue;
        }
        if l.contains('\r') {
            return Err(Error::Invalid(n + 1));
        }
        let Some((k, v)) = line(l) else {
            if let Some(count) = opaque.get_mut(l)
                && *count > 0
            {
                *count -= 1;
                continue;
            }
            return Err(Error::Invalid(n + 1));
        };
        let was = before.get(k);
        if after[k].len() > 1
            && !was.is_some_and(|a| a.iter().map(|p| p.1).eq(after[k].iter().map(|p| p.1)))
        {
            return Err(Error::Duplicate(n + 1));
        }
        if was.is_some_and(|xs| xs.iter().any(|x| x.1 == v)) {
            continue;
        }
        if reserved(k) {
            return Err(Error::Protected(n + 1));
        }
        if let Some(f) = schema::FIELDS.iter().find(|f| f.key == k)
            && (!f.available(doc.target.version) || was.is_none() || !f.kind.valid(v))
        {
            return Err(Error::Invalid(n + 1));
        }
    }
    for (k, old) in before.iter().filter(|(k, _)| reserved(k)) {
        if !after
            .get(k)
            .is_some_and(|vals| vals.iter().map(|p| p.1).eq(old.iter().map(|p| p.1)))
        {
            return Err(Error::Protected(old[0].0));
        }
    }
    Ok(())
}
fn stage(
    dir: &Path,
    bytes: &[u8],
    permissions: fs::Permissions,
) -> Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    tmp.write_all(bytes).map_err(io_error)?;
    tmp.as_file()
        .set_permissions(permissions)
        .map_err(io_error)?;
    tmp.as_file().sync_all().map_err(io_error)?;
    Ok(tmp)
}
pub(crate) fn save(doc: &Document, text: &str) -> Result<()> {
    save_checked(doc, text, || {
        archive::game_closed().map_err(|_| Error::Busy)
    })
}
fn save_checked(doc: &Document, text: &str, idle: impl Fn() -> Result<()>) -> Result<()> {
    validate(doc, text)?;
    let _lock = WRITE.lock().map_err(|_| Error::Storage)?;
    idle()?;
    let path = doc.target.path()?;
    let original = if doc.bom {
        format!("{BOM}{}", doc.original)
    } else {
        doc.original.to_string()
    };
    if read(&path)? != original {
        return Err(Error::Changed);
    }
    if text == doc.original.as_ref() {
        return Ok(());
    }
    let dir = path.parent().ok_or(Error::Unsafe)?;
    let backup = dir.join("options.txt.bmcbl.bak");
    match fs::symlink_metadata(&backup) {
        Ok(m) if archive::link(&m) || !m.is_file() => return Err(Error::Unsafe),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_error(e)),
        _ => {}
    }
    let perms = fs::metadata(&path).map_err(io_error)?.permissions();
    if perms.readonly() {
        return Err(Error::Storage);
    }
    let emitted = if doc.bom {
        format!("{BOM}{text}")
    } else {
        text.to_owned()
    };
    let tmp = stage(dir, emitted.as_bytes(), perms.clone())?;
    let back = stage(dir, original.as_bytes(), perms)?;
    idle()?;
    if doc.target.path()? != path || read(&path)? != original {
        return Err(Error::Changed);
    }
    back.persist(&backup).map_err(|e| io_error(e.error))?;
    tmp.persist(&path).map_err(|e| io_error(e.error))?;
    Ok(())
}
#[cfg(test)]
mod tests;
