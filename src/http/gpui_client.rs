use crate::http::proxy::clients::blocking_client;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::io::AsyncReadExt as _;
use gpui::http_client;
use gpui::http_client::HttpClient;
use sha2::{Digest as _, Sha256};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const IMAGE_CACHE_MAX_ITEM: u64 = 8 * 1024 * 1024;
const IMAGE_CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;
const IMAGE_CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
static IMAGE_CACHE_WRITES: AtomicUsize = AtomicUsize::new(0);

pub fn create() -> Arc<dyn HttpClient> {
    Arc::new(ReqwestClient::new())
}

struct ReqwestClient {
    user_agent: http_client::http::HeaderValue,
}

impl ReqwestClient {
    fn new() -> Self {
        Self {
            user_agent: http_client::http::HeaderValue::from_static("BMCBL"),
        }
    }
}

impl HttpClient for ReqwestClient {
    fn type_name(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        Some(&self.user_agent)
    }

    fn send(
        &self,
        request: http_client::Request<http_client::AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<http_client::Response<http_client::AsyncBody>>> {
        async move {
            let (parts, mut body) = request.into_parts();
            let url = parts.uri.to_string();
            let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;

            let mut body_bytes = Vec::new();
            body.read_to_end(&mut body_bytes).await?;

            send_on_io(method, url, parts.headers, body_bytes).await
        }
        .boxed()
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        None
    }
}

async fn send_on_io(
    method: reqwest::Method,
    url: String,
    headers: http_client::http::HeaderMap,
    body_bytes: Vec<u8>,
) -> anyhow::Result<http_client::Response<http_client::AsyncBody>> {
    crate::tasks::runtime::blocking::run_io(move || {
        build_blocking_response(method, url, headers, body_bytes)
    })
    .await
    .map_err(anyhow::Error::msg)?
}

fn build_blocking_response(
    method: reqwest::Method,
    url: String,
    headers: http_client::http::HeaderMap,
    body_bytes: Vec<u8>,
) -> anyhow::Result<http_client::Response<http_client::AsyncBody>> {
    let cache_path = (method == reqwest::Method::GET
        && body_bytes.is_empty()
        && headers
            .keys()
            .all(|name| *name == http_client::http::header::USER_AGENT))
    .then(|| image_cache_path(&url))
    .flatten();
    if let Some(bytes) = cache_path.as_deref().and_then(read_cached_image) {
        return Ok(http_client::Response::new(http_client::AsyncBody::from(
            bytes,
        )));
    }

    let client = blocking_client()
        .map_err(|error| anyhow::anyhow!("blocking client init failed: {error}"))?;
    let mut builder = client.request(method, url);
    for (name, value) in &headers {
        builder = builder.header(name, value);
    }
    if !body_bytes.is_empty() {
        builder = builder.body(body_bytes);
    }

    let response = builder.send()?;
    let status =
        http_client::StatusCode::from_u16(response.status().as_u16()).map_err(|error| {
            anyhow::anyhow!(
                "invalid status code {}: {}",
                response.status().as_u16(),
                error
            )
        })?;

    let mut output = http_client::Response::builder().status(status);
    for (name, value) in response.headers() {
        output = output.header(name, value);
    }

    let cacheable = response.status() == reqwest::StatusCode::OK
        && response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("image/"))
        && !response.headers().contains_key(reqwest::header::SET_COOKIE)
        && !response
            .headers()
            .get_all(reqwest::header::CACHE_CONTROL)
            .iter()
            .any(|value| {
                value.to_str().map_or(true, |value| {
                    value.split(',').any(|directive| {
                        let name = directive.trim().split('=').next().unwrap_or_default();
                        ["private", "no-cache", "no-store"]
                            .iter()
                            .any(|blocked| name.eq_ignore_ascii_case(blocked))
                    })
                })
            })
        && !response
            .headers()
            .get_all(reqwest::header::VARY)
            .iter()
            .any(|value| {
                value.to_str().map_or(true, |value| {
                    !value
                        .split(',')
                        .all(|header| header.trim().eq_ignore_ascii_case("accept-encoding"))
                })
            });
    let bytes = response.bytes()?;
    if cacheable && let Some(path) = cache_path {
        store_cached_image(&path, &bytes);
    }
    Ok(output.body(http_client::AsyncBody::from(bytes))?)
}

fn image_cache_path(url: &str) -> Option<PathBuf> {
    let url = url::Url::parse(url).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let key = hex::encode(Sha256::digest(url.as_str()));
    Some(crate::utils::file_ops::cache_subdir("catalog-images").join(format!("{key}.image")))
}

fn read_cached_image(path: &Path) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.len() == 0
        || metadata.len() > IMAGE_CACHE_MAX_ITEM
        || metadata.modified().ok()?.elapsed().ok()? > IMAGE_CACHE_MAX_AGE
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(IMAGE_CACHE_MAX_ITEM + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 == metadata.len()).then_some(bytes)
}

fn store_cached_image(path: &Path, bytes: &[u8]) {
    if bytes.is_empty() || bytes.len() as u64 > IMAGE_CACHE_MAX_ITEM {
        return;
    }
    let Some(directory) = path.parent() else {
        return;
    };
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.write_all(bytes)?;
        file.persist(path)?;
        Ok(())
    };
    if let Err(error) = write() {
        tracing::debug!(%error, "could not cache catalog image");
        return;
    }
    if IMAGE_CACHE_WRITES
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(16)
    {
        prune_image_cache(directory);
    }
}

fn prune_image_cache(directory: &Path) {
    let Ok(files) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = files
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "image" {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some((metadata.modified().ok()?, metadata.len(), path))
        })
        .collect();
    entries.sort_unstable_by(|left, right| right.0.cmp(&left.0));
    let mut retained = 0;
    for (index, (modified, bytes, path)) in entries.into_iter().enumerate() {
        if index >= 512
            || retained + bytes > IMAGE_CACHE_MAX_BYTES
            || modified
                .elapsed()
                .is_ok_and(|age| age > IMAGE_CACHE_MAX_AGE)
        {
            let _ = fs::remove_file(path);
        } else {
            retained += bytes;
        }
    }
}
