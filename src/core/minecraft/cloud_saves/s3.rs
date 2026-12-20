//! The limited S3 REST surface we need: ListObjectsV2, conditional PutObject,
//! GetObject. Credentials and endpoints only come from the selected profile.
use super::{Credentials, Failure, Result, Scope, Snapshot, http};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use quick_xml::{Reader, escape::unescape, events::Event};
use reqwest::{
    Method, StatusCode,
    blocking::{Client as Http, RequestBuilder},
    header::{AUTHORIZATION, CONTENT_LENGTH, HeaderValue, IF_NONE_MATCH},
};
use secrecy::zeroize::Zeroizing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs::File, io::Seek};
use url::{Position, Url};

const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const MAX_PUT_SIZE: u64 = 5_000_000_000;
const MAX_LIST_PAGES: usize = 50;
const MAX_HISTORY: usize = 10_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub prefix: String,
    pub path_style: bool,
}

impl S3Config {
    pub(super) fn game_prefix(&self) -> String {
        self.key("bloader")
    }

    pub(super) fn validated(mut self) -> Result<Self> {
        let endpoint = http::endpoint(&self.endpoint)?;
        self.bucket = self.bucket.trim().to_owned();
        self.region = self.region.trim().to_owned();
        self.prefix = self.prefix.trim().trim_matches('/').to_owned();
        let component = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && s.as_bytes()[0].is_ascii_alphanumeric()
                && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
        };
        if endpoint.path() != "/"
            || !(3..=63).contains(&self.bucket.len())
            || !self.bucket.split('.').all(component)
            || self.bucket.parse::<std::net::Ipv4Addr>().is_ok()
            || self.region.len() > 64
            || !component(&self.region)
            || self.prefix.len() > 256
            || (!self.prefix.is_empty()
                && !self.prefix.split('/').all(|s| {
                    !s.is_empty()
                        && s != "."
                        && s != ".."
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                }))
            || (!self.path_style && (endpoint.domain().is_none() || self.bucket.contains('.')))
        {
            return Err(Failure::Endpoint);
        }
        self.endpoint = endpoint.into();
        Ok(self)
    }

    fn base(&self) -> Result<Url> {
        let mut url = Url::parse(&self.endpoint).map_err(|_| Failure::Endpoint)?;
        if self.path_style {
            url.set_path(&format!("/{}", self.bucket));
        } else {
            let domain = url.domain().ok_or(Failure::Endpoint)?;
            let host = format!("{}.{}", self.bucket, domain);
            url.set_host(Some(&host)).map_err(|_| Failure::Endpoint)?;
        }
        Ok(url)
    }

    fn key(&self, filename: &str) -> String {
        if self.prefix.is_empty() {
            filename.to_owned()
        } else {
            format!("{}/{filename}", self.prefix)
        }
    }
}

pub(super) fn validate_auth(auth: &Credentials) -> Result<()> {
    if auth.username.is_empty()
        || auth.username.len() > 128
        || !auth
            .username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        || auth.password.is_empty()
        || auth.password.len() > 256
        || !auth.password.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Failure::Authentication);
    }
    Ok(())
}

pub(super) struct Client<'a> {
    http: Http,
    config: &'a S3Config,
    auth: &'a Credentials,
    base: Url,
}

impl<'a> Client<'a> {
    pub(super) fn new(config: &'a S3Config, auth: &'a Credentials) -> Result<Self> {
        Ok(Self {
            http: http::connect()?,
            config,
            auth,
            base: config.base()?,
        })
    }

    #[cfg(test)]
    pub(super) fn private_tls(
        config: &'a S3Config,
        auth: &'a Credentials,
        ca: reqwest::Certificate,
    ) -> Result<Self> {
        let mut client = Self::new(config, auth)?;
        client.http = http::builder()
            .https_only(true)
            .timeout(std::time::Duration::from_secs(5))
            .tls_certs_only([ca])
            .build()
            .map_err(|_| Failure::Network)?;
        Ok(client)
    }

    fn request(
        &self,
        method: Method,
        object: Option<&str>,
        query: &str,
        payload: &str,
    ) -> Result<RequestBuilder> {
        let key = match object {
            Some(name) => {
                let name = http::object_name(name)?;
                Some(if name.ends_with(".block") {
                    self.config.key(&format!("bmcbl-blocks/{name}"))
                } else {
                    self.config.key(name)
                })
            }
            None => None,
        };
        self.request_with_key(method, key.as_deref(), query, payload)
    }

