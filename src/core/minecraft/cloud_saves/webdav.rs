//! A collection selected by the user, not a server-discovery client.
//! Only PROPFIND Depth:1, conditional PUT, and GET of reconstructed child URLs.
#[cfg(test)]
use super::archive;
use super::{Credentials, Failure, Result, Scope, Snapshot, http};
use quick_xml::{Reader, events::Event};
use reqwest::{
    Method, StatusCode,
    blocking::{Client as Http, RequestBuilder},
};
#[cfg(test)]
use std::time::Duration;
use std::{cell::Cell, fs::File};
use url::Url;

pub(super) fn endpoint(raw: &str) -> Result<Url> {
    let mut base = http::endpoint(raw)?;
    if !base.path().ends_with('/') {
        base.path_segments_mut()
            .map_err(|_| Failure::Endpoint)?
            .push("");
    }
    Ok(base)
}

pub(super) struct Client<'a> {
    http: Http,
    base: Url,
    auth: &'a Credentials,
    block_collection_ready: Cell<bool>,
}

impl<'a> Client<'a> {
    pub fn new(address: &str, auth: &'a Credentials) -> Result<Self> {
        let base = endpoint(address)?;
        Ok(Self {
            http: http::connect()?,
            base,
            auth,
            block_collection_ready: Cell::new(false),
        })
    }
    #[cfg(test)]
    pub(super) fn loopback(port: u16, auth: &'a Credentials) -> Self {
        Self {
            http: http::builder()
                .no_proxy()
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap(),
            base: Url::parse(&format!("http://127.0.0.1:{port}/dav/")).unwrap(),
            auth,
            block_collection_ready: Cell::new(false),
        }
    }
    #[cfg(test)]
    pub(super) fn private_tls(
        address: &str,
        auth: &'a Credentials,
        ca: reqwest::Certificate,
    ) -> Result<Self> {
        let mut client = Self::new(address, auth)?;
        client.http = http::builder()
            .https_only(true)
            .timeout(Duration::from_secs(5))
            .tls_certs_only([ca])
            .build()
            .map_err(|_| Failure::Network)?;
        Ok(client)
    }
    fn block_collection(&self) -> Result<Url> {
        self.base
            .join("bmcbl-blocks/")
            .map_err(|_| Failure::Endpoint)
    }
    fn ensure_block_collection(&self) -> Result<()> {
        if self.block_collection_ready.get() {
            return Ok(());
        }
        let method = Method::from_bytes(b"MKCOL").map_err(|_| Failure::Response)?;
        let resp = self
            .http
            .request(method, self.block_collection()?)
            .basic_auth(&self.auth.username, Some(self.auth.password.as_str()))
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .map_err(|_| Failure::Network)?;
        match resp.status() {
            StatusCode::CREATED | StatusCode::METHOD_NOT_ALLOWED => {
                self.block_collection_ready.set(true);
                Ok(())
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Authentication),
            _ => Err(Failure::Response),
        }
    }
    fn request(&self, method: Method, filename: Option<&str>) -> Result<RequestBuilder> {
        let mut url = self.base.clone();
        if let Some(name) = filename {
            // The server never supplies the request URL (including on redirect).
            let name = http::object_name(name)?;
            if name.ends_with(".block") {
                url = self.block_collection()?;
            }
            url.path_segments_mut()
                .map_err(|_| Failure::Endpoint)?
                .pop_if_empty()
                .push(name);
        }
        Ok(self
            .http
            .request(method, url)
            .basic_auth(&self.auth.username, Some(self.auth.password.as_str())))
    }
    fn propfind(&self, depth: &'static str) -> Result<Vec<u8>> {
        let method = Method::from_bytes(b"PROPFIND").map_err(|_| Failure::Response)?;
        let req = self
            .request(method, None)?
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/></D:prop></D:propfind>"#);
        http::list(req, StatusCode::MULTI_STATUS)
    }
    pub fn test(&self) -> Result<()> {
        parse_names(&self.base, "", &self.propfind("0")?)?;
        Ok(())
    }
    pub fn history(&self, scope: &Scope) -> Result<Vec<Snapshot>> {
        Ok(self
            .list_names(&scope.prefix)?
            .iter()
            .filter_map(|name| scope.parse(name))
            .collect())
    }

