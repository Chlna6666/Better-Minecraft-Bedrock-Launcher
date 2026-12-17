use super::*;

pub(super) fn normalize_local_background_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(stripped) = trimmed.strip_prefix("file:///") {
        return Some(stripped.to_string());
    }
    if let Some(stripped) = trimmed.strip_prefix("file://") {
        return Some(stripped.trim_start_matches('/').to_string());
    }

    Some(trimmed.to_string())
}

pub(super) fn has_supported_background_extension(source: &str) -> bool {
    let cleaned = source
        .split('?')
        .next()
        .unwrap_or(source)
        .split('#')
        .next()
        .unwrap_or(source)
        .to_ascii_lowercase();

    const SUPPORTED: &[&str] = &[".webp", ".gif", ".png", ".apng", ".jpg", ".jpeg", ".bmp"];
    SUPPORTED.iter().any(|ext| cleaned.ends_with(ext))
}

pub(super) fn network_background_cache_key(url: &str) -> String {
    let trimmed = url.trim();
    let (without_fragment, fragment) = match trimmed.split_once('#') {
        Some((head, tail)) => (head, Some(tail)),
        None => (trimmed, None),
    };
    let (base, query) = match without_fragment.split_once('?') {
        Some((head, tail)) => (head, Some(tail)),
        None => (without_fragment, None),
    };

    let mut rebuilt = String::from(base);
    if let Some(query) = query {
        let filtered = query
            .split('&')
            .filter(|part| !part.is_empty())
            .filter(|part| part.split('=').next().unwrap_or_default() != "_bm_refresh")
            .collect::<Vec<_>>();
        if !filtered.is_empty() {
            rebuilt.push('?');
            rebuilt.push_str(&filtered.join("&"));
        }
    }

    if let Some(fragment) = fragment {
        rebuilt.push('#');
        rebuilt.push_str(fragment);
    }

    rebuilt
}

#[derive(Clone)]
pub(super) enum BackgroundSource {
    None,
    FetchedImage(Arc<ClipboardImage>),
    Embedded(SharedString),
    LocalPath(PathBuf),
    NetworkUrl(SharedString),
}

pub(super) fn background_resource(source: &BackgroundSource) -> Option<AssetLocation> {
    match source {
        BackgroundSource::None => None,
        BackgroundSource::Embedded(path) => Some(AssetLocation::Embedded(path.clone())),
        BackgroundSource::LocalPath(path) => Some(AssetLocation::Path(path.clone().into())),
        BackgroundSource::NetworkUrl(url) => Some(AssetLocation::Uri(url.clone().into())),
        BackgroundSource::FetchedImage(_) => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct BackgroundSettingsSnapshot {
    pub(super) loaded: bool,
    pub(super) background_option: String,
    pub(super) local_image_path: String,
    pub(super) network_image_url: String,
    pub(super) background_blur: f32,
    pub(super) background_opacity: f32,
    pub(super) home: bool,
    pub(super) instance_cover: Option<crate::core::version::covers::InstanceCover>,
    pub(super) network_image_refresh_nonce: u64,
}

impl BackgroundSettingsSnapshot {
    pub(super) fn has_same_source(&self, other: &Self) -> bool {
        self.instance_cover == other.instance_cover
            && self.loaded == other.loaded
            && self.background_option == other.background_option
            && self.local_image_path == other.local_image_path
            && self.network_image_url == other.network_image_url
            && self.network_image_refresh_nonce == other.network_image_refresh_nonce
    }
}

pub(super) fn resolve_background_source(
    background_option: &str,
    local_image_path: &str,
    network_image_url: &str,
    network_image_refresh_nonce: u64,
) -> BackgroundSource {
    match background_option.trim().to_ascii_lowercase().as_str() {
        "none" => BackgroundSource::None,
        "local" => normalize_local_background_path(local_image_path)
            .filter(|source| has_supported_background_extension(source))
            .map(PathBuf::from)
            .map(BackgroundSource::LocalPath)
            .unwrap_or(BackgroundSource::None),
        "network" => {
            let url = network_image_url.trim();
            if url.starts_with("http://") || url.starts_with("https://") {
                let refreshed = if network_image_refresh_nonce > 0 {
                    let separator = if url.contains('?') { '&' } else { '?' };
                    format!("{url}{separator}_bm_refresh={network_image_refresh_nonce}")
                } else {
                    url.to_string()
                };
                BackgroundSource::NetworkUrl(SharedString::from(refreshed))
            } else {
                BackgroundSource::None
            }
        }
        _ => BackgroundSource::None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackgroundSettingsSnapshot, BackgroundSource, network_background_cache_key, resolve_background_source,
    };

    fn settings_snapshot() -> BackgroundSettingsSnapshot {
        BackgroundSettingsSnapshot {
            loaded: true,
            background_option: "local".to_string(),
            local_image_path: "C:\\demo\\background.webp".to_string(),
            network_image_url: String::new(),
            background_blur: 4.0,
            background_opacity: 0.22,
            home: false,
            instance_cover: None,
            network_image_refresh_nonce: 0,
        }
    }

    #[test]
    fn unconfigured_background_keeps_the_solid_theme() {
        for (option, local, url) in [
            ("none", "demo.webp", ""),
            ("default", "demo.webp", "https://example.com/bg.png"),
            ("local", "", ""),
            ("network", "", "invalid"),
        ] {
            assert!(matches!(
                resolve_background_source(option, local, url, 0),
                BackgroundSource::None
            ));
        }
        assert!(matches!(
            resolve_background_source("local", "demo.webp", "", 0),
            BackgroundSource::LocalPath(_)
        ));
    }

    #[test]
    fn opacity_changes_repaint_without_changing_the_source() {
        let current = settings_snapshot();
        let mut next = current.clone();
        next.background_opacity = 0.65;
        assert_ne!(current, next);
        assert!(current.has_same_source(&next));
        next.instance_cover = Some(crate::core::version::covers::InstanceCover::Preset(1));
        assert!(!current.has_same_source(&next));
    }

    #[test]
    fn network_cache_key_drops_background_refresh_nonce() {
        assert_eq!(
            network_background_cache_key("https://example.com/bg.webp?a=1&_bm_refresh=42#hero"),
            "https://example.com/bg.webp?a=1#hero"
        );
    }

    #[test]
    fn background_source_identity_ignores_blur_only_changes() {
        let current = settings_snapshot();
        let mut next = current.clone();
        next.background_blur = 8.0;

        assert!(current.has_same_source(&next));
        assert_ne!(current, next);
    }

    #[test]
    fn background_source_identity_tracks_refresh_nonce() {
        let current = settings_snapshot();
        let mut next = current.clone();
        next.network_image_refresh_nonce = 1;

        assert!(!current.has_same_source(&next));
    }
}