    fn request_with_key(
        &self,
        method: Method,
        key: Option<&str>,
        query: &str,
        payload: &str,
    ) -> Result<RequestBuilder> {
        let mut url = self.base.clone();
        if let Some(key) = key {
            if key.is_empty()
                || key.len() > 1024
                || key.starts_with('/')
                || key.ends_with('/')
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
            let path = format!("{}/{}", url.path().trim_end_matches('/'), key);
            url.set_path(&path);
        }
        if !query.is_empty() {
            url.set_query(Some(query));
        }
        let host = &url[Position::BeforeHost..Position::AfterPort];
        let is_put = method == Method::PUT;
        let (date, signed) = sign(
            &method,
            host,
            url.path(),
            query,
            payload,
            &self.config.region,
            self.auth,
            Utc::now(),
        );
        let mut header = HeaderValue::from_str(&signed).map_err(|_| Failure::Authentication)?;
        header.set_sensitive(true);
        let mut request = self
            .http
            .request(method, url)
            .header("x-amz-date", date)
            .header("x-amz-content-sha256", payload)
            .header(AUTHORIZATION, header);
        if is_put {
            request = request.header(IF_NONE_MATCH, "*");
        }
        Ok(request)
    }

    /// Read only the configured game's namespace.
    pub(super) fn list_raw(&self) -> Result<Vec<String>> {
        let mut rows = Vec::new();
        let mut token: Option<String> = None;
        let mut seen = HashSet::new();
        for _ in 0..MAX_LIST_PAGES {
            let prefix = format!("{}/", self.config.game_prefix());
            let page = self.page(&prefix, "500", token.as_deref())?;
            for key in page.keys {
                if !key.starts_with(&prefix) || key.len() > 1024
                    || key.starts_with('/')
                    || key.contains('\\')
                    || key
                        .split('/')
                        .any(|segment| segment.is_empty() || segment == "." || segment == ".." || segment.chars().any(char::is_control))
                {
                    continue;
                }
                rows.push(key);
                if rows.len() > 50_000 {
                    return Err(Failure::Limit);
                }
            }
            let Some(next) = page.next else {
                return Ok(rows);
            };
            if !seen.insert(next.clone()) {
                return Err(Failure::Response);
            }
            token = Some(next);
        }
        Err(Failure::Limit)
    }

    pub(super) fn get_key_bounded(&self, key: &str, output: &mut File, limit: u64) -> Result<()> {
        http::download_bounded(
            self.request_with_key(Method::GET, Some(key), "", EMPTY_HASH)?,
            output,
            limit,
        )
    }

    pub(super) fn delete_key(&self, key: &str) -> Result<()> {
        let response = self
            .request_with_key(Method::DELETE, Some(key), "", EMPTY_HASH)?
            .send()
            .map_err(|_| Failure::Network)?;
        match response.status() {
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Failure::Authentication),
            _ => Err(Failure::Response),
        }
    }

    fn page(&self, prefix: &str, max_keys: &str, token: Option<&str>) -> Result<Page> {
        let mut pairs = vec![
            ("list-type", "2"),
            ("max-keys", max_keys),
            ("prefix", prefix),
        ];
        if let Some(token) = token {
            pairs.push(("continuation-token", token));
        }
        let req = self.request(Method::GET, None, &query(&pairs), EMPTY_HASH)?;
        parse_page(&http::list(req, StatusCode::OK)?)
    }

    /// Test the selected bucket/prefix without reading or uploading a save.
    pub(super) fn test(&self) -> Result<()> {
        self.page(&self.config.key("bmcbl-"), "1", None)?;
        Ok(())
    }

    pub(super) fn history(&self, scope: &Scope) -> Result<Vec<Snapshot>> {
        Ok(self
            .list_names(&scope.prefix)?
            .iter()
            .filter_map(|name| scope.parse(name))
            .collect())
    }

    pub(super) fn has(&self, name: &str) -> Result<bool> {
        http::exists(self.request(Method::HEAD, Some(name), "", EMPTY_HASH)?)
    }

    pub(super) fn get_bounded(&self, name: &str, output: &mut File, limit: u64) -> Result<()> {
        http::download_bounded(
            self.request(Method::GET, Some(name), "", EMPTY_HASH)?,
            output,
            limit,
        )
    }

    pub(super) fn list_names(&self, prefix: &str) -> Result<Vec<String>> {
        let queried_prefix = self.config.key(prefix);
        let path_prefix = self.config.key("");
        let mut rows = Vec::new();
        let mut token = None;
        let mut seen = HashSet::new();
        for _ in 0..MAX_LIST_PAGES {
            let page = self.page(&queried_prefix, "500", token.as_deref())?;
            for object in page.keys {
                if let Some(name) = object.strip_prefix(&path_prefix)
                    && name.starts_with(prefix)
                    && http::object_name(name).is_ok()
                {
                    rows.push(name.to_owned());
                    if rows.len() > MAX_HISTORY {
                        return Err(Failure::Limit);
                    }
                }
            }
            let Some(next) = page.next else {
                return Ok(rows);
            };
            if !seen.insert(next.clone()) {
                return Err(Failure::Response);
            }
            token = Some(next);
        }
        Err(Failure::Limit)
    }

    pub(super) fn put(&self, name: &str, sha256: &str, mut file: File) -> Result<()> {
        let len = file.metadata()?.len();
        if len > MAX_PUT_SIZE {
            return Err(Failure::Limit);
        }
        file.rewind()?;
        http::send(
            self.request(Method::PUT, Some(name), "", sha256)?
                .header(CONTENT_LENGTH, len)
                .header("Content-Type", "application/octet-stream")
                .body(file),
            StatusCode::OK,
        )?;
        Ok(())
    }

    pub(super) fn get(&self, name: &str, file: &mut File) -> Result<()> {
        http::download(self.request(Method::GET, Some(name), "", EMPTY_HASH)?, file)
    }
}

