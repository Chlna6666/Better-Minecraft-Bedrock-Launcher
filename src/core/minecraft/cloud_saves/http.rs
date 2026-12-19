//! Shared fail-closed transport for explicitly configured HTTPS storage.
use super::{Failure, Result, archive};
use reqwest::{
    StatusCode,
    blocking::{Client, ClientBuilder, RequestBuilder, Response},
    redirect::Policy,
};
use std::{fs::File, io::Read, time::Duration};
use url::Url;

pub(super) const LIST_LIMIT: u64 = 4 * 1024 * 1024;

pub(super) fn endpoint(raw: &str) -> Result<Url> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) || raw.contains('\\') {
        return Err(Failure::Endpoint);
    }
    let url = Url::parse(raw.trim()).map_err(|_| Failure::Endpoint)?;
    if url.scheme() != "https"
        || !url.has_host()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Failure::Endpoint);
    }
    Ok(url)
}

pub(super) fn builder() -> ClientBuilder {
    Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(3600))
        .no_gzip()
        .no_deflate()
        .no_zstd()
}

pub(super) fn connect() -> Result<Client> {
    builder()
        .https_only(true)
        .build()
        .map_err(|_| Failure::Network)
}

pub(super) fn send(req: RequestBuilder, required: StatusCode) -> Result<Response> {
    let response = req.send().map_err(|_| Failure::Network)?;
    match response.status() {
        code if code == required => Ok(response),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Authentication),
        StatusCode::PRECONDITION_FAILED => Err(Failure::AlreadyExists),
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::INSUFFICIENT_STORAGE => Err(Failure::Limit),
        _ => Err(Failure::Response),
    }
}

pub(super) fn list(req: RequestBuilder, code: StatusCode) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    send(req.timeout(Duration::from_secs(30)), code)?
        .take(LIST_LIMIT + 1)
        .read_to_end(&mut body)
        .map_err(|_| Failure::Network)?;
    if body.len() as u64 > LIST_LIMIT {
        return Err(Failure::Limit);
    }
    Ok(body)
}

pub(super) fn download(req: RequestBuilder, output: &mut File) -> Result<()> {
    download_bounded(req, output, archive::MAX_ARCHIVE)
}

pub(super) fn download_bounded(req: RequestBuilder, output: &mut File, limit: u64) -> Result<()> {
    let response = send(req, StatusCode::OK)?;
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(Failure::Limit);
    }
    archive::receive_bounded(response, output, limit)
}

pub(super) fn object_name(name: &str) -> Result<&str> {
    if name.len() <= 255
        && (name.ends_with(".mcworld")
            || (name.starts_with("bmcbl-")
                && (name.ends_with(".snapshot") || name.ends_with(".block"))))
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        Ok(name)
    } else {
        Err(Failure::UnsafePath)
    }
}

pub(super) fn exists(req: RequestBuilder) -> Result<bool> {
    match req
        .timeout(Duration::from_secs(30))
        .send()
        .map_err(|_| Failure::Network)?
        .status()
    {
        StatusCode::OK => Ok(true),
        StatusCode::NOT_FOUND => Ok(false),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Authentication),
        _ => Err(Failure::Response),
    }
}
