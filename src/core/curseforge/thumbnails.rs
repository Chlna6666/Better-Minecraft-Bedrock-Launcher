//! Prefer a tested fixed-size ForgeCDN logo variant for small on-screen slots.
//! Arbitrary requested sizes (80, 96, 100, 128, 150, 200) are not supported
//! by the observed service. Never interpolate the layout size into a URL.
const PREFIX: &str = "https://media.forgecdn.net/avatars/thumbnails/";
const SMALL_EDGE: f32 = 64.0;

/// Only the exact public 256px asset shape from the API can be changed to 64px.
/// Unknown hosts, query strings, full-size assets, and future CDN shapes remain
/// byte-for-byte unchanged. Higher-DPI slots retain the official thumbnail.
pub(crate) fn smaller_url(url: &str, physical_edge: f32) -> Option<String> {
    if !physical_edge.is_finite() || !(0.0 < physical_edge && physical_edge.ceil() <= SMALL_EDGE) {
        return None;
    }
    let mut parts = url.strip_prefix(PREFIX)?.split('/');
    let (bucket, item, width, height, file) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    let digits = |value: &str| {
        !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit())
    };
    let (stem, extension) = file.rsplit_once('.')?;
    if parts.next().is_some()
        || width != "256"
        || height != "256"
        || !digits(bucket)
        || !digits(item)
        || !digits(stem)
        || !matches!(extension, "png" | "jpg" | "jpeg" | "webp")
    {
        return None;
    }
    Some(format!("{PREFIX}{bucket}/{item}/64/64/{file}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smallest_verified_variant_covers_actual_physical_pixels() {
        let original = format!("{PREFIX}1233/502/256/256/638808507936123119.png");
        let expected = format!("{PREFIX}1233/502/64/64/638808507936123119.png");
        for edge in [38.0_f32, 40.0, 42.0] {
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
                let output = smaller_url(&original, edge * scale);
                assert_eq!(
                    output.as_deref(),
                    (edge * scale <= 64.0).then_some(expected.as_str())
                );
            }
        }
        assert!(smaller_url(&original, 64.0).is_some());
        assert!(smaller_url(&original, 64.01).is_none());
        assert!(smaller_url(&original, f32::NAN).is_none());
    }

    #[test]
    fn no_rewrite_of_full_size_signed_or_unknown_sources() {
        for example in [
            "https://media.forgecdn.net/avatars/123/456/789.png",
            "https://evil.example/avatars/thumbnails/123/456/256/256/789.png",
            "http://media.forgecdn.net/avatars/thumbnails/123/456/256/256/789.png",
            "https://media.forgecdn.net/avatars/thumbnails/123/456/256/256/789.png?token=private",
            "https://media.forgecdn.net/avatars/thumbnails/123/456/256/256/..%2f789.png",
            "https://media.forgecdn.net/avatars/thumbnails/123/456/128/128/789.png",
            "https://media.forgecdn.net/avatars/thumbnails/123/456/256/256/789.svg",
            "https://media.forgecdn.net/avatars/thumbnails/123/456/256/256/name.png",
        ] {
            assert!(smaller_url(example, 40.).is_none(), "{example}")
        }
        for ext in ["webp", "jpg", "jpeg", "png"] {
            let original = format!("{PREFIX}123/456/256/256/789.{ext}");
            assert_eq!(
                smaller_url(&original, 40.),
                Some(format!("{PREFIX}123/456/64/64/789.{ext}"))
            );
        }
    }
}