fn query(pairs: &[(&str, &str)]) -> String {
    let encode = |s: &str| {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                out.push(char::from(b));
            } else {
                write!(out, "%{b:02X}").expect("writing to String");
            }
        }
        out
    };
    let mut parts: Vec<_> = pairs.iter().map(|(k, v)| (encode(k), encode(v))).collect();
    parts.sort_unstable();
    parts
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn sign(
    method: &Method,
    host: &str,
    path: &str,
    query: &str,
    payload: &str,
    region: &str,
    auth: &Credentials,
    now: DateTime<Utc>,
) -> (String, String) {
    const ALGORITHM: &str = "AWS4-HMAC-SHA256";
    let day = now.format("%Y%m%d");
    let date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let condition = if method == Method::PUT {
        "if-none-match:*\n"
    } else {
        ""
    };
    let condition_name = if method == Method::PUT {
        "if-none-match;"
    } else {
        ""
    };
    let names = format!("host;{condition_name}x-amz-content-sha256;x-amz-date");
    let scope = format!("{day}/{region}/s3/aws4_request");
    let canonical = format!(
        "{method}\n{path}\n{query}\nhost:{host}\n{condition}x-amz-content-sha256:{payload}\nx-amz-date:{date}\n\n{names}\n{payload}"
    );
    let hash = hex::encode(Sha256::digest(canonical));
    let seed = Zeroizing::new(format!("AWS4{}", auth.password.as_str()));
    let hmac = |key: &[u8], value: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(value.as_bytes());
        let bytes: [u8; 32] = mac.finalize().into_bytes().into();
        Zeroizing::new(bytes)
    };
    let day_key = hmac(seed.as_bytes(), &day.to_string());
    let region_key = hmac(day_key.as_slice(), region);
    let service_key = hmac(region_key.as_slice(), "s3");
    let signing_key = hmac(service_key.as_slice(), "aws4_request");
    let mac = hmac(
        signing_key.as_slice(),
        &format!("{ALGORITHM}\n{date}\n{scope}\n{hash}"),
    );
    let signature = hex::encode(mac.as_slice());
    (
        date,
        format!(
            "{ALGORITHM} Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            auth.username
        ),
    )
}

struct Page {
    keys: Vec<String>,
    next: Option<String>,
}

