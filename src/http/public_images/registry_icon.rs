//! Plugin thumbnails are distinct GPUI assets, not a different network service.
//! Their private scheme carries the stricter representation contract through
//! GPUI's URI-only image cache; it is never sent to the network.
use reqwest::{Url, header};

pub(super) const SCHEME: &str = "bmcbl-registry-icon://";
const HOST: &str = "raw.githubusercontent.com/";
pub(super) const MAX_BYTES: u64 = 64 * 1024;
const MAX_EDGE: u32 = 256;

fn resource_path<'a>(uri: &'a str, scheme: &str) -> Option<&'a str> {
    let path = uri.strip_prefix(scheme)?.strip_prefix(HOST)?;
    if path.len() > 1024 || !path.ends_with(".png") {
        return None;
    }
    // Examine the original spelling before parsing: URL normalization
    // would erase dot segments and reinterpret backslashes.
    let mut count = 0;
    for component in path.split('/') {
        if component.is_empty()
            || matches!(component, "." | "..")
            || !component
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return None;
        }
        count += 1;
    }
    (count >= 4).then_some(path)
}

pub(in crate::http) fn uri(url: &str) -> Option<String> {
    let path = resource_path(url, "https://")?;
    Some(format!("{SCHEME}{HOST}{path}"))
}

pub(super) fn remote_url(uri: &str) -> Option<Url> {
    let path = resource_path(uri, SCHEME)?;
    Url::parse(&format!("https://{HOST}{path}")).ok()
}

/// Bound bytes and decoded dimensions before handing anything to GPUI.
/// Reject animations and compressed ancillary payloads, as for packaged
/// registry artwork. Pixel decoding and integrity checks belong to GPUI.
pub(super) fn valid(content_type: &str, bytes: &[u8]) -> bool {
    if !content_type
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("image/png"))
        || !(57..=MAX_BYTES as usize).contains(&bytes.len())
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
    {
        return false;
    }
    let u32_at = |i| u32::from_be_bytes(bytes[i..i + 4].try_into().expect("checked PNG field"));
    if !(1..=MAX_EDGE).contains(&u32_at(16)) || !(1..=MAX_EDGE).contains(&u32_at(20)) {
        return false;
    }
    let mut offset = 33; // signature + the complete, fixed-size IHDR
    let mut has_data = false;
    while bytes.len() - offset >= 12 {
        let size = u32_at(offset) as usize;
        if size > bytes.len() - offset - 12 {
            return false;
        }
        let kind = &bytes[offset + 4..offset + 8];
        offset += size + 12;
        match kind {
            b"IEND" => return has_data && size == 0 && offset == bytes.len(),
            b"IDAT" => has_data |= size > 0,
            b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" | b"iCCP" | b"zTXt" | b"iTXt" => return false,
            _ => {}
        }
    }
    false
}

pub(super) fn valid_response(headers: &header::HeaderMap, bytes: &[u8]) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let valid_mime = types.next().and_then(|h| h.to_str().ok());
    types.next().is_none() && valid_mime.is_some_and(|mime| valid(mime, bytes))
}