    pub fn list_names(&self, prefix: &str) -> Result<Vec<String>> {
        parse_names(&self.base, prefix, &self.propfind("1")?)
    }

    pub fn has(&self, name: &str) -> Result<bool> {
        http::exists(self.request(Method::HEAD, Some(name))?)
    }

    pub fn get_bounded(&self, name: &str, output: &mut File, limit: u64) -> Result<()> {
        http::download_bounded(self.request(Method::GET, Some(name))?, output, limit)
    }
    pub fn put(&self, name: &str, file: File) -> Result<()> {
        if http::object_name(name)?.ends_with(".block") {
            self.ensure_block_collection()?;
        }
        let req = self
            .request(Method::PUT, Some(name))?
            .header("If-None-Match", "*")
            .header("Content-Type", "application/octet-stream")
            .body(file);
        http::send(req, StatusCode::CREATED)?;
        Ok(())
    }
    pub fn get(&self, name: &str, output: &mut File) -> Result<()> {
        http::download(self.request(Method::GET, Some(name))?, output)
    }

    fn request_key(&self, method: Method, key: &str) -> Result<RequestBuilder> {
        if key.is_empty()
            || key.len() > 2048
            || key.starts_with('/')
            || key.contains('\\')
            || key.split('/').any(|segment| {
                segment.is_empty()
                    || segment == "."
                    || segment == ".."
                    || segment.chars().any(|c| c.is_control() || matches!(c, '?' | '#'))
            })
        {
            return Err(Failure::UnsafePath);
        }
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| Failure::Endpoint)?;
            segments.pop_if_empty();
            for segment in key.split('/') {
                segments.push(segment);
            }
        }
        Ok(self
            .http
            .request(method, url)
            .basic_auth(&self.auth.username, Some(self.auth.password.as_str())))
    }

    pub(super) fn get_key_bounded(
        &self,
        key: &str,
        output: &mut File,
        limit: u64,
    ) -> Result<()> {
        http::download_bounded(self.request_key(Method::GET, key)?, output, limit)
    }

    pub(super) fn delete_key(&self, key: &str) -> Result<()> {
        let response = self
            .request_key(Method::DELETE, key)?
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .map_err(|_| Failure::Network)?;
        match response.status() {
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Authentication),
            _ => Err(Failure::Response),
        }
    }

    fn propfind_entries(&self, relative_dir: &str) -> Result<Vec<(String, bool)>> {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| Failure::Endpoint)?;
            segments.pop_if_empty();
            for segment in relative_dir.split('/').filter(|s| !s.is_empty()) {
                if segment == "." || segment == ".." {
                    return Err(Failure::UnsafePath);
                }
                segments.push(segment);
            }
            segments.push("");
        }
        let method = Method::from_bytes(b"PROPFIND").map_err(|_| Failure::Response)?;
        let req = self
            .http
            .request(method, url)
            .basic_auth(&self.auth.username, Some(self.auth.password.as_str()))
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/></D:prop></D:propfind>"#);
        let body = http::list(req, StatusCode::MULTI_STATUS)?;
        parse_tree(&self.base, &body)
    }

    /// Recursively discover BLoader simulated container directories in the
    /// selected collection. Returns keys relative to the collection root,
    /// each ending in `/containers/<hex>` (without `/meta.json`).
    pub(super) fn list_simulated_containers(&self) -> Result<Vec<String>> {
        let mut pending = vec![String::new()];
        let mut visited = std::collections::HashSet::new();
        let mut containers = std::collections::BTreeSet::new();
        let mut directories = 0usize;
        while let Some(dir) = pending.pop() {
            if !visited.insert(dir.clone()) {
                continue;
            }
            directories += 1;
            if directories > 2048 {
                return Err(Failure::Limit);
            }
            for (entry, is_collection) in self.propfind_entries(&dir)? {
                if entry.is_empty() {
                    continue;
                }
                if is_collection {
                    if entry.split('/').any(|part| part == "blobs") {
                        continue;
                    }
                    if entry.matches('/').count() <= 8 {
                        pending.push(entry);
                    }
                    continue;
                }
                let Some(base) = entry.strip_suffix("/meta.json") else {
                    continue;
                };
                let segments = base.split('/').collect::<Vec<_>>();
                if segments.len() >= 3
                    && segments[segments.len() - 2] == "containers"
                    && segments[segments.len() - 1].len() % 2 == 0
                    && segments[segments.len() - 1]
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit())
                {
                    containers.insert(base.to_string());
                }
            }
        }
        Ok(containers.into_iter().collect())
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                output.push(((high << 4) | low) as u8);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn parse_tree(base: &Url, data: &[u8]) -> Result<Vec<(String, bool)>> {
    let mut xml = Reader::from_reader(data);
    xml.config_mut().trim_text(true);
    let base_path = percent_decode(base.path());
    let base_path = if base_path.ends_with('/') {
        base_path
    } else {
        format!("{base_path}/")
    };
    let mut entries = Vec::new();
    let mut in_response = false;
    let mut in_href = false;
    let mut collection = false;
    let mut href = String::new();
    loop {
        match xml.read_event().map_err(|_| Failure::Response)? {
            Event::Start(element) => match element.local_name().as_ref() {
                b"response" => {
                    in_response = true;
                    in_href = false;
                    collection = false;
                    href.clear();
                }
                b"href" if in_response => in_href = true,
                b"collection" if in_response => collection = true,
                _ => {}
            },
            Event::Empty(element) => {
                if in_response && element.local_name().as_ref() == b"collection" {
                    collection = true;
                }
            }
            Event::Text(value) if in_href => {
                if value.len() > 4096 {
                    return Err(Failure::Limit);
                }
                let text = std::str::from_utf8(value.as_ref()).map_err(|_| Failure::Response)?;
                href.push_str(text);
            }
            Event::End(element) => match element.local_name().as_ref() {
                b"href" => in_href = false,
                b"response" => {
                    in_response = false;
                    if href.is_empty() {
                        continue;
                    }
                    let Ok(url) = base.join(href.trim()) else {
                        continue;
                    };
                    if url.origin() != base.origin()
                        || url.query().is_some()
                        || url.fragment().is_some()
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        continue;
                    }
                    let path = percent_decode(url.path());
                    let is_collection = collection || path.ends_with('/');
                    let trimmed = path.trim_end_matches('/');
                    let base_trimmed = base_path.trim_end_matches('/');
                    if trimmed == base_trimmed {
                        continue;
                    }
                    let prefix = format!("{base_trimmed}/");
                    if let Some(relative) = trimmed.strip_prefix(&prefix)
                        && !relative.is_empty()
                    {
                        entries.push((relative.to_string(), is_collection));
                        if entries.len() > 20_000 {
                            return Err(Failure::Limit);
                        }
                    }
                }
                _ => {}
            },
            Event::DocType(_) => return Err(Failure::Response),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(entries)
}

fn parse_names(base: &Url, prefix: &str, data: &[u8]) -> Result<Vec<String>> {
    let mut xml = Reader::from_reader(data);
    xml.config_mut().trim_text(true);
    let mut out = Vec::new();
    let mut tags = Vec::new();
    let mut root = false;
    loop {
        match xml.read_event().map_err(|_| Failure::Response)? {
            Event::Start(v) => {
                let tag = v.local_name();
                if tags.is_empty() {
                    if root || tag.as_ref() != b"multistatus" {
                        return Err(Failure::Response);
                    }
                    root = true;
                }
                if tags.len() >= 24 {
                    return Err(Failure::Limit);
                }
                tags.push(tag.as_ref().to_vec());
            }
            Event::End(_) => {
                tags.pop().ok_or(Failure::Response)?;
            }
            Event::Text(value)
                if tags.len() == 3 && tags[1] == b"response" && tags[2] == b"href" =>
            {
                let href = std::str::from_utf8(value.as_ref()).map_err(|_| Failure::Response)?;
                if href.len() > 4096 {
                    return Err(Failure::Limit);
                }
                let Ok(url) = base.join(href) else { continue };
                if url.origin() != base.origin()
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    continue;
                }
                if let Some(name) = url.path().strip_prefix(base.path())
                    && name.starts_with(prefix)
                    && http::object_name(name).is_ok()
                {
                    out.push(name.to_owned());
                    if out.len() > 10000 {
                        return Err(Failure::Limit);
                    }
                }
            }
            Event::DocType(_) => return Err(Failure::Response),
            Event::Eof => break,
            _ => {}
        }
    }
    if !tags.is_empty() || !root {
        return Err(Failure::Response);
    }
    Ok(out)
}