fn parse_page(raw: &[u8]) -> Result<Page> {
    let mut reader = Reader::from_reader(raw);
    reader.config_mut().trim_text(true);
    let mut seen_root = false;
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut keys = Vec::new();
    let mut truncated = None;
    let mut next = None;
    loop {
        match reader.read_event().map_err(|_| Failure::Response)? {
            Event::Start(element) => {
                let tag = element.local_name();
                if stack.is_empty() {
                    if seen_root || tag.as_ref() != b"ListBucketResult" {
                        return Err(Failure::Response);
                    }
                    seen_root = true;
                }
                if stack.len() >= 16 {
                    return Err(Failure::Limit);
                }
                let field = match (stack.as_slice(), tag.as_ref()) {
                    ([root, parent], b"Key")
                        if root == b"ListBucketResult" && parent == b"Contents" =>
                    {
                        1
                    }
                    ([_], b"IsTruncated") => 2,
                    ([_], b"NextContinuationToken") => 3,
                    _ => 0,
                };
                if field == 0 {
                    stack.push(tag.as_ref().to_vec());
                    continue;
                }
                let value = reader
                    .read_text(element.name())
                    .map_err(|_| Failure::Response)?;
                if value.len() > 4096 {
                    return Err(Failure::Limit);
                }
                let text = unescape(&value).map_err(|_| Failure::Response)?;
                match field {
                    1 if text.len() <= 1024 && keys.len() < 1000 => keys.push(text.into_owned()),
                    2 if truncated.is_none() => {
                        truncated = match text.as_ref() {
                            "true" => Some(true),
                            "false" => Some(false),
                            _ => return Err(Failure::Response),
                        };
                    }
                    3 if next.is_none()
                        && !text.is_empty()
                        && !text.chars().any(char::is_control) =>
                    {
                        next = Some(text.into_owned());
                    }
                    _ => return Err(Failure::Response),
                }
            }
            Event::End(_) => {
                stack.pop().ok_or(Failure::Response)?;
            }
            Event::DocType(_) => return Err(Failure::Response),
            Event::Eof => break,
            _ => {}
        }
    }
    if !seen_root || !stack.is_empty() || truncated != Some(next.is_some()) {
        return Err(Failure::Response);
    }
    Ok(Page { keys, next })
}

#[cfg(test)]
mod tests {
    use super::super::{archive, tests as fixtures};
    use super::*;
    use chrono::TimeZone;

    fn config() -> S3Config {
        S3Config {
            endpoint: "https://s3.example.invalid:8443/".into(),
            bucket: "sandbox".into(),
            region: "us-east-1".into(),
            prefix: "test/worlds".into(),
            path_style: true,
        }
    }

    #[test]
    fn validates_destination_and_both_address_styles() {
        let mut row = config().validated().unwrap();
        assert_eq!(
            row.base().unwrap().as_str(),
            "https://s3.example.invalid:8443/sandbox"
        );
        row.path_style = false;
        assert_eq!(
            row.base().unwrap().as_str(),
            "https://sandbox.s3.example.invalid:8443/"
        );
        assert_eq!(row.clone().validated().unwrap(), row);
        row.bucket = "with.a.dot".into();
        assert!(row.validated().is_err());
        for endpoint in [
            "https://u:p@host.invalid",
            "https://host.invalid/wrong/",
            "https://host.invalid/?key=hello",
            "http://host.invalid",
        ] {
            assert!(
                S3Config {
                    endpoint: endpoint.into(),
                    ..config()
                }
                .validated()
                .is_err()
            );
        }
        for prefix in ["../escape", "data/./secret", "data/%2F", "a//b", "a//../b"] {
            assert!(
                S3Config {
                    prefix: prefix.into(),
                    ..config()
                }
                .validated()
                .is_err()
            );
        }
    }

    #[test]
    fn canonical_signature_matches_official_s3_reference_vector() {
        // AWS's published non-secret ListObjects example.
        let auth = Credentials {
            username: "AKIAIOSFODNN7EXAMPLE".into(),
            password: Zeroizing::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
        };
        let (date, result) = sign(
            &Method::GET,
            "examplebucket.s3.amazonaws.com",
            "/",
            "max-keys=2&prefix=J",
            EMPTY_HASH,
            "us-east-1",
            &auth,
            Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
        );
        assert_eq!(date, "20130524T000000Z");
        assert!(
            result.ends_with("34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7")
        );
    }

