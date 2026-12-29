//! Disk cache for anonymous public image GETs. This format is independent of
//! the previous URL-only cache, which did not preserve HTTP freshness rules.
use super::{ImageResponse, MAX_BYTES, Representation, registry_icon};
use reqwest::{StatusCode, Url, blocking::RequestBuilder, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_AGE: u64 = 24 * 60 * 60;
const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 16 * 1024;
static WRITES: AtomicUsize = AtomicUsize::new(0);

#[derive(Serialize, Deserialize)]
struct Metadata {
    expires: u64,
    stored: u64,
    max_age: u64,
    content_type: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

pub(super) struct Entry {
    metadata: Metadata,
    bytes: Vec<u8>,
}

/// Callers have already ensured neither identity-bearing headers nor signed
/// query strings can reach this cache. A URL hash never includes credentials.
pub(super) fn path(directory: &Path, url: &Url) -> PathBuf {
    let key = hex::encode(Sha256::digest(url.as_str()));
    directory.join(format!("{key}.image"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn header_string(headers: &header::HeaderMap, key: header::HeaderName) -> Option<String> {
    let value = headers.get(key)?.to_str().ok()?;
    (value.len() <= 2048).then(|| value.to_owned())
}

fn positive_metadata(headers: &header::HeaderMap, bytes: &[u8]) -> Option<Metadata> {
    if headers.contains_key(header::SET_COOKIE)
        || headers.contains_key(header::WWW_AUTHENTICATE)
        || headers.contains_key(header::PROXY_AUTHENTICATE)
        || headers.contains_key(header::PRAGMA)
    {
        return None;
    }
    // Authorization is always absent and content encodings are transparently
    // decoded into a single representation. Every other vary key is unknown.
    for value in headers.get_all(header::VARY).iter() {
        if !value.to_str().ok()?.split(',').all(|key| {
            matches!(
                key.trim().to_ascii_lowercase().as_str(),
                "authorization" | "accept-encoding"
            )
        }) {
            return None;
        }
    }
    let mut max_age = None;
    for value in headers.get_all(header::CACHE_CONTROL).iter() {
        for directive in value.to_str().ok()?.split(',') {
            let directive = directive.trim();
            let (name, parameter) = directive
                .split_once('=')
                .map_or((directive, None), |(name, value)| {
                    (name.trim(), Some(value.trim()))
                });
            match name.to_ascii_lowercase().as_str() {
                "max-age" => {
                    let age = parameter?.trim_matches('"').parse::<u64>().ok()?;
                    if max_age.replace(age).is_some() {
                        return None;
                    }
                }
                // Conservative: do not persist no-cache (even with a
                // validator), no-store/private, or unknown extensions.
                "public"
                | "immutable"
                | "must-revalidate"
                | "proxy-revalidate"
                | "no-transform"
                | "s-maxage"
                | "stale-if-error"
                | "stale-while-revalidate" => {}
                _ => return None,
            }
        }
    }
    let max_age = max_age?.min(MAX_AGE);
    let content_type = header_string(headers, header::CONTENT_TYPE)?;
    if !valid_image(&content_type, bytes) {
        return None;
    }
    let stored = now();
    let age = match headers.get(header::AGE) {
        Some(value) => value.to_str().ok()?.parse::<u64>().ok()?,
        None => 0,
    };
    let age = match headers.get(header::DATE) {
        Some(value) => {
            let date = chrono::DateTime::parse_from_rfc2822(value.to_str().ok()?)
                .ok()?
                .timestamp();
            age.max(stored.saturating_sub(date.max(0) as u64))
        }
        None => age,
    };
    let etag = header_string(headers, header::ETAG);
    let last_modified = header_string(headers, header::LAST_MODIFIED);
    // No validator or usable freshness means there is no caching benefit.
    if age >= max_age && etag.is_none() && last_modified.is_none() {
        return None;
    }
    Some(Metadata {
        expires: stored.saturating_add(max_age.saturating_sub(age)),
        stored,
        max_age,
        content_type,
        etag,
        last_modified,
    })
}

fn valid_image(content_type: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return false;
    }
    match content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        "image/x-icon" | "image/vnd.microsoft.icon" => bytes.starts_with(&[0, 0, 1, 0]),
        _ => false,
    }
}

impl Entry {
    pub(super) fn from_response(response: &ImageResponse) -> Option<Self> {
        if response.status != StatusCode::OK {
            return None;
        }
        let metadata = positive_metadata(&response.headers, &response.bytes)?;
        Some(Self {
            metadata,
            bytes: response.bytes.clone(),
        })
    }

    pub(super) fn fresh(&self) -> bool {
        let now = now();
        now >= self.metadata.stored && now < self.metadata.expires
    }

    pub(super) fn conditional_request(&self, mut request: RequestBuilder) -> RequestBuilder {
        if let Some(etag) = &self.metadata.etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        } else if let Some(last_modified) = &self.metadata.last_modified {
            request = request.header(header::IF_MODIFIED_SINCE, last_modified);
        }
        request
    }

    pub(super) fn revalidate(&mut self, headers: &header::HeaderMap) -> bool {
        if self.metadata.etag.is_none() && self.metadata.last_modified.is_none() {
            return false;
        }
        let mut combined = headers.clone();
        // A 304 refresh inherits omitted representation metadata.
        let fields = [
            (
                header::CONTENT_TYPE,
                Some(self.metadata.content_type.clone()),
            ),
            (
                header::CACHE_CONTROL,
                Some(format!("max-age={}", self.metadata.max_age)),
            ),
            (header::ETAG, self.metadata.etag.clone()),
            (header::LAST_MODIFIED, self.metadata.last_modified.clone()),
        ];
        for (name, value) in fields {
            if !combined.contains_key(&name)
                && let Some(value) = value
                && let Ok(value) = header::HeaderValue::from_str(&value)
            {
                combined.insert(name, value);
            }
        }
        let Some(metadata) = positive_metadata(&combined, &self.bytes) else {
            return false;
        };
        self.metadata = metadata;
        true
    }

    pub(super) fn response(self) -> ImageResponse {
        let mut headers = header::HeaderMap::new();
        if let Ok(value) = header::HeaderValue::from_str(&self.metadata.content_type) {
            headers.insert(header::CONTENT_TYPE, value);
        }
        ImageResponse {
            status: StatusCode::OK,
            headers,
            bytes: self.bytes,
        }
    }
}

pub(super) fn read(path: &Path, representation: Representation) -> Option<Entry> {
    let limit = representation.max_bytes();
    let mut file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > limit + MAX_METADATA_BYTES as u64 + 4 {
        return None;
    }
    let mut len = [0; 4];
    file.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_METADATA_BYTES {
        return None;
    }
    let mut metadata = vec![0; len];
    file.read_exact(&mut metadata).ok()?;
    let metadata: Metadata = serde_json::from_slice(&metadata).ok()?;
    let now = now();
    if metadata.stored > now
        || now.saturating_sub(metadata.stored) > MAX_AGE
        || metadata.max_age > MAX_AGE
        || metadata.expires > metadata.stored.saturating_add(metadata.max_age)
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    let valid = match representation {
        Representation::Raster => valid_image(&metadata.content_type, &bytes),
        Representation::RegistryIcon => registry_icon::valid(&metadata.content_type, &bytes),
    };
    if !valid {
        return None;
    }
    Some(Entry { metadata, bytes })
}

pub(super) fn write(path: &Path, entry: &Entry) {
    let Some(directory) = path.parent() else {
        return;
    };
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        let metadata = serde_json::to_vec(&entry.metadata)?;
        if metadata.len() > MAX_METADATA_BYTES {
            return Err(std::io::Error::other(
                "public image metadata exceeds size limit",
            ));
        }
        file.write_all(&(metadata.len() as u32).to_le_bytes())?;
        file.write_all(&metadata)?;
        file.write_all(&entry.bytes)?;
        file.persist(path)?;
        Ok(())
    };
    if write().is_err() {
        // Failure to write this disposable cache must not fail image loading.
        return;
    }
    if WRITES.fetch_add(1, Ordering::Relaxed).is_multiple_of(16) {
        prune(directory);
    }
}

pub(super) fn remove(path: &Path) {
    let _ = fs::remove_file(path);
}

fn prune(directory: &Path) {
    let Ok(files) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = files
        .filter_map(Result::ok)
        .filter_map(|file| {
            let path = file.path();
            if path.extension()? != "image" {
                return None;
            }
            let metadata = file.metadata().ok()?;
            Some((metadata.modified().ok()?, metadata.len(), path))
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mut retained = 0;
    for (index, (modified, size, path)) in entries.into_iter().enumerate() {
        if index >= 512
            || retained + size > MAX_TOTAL_BYTES
            || modified
                .elapsed()
                .is_ok_and(|age| age > Duration::from_secs(MAX_AGE))
        {
            remove(&path);
        } else {
            retained += size;
        }
    }
}