#[cfg(test)]
#[test]
#[ignore = "run scripts/test-cloud-saves-tls.py with a disposable loopback CA"]
fn test_private_tls() {
    use secrecy::zeroize::Zeroizing;
    use std::io::Seek;
    let port = std::env::var("BMCBL_TEST_DAV_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let ca = reqwest::Certificate::from_pem(std::env::var("BMCBL_TEST_DAV_CA").unwrap().as_bytes())
        .unwrap();
    let auth = Credentials {
        username: "fixture".into(),
        password: Zeroizing::new("fixture-password".into()),
    };
    let scope = Scope::new("TLS", "QA", None);
    let path = format!("https://127.0.0.1:{port}/saves/");
    let mut client = Client::new(&path, &auth).unwrap();
    // No unauthenticated requests, no machine-level CA installation.
    client.http = http::builder()
        .https_only(true)
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    assert_eq!(client.history(&scope), Err(Failure::Network));
    client.http = http::builder()
        .https_only(true)
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .tls_certs_only([ca])
        .build()
        .unwrap();
    client.test().unwrap();
    assert!(client.history(&scope).unwrap().is_empty());
    let root = tempfile::tempdir().unwrap();
    let sample = super::tests::sample(root.path());
    let mut zip = archive::package_checked(&sample, || Ok(())).unwrap();
    let snap = scope.snapshot("Synthetic", archive::digest(zip.as_file_mut()).unwrap());
    client.put(&snap.filename, zip.reopen().unwrap()).unwrap();
    assert_eq!(client.history(&scope).unwrap(), [snap.clone()]);
    let mut received = tempfile::tempfile().unwrap();
    client.get(&snap.filename, &mut received).unwrap();
    assert_eq!(archive::digest(&mut received).unwrap(), snap.sha256);
    received.rewind().unwrap();
    archive::verify(&mut received).unwrap();
    let name = "bmcbl-transport-block.block";
    assert!(!client.has(name).unwrap());
    let mut fixture = tempfile::tempfile().unwrap();
    std::io::Write::write_all(&mut fixture, b"payload").unwrap();
    fixture.rewind().unwrap();
    client.put(name, fixture.try_clone().unwrap()).unwrap();
    fixture.rewind().unwrap();
    assert_eq!(client.put(name, fixture), Err(Failure::AlreadyExists));
    assert!(client.has(name).unwrap());
    assert!(client.list_names("bmcbl-transport-").unwrap().is_empty());
    let mut object = tempfile::tempfile().unwrap();
    assert_eq!(
        client.get_bounded(name, &mut object, 2),
        Err(Failure::Limit)
    );
    client.get_bounded(name, &mut object, 7).unwrap();
    assert_eq!(object.metadata().unwrap().len(), 7);
    client.base = endpoint(&format!("https://127.0.0.1:{port}/redirect/")).unwrap();
    assert_eq!(client.history(&scope), Err(Failure::Response));
}