    #[test]
    fn list_pages_bound_untrusted_xml_and_preserve_opaque_tokens() {
        let page = parse_page(b"<ListBucketResult xmlns='http://s3.amazonaws.com/doc/2006-03-01/'><IsTruncated>true</IsTruncated><NextContinuationToken>a+/=b&amp;c</NextContinuationToken><Contents><Key>test/worlds/bmcbl-test.mcworld</Key></Contents></ListBucketResult>").unwrap();
        let continuation = page.next.as_deref().unwrap();
        assert_eq!(continuation, "a+/=b&c");
        assert_eq!(page.keys, ["test/worlds/bmcbl-test.mcworld"]);
        assert_eq!(
            query(&[
                ("prefix", "test/worlds/a"),
                ("continuation-token", continuation)
            ]),
            "continuation-token=a%2B%2F%3Db%26c&prefix=test%2Fworlds%2Fa"
        );
        for bad in [
            "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>",
            "<ListBucketResult><IsTruncated>false</IsTruncated><NextContinuationToken>unexpected</NextContinuationToken></ListBucketResult>",
            "<!DOCTYPE a SYSTEM 'file:///tmp/never'><ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
            "<ListBucketResult><IsTruncated>false</IsTruncated>",
        ] {
            assert!(parse_page(bad.as_bytes()).is_err());
        }
    }

    #[test]
    #[ignore = "run scripts/test-cloud-saves-tls.py with a disposable loopback CA"]
    fn test_private_tls() {
        let port = std::env::var("BMCBL_TEST_DAV_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let ca =
            reqwest::Certificate::from_pem(std::env::var("BMCBL_TEST_DAV_CA").unwrap().as_bytes())
                .unwrap();
        let auth = Credentials {
            username: "BMCBLFIXTURE".into(),
            password: Zeroizing::new("fixture-s3-secret".into()),
        };
        let cfg = S3Config {
            endpoint: format!("https://127.0.0.1:{port}/"),
            ..config()
        }
        .validated()
        .unwrap();
        let scope = Scope::new("S3 TLS", "QA", None);
        let mut client = Client::new(&cfg, &auth).unwrap();
        assert_eq!(client.test(), Err(Failure::Network));
        client.http = http::builder()
            .https_only(true)
            .timeout(std::time::Duration::from_secs(5))
            .tls_certs_only([ca])
            .build()
            .unwrap();
        client.test().unwrap();

        let root = tempfile::tempdir().unwrap();
        let sample = fixtures::sample(root.path());
        let mut zip = archive::package_checked(&sample, || Ok(())).unwrap();
        let row = scope.snapshot("Synthetic", archive::digest(zip.as_file_mut()).unwrap());
        client
            .put(&row.filename, &row.sha256, zip.reopen().unwrap())
            .unwrap();
        assert_eq!(
            client.put(&row.filename, &row.sha256, zip.reopen().unwrap()),
            Err(Failure::AlreadyExists)
        );
        assert_eq!(client.history(&scope).unwrap(), [row.clone()]);

        let mut received = tempfile::tempfile().unwrap();
        client.get(&row.filename, &mut received).unwrap();
        assert_eq!(archive::digest(&mut received).unwrap(), row.sha256);
        received.rewind().unwrap();
        archive::verify(&mut received).unwrap();

        let name = "bmcbl-transport-manifest.snapshot";
        assert!(!client.has(name).unwrap());
        let mut fixture = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut fixture, b"payload").unwrap();
        let hash = hex::encode(Sha256::digest(b"payload"));
        client
            .put(name, &hash, fixture.try_clone().unwrap())
            .unwrap();
        assert_eq!(
            client.put(name, &hash, fixture),
            Err(Failure::AlreadyExists)
        );
        assert!(client.has(name).unwrap());
        assert_eq!(client.list_names("bmcbl-transport-").unwrap(), [name]);
        let mut object = tempfile::tempfile().unwrap();
        assert_eq!(
            client.get_bounded(name, &mut object, 2),
            Err(Failure::Limit)
        );
        client.get_bounded(name, &mut object, 7).unwrap();
        assert_eq!(object.metadata().unwrap().len(), 7);
        let block = "bmcbl-transport-block.block";
        assert!(!client.has(block).unwrap());
        let mut fixture = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut fixture, b"payload").unwrap();
        client.put(block, &hash, fixture).unwrap();
        assert!(client.has(block).unwrap());
        assert_eq!(client.list_names("bmcbl-transport-").unwrap(), [name]);
        let mut restored = tempfile::tempfile().unwrap();
        client.get_bounded(block, &mut restored, 7).unwrap();
        assert_eq!(archive::digest(&mut restored).unwrap(), hash);
        client.base.set_path("/repeat");
        assert_eq!(client.history(&scope), Err(Failure::Response));
        client.base.set_path("/s3-redirect");
        assert_eq!(client.test(), Err(Failure::Response));
    }
}
