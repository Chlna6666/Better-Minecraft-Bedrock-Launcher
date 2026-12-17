//! Bounded raster assets for untrusted remote documents. Uses GPUI's native
//! asset loading and notifications with a bounded cache across document visits.
use crate::old_ui::theme::ThemeColors;
use gpui::*;
use image::ImageDecoder as _;
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt as _;

const MAX_SOURCE_DIMENSION: u32 = 4096;
const MAX_SOURCE_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_OUTPUT_WIDTH: u32 = 1024;
const MAX_OUTPUT_HEIGHT: u32 = 768;
pub(crate) const MAX_DOCUMENT_IMAGES: usize = 12;
static IMAGE_JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
const IMAGE_CACHE_LIMIT: usize = 12;
const IMAGE_CACHE_TTL: Duration = Duration::from_secs(600);
type CachedImage = (String, Instant, Arc<RenderImage>);
static IMAGES: Mutex<VecDeque<CachedImage>> = Mutex::new(VecDeque::new());

fn cached_image(url: &str) -> Option<Arc<RenderImage>> {
    let mut images = IMAGES.lock().unwrap_or_else(|error| error.into_inner());
    images.retain(|(_, loaded, _)| loaded.elapsed() < IMAGE_CACHE_TTL);
    let index = images.iter().position(|(key, _, _)| key == url)?;
    let entry = images.remove(index)?;
    let image = entry.2.clone();
    images.push_back(entry);
    Some(image)
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct RemoteImageKey {
    scope: u64,
    url: String,
}

impl RemoteImageKey {
    pub(crate) fn new(scope: u64, url: String) -> Option<Self> {
        let mut parsed = url::Url::parse(&url).ok()?;
        parsed.set_fragment(None);
        if !allowed_origin(&parsed) {
            return None;
        }
        Some(Self { scope, url: parsed.to_string() })
    }

    pub(crate) fn url(&self) -> &str { &self.url }

    /// Remove pending or completed assets when their document is replaced.
    pub(crate) fn release(&self, cx: &mut App) {
        if let Some(lease) = cx.take_asset::<BoundedRemoteImage>(self) {
            if let Some(Ok(image)) = lease.get() {
                cx.drop_image(image, None);
            }
        }
    }
}

fn allowed_origin(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && (matches!(url.host_str(), Some(
            "raw.githubusercontent.com" | "user-images.githubusercontent.com"
            | "avatars.githubusercontent.com" | "images.githubusercontent.com"
            | "private-user-images.githubusercontent.com" | "media.githubusercontent.com"
            | "objects.githubusercontent.com"
        )) || (url.host_str() == Some("github.com")
            && url.path().starts_with("/user-attachments/assets/")))
}

/// GitHub raw resources only; a relative README resource uses the repository
/// default branch (HEAD), since the registry does not provide a commit SHA.
pub(crate) fn repository_image_url(package: &str, readme: &str, destination: &str) -> Option<String> {
    if let Ok(mut absolute) = url::Url::parse(destination) {
        absolute.set_fragment(None);
        // GitHub's standard blob image URL maps to its raw content host.
        // Never fetch the HTML repository page or follow arbitrary redirects.
        if absolute.scheme() == "https" && absolute.host_str() == Some("github.com")
            && absolute.port().is_none() && absolute.username().is_empty()
            && absolute.password().is_none()
        {
            let mut segments = absolute.path().split('/').skip(1);
            if let (Some(owner), Some(repo), Some("blob" | "raw")) =
                (segments.next(), segments.next(), segments.next())
            {
                let path = segments.collect::<Vec<_>>().join("/");
                if !owner.is_empty() && !repo.is_empty() && !path.is_empty() {
                    let raw = url::Url::parse(&format!(
                        "https://raw.githubusercontent.com/{owner}/{repo}/{path}"
                    )).ok()?;
                    return allowed_origin(&raw).then(|| raw.to_string());
                }
            }
        }
        return allowed_origin(&absolute).then(|| absolute.to_string());
    }
    if destination.is_empty() || destination.starts_with('/') || destination.contains('\\') {
        return None;
    }
    let mut parts = package.split('/');
    if parts.next()? != "github.com" { return None; }
    let owner = parts.next()?;
    let repo = parts.next()?;
    let valid = |part: &str| !part.is_empty() && part != "." && part != ".."
        && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if parts.next().is_some() || !valid(owner) || !valid(repo) { return None; }
    if readme.starts_with('/') || readme.contains('\\')
        || readme.split('/').any(|part| part == "." || part == ".." || part.is_empty())
    {
        return None;
    }
    let root = url::Url::parse(&format!("https://raw.githubusercontent.com/{owner}/{repo}/HEAD/")).ok()?;
    // Append filename segments as URL path segments, not as a URL reference.
    let mut base = root.clone();
    {
        let mut path = base.path_segments_mut().ok()?;
        path.pop_if_empty();
        path.extend(readme.split('/'));
    }
    let mut url = base.join(destination).ok()?;
    url.set_fragment(None);
    let lower_path = url.path().to_ascii_lowercase();
    if !allowed_origin(&url) || !url.path().starts_with(root.path())
        || lower_path.contains("%2f") || lower_path.contains("%5c") {
        return None;
    }
    Some(url.to_string())
}

struct BoundedRemoteImage;

impl Asset for BoundedRemoteImage {
    type Source = RemoteImageKey;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(source: Self::Source, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let task = gpui_tokio::Tokio::spawn_result(cx, async move {
            if let Some(image) = cached_image(source.url()) {
                return Ok(image);
            }
            let permit = IMAGE_JOBS.acquire().await?;
            if let Some(image) = cached_image(source.url()) {
                return Ok(image);
            }
            let mut file = tokio::time::timeout(
                Duration::from_secs(20),
                fetch_image(source.url()),
            ).await??;
            // Keep the concurrency permit until the blocking decoder actually
            // exits, including if the parent asset load is cancelled.
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                file.seek(SeekFrom::Start(0))?;
                let image = decode_raster(BufReader::new(file))?;
                let mut images = IMAGES.lock().unwrap_or_else(|error| error.into_inner());
                images.retain(|(url, _, _)| url != source.url());
                if images.len() >= IMAGE_CACHE_LIMIT {
                    images.pop_front();
                }
                images.push_back((source.url, Instant::now(), image.clone()));
                Ok(image)
            }).await?
        });
        async move { task.await.map_err(ImageCacheError::from) }
    }
}

async fn fetch_image(source: &str) -> anyhow::Result<File> {
    let mut url = url::Url::parse(source)?;
    let client = crate::http::proxy::clients::document_image_client()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    // The shared client never redirects automatically. GitHub attachments
    // and LFS media may redirect; validate every destination before sending.
    for hop in 0..=3 {
        anyhow::ensure!(allowed_origin(&url), "unsupported document image origin");
        let mut response = client.get(url.clone()).timeout(Duration::from_secs(15)).send().await?;
        if response.status().is_redirection() {
            anyhow::ensure!(hop < 3, "too many document image redirects");
            let location = response.headers().get(reqwest::header::LOCATION)
                .ok_or_else(|| anyhow::anyhow!("document image redirect missing location"))?
                .to_str()?;
            url = url.join(location)?;
            url.set_fragment(None);
            continue;
        }
        anyhow::ensure!(response.status().is_success(), "document image HTTP {}", response.status());
        // Stream the compressed data to a temporary file so its size does not
        // dictate the process's memory usage.
        let file = tokio::task::spawn_blocking(tempfile::tempfile).await??;
        let mut file = tokio::io::BufWriter::with_capacity(64 * 1024, tokio::fs::File::from_std(file));
        while let Some(chunk) = response.chunk().await? {
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        return Ok(file.into_inner().into_std().await);
    }
    anyhow::bail!("too many document image redirects");
}

fn checked_dimensions(width: u32, height: u32) -> bool {
    width > 0 && height > 0
        && width <= MAX_SOURCE_DIMENSION && height <= MAX_SOURCE_DIMENSION
        && u64::from(width) * u64::from(height) <= MAX_SOURCE_PIXELS
}

fn decode_raster(input: impl BufRead + Seek) -> anyhow::Result<Arc<RenderImage>> {
    let mut reader = image::ImageReader::new(input).with_guessed_format()?;
    anyhow::ensure!(matches!(reader.format(), Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)),
        "unsupported document image format");
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    anyhow::ensure!(checked_dimensions(width, height), "document image dimensions exceed budget");
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let decoded = image::DynamicImage::from_decoder(decoder)?;
    let decoded = if width > MAX_OUTPUT_WIDTH || height > MAX_OUTPUT_HEIGHT {
        decoded.thumbnail(MAX_OUTPUT_WIDTH, MAX_OUTPUT_HEIGHT)
    } else { decoded };
    let pixels = decoded.into_rgba8();
    let (width, height) = pixels.dimensions();
    Ok(Arc::new(RenderImage::from_raw_pixels(width, height, ImagePixelFormat::Rgba8, pixels.into_raw())?))
}

pub(crate) fn render(key: &RemoteImageKey, colors: &ThemeColors) -> AnyElement {
    let key = key.clone();
    let palette = *colors;
    img(move |window: &mut Window, cx: &mut App| window.use_asset::<BoundedRemoteImage>(&key, cx))
        .w_full().h(px(224.)).object_fit(ObjectFit::Contain)
        .with_loading(move || {
            div().size_full().flex().items_center().justify_center()
                .child(crate::old_ui::components::skeleton::static_block(
                    px(120.), px(80.), px(6.), palette.text_secondary, 0.10,
                )).into_any_element()
        })
        .with_fallback(move || {
            div().size_full().flex().items_center().justify_center()
                .child(svg().path(lucide_gpui::icon!(image)).size(px(26.)).text_color(palette.text_muted))
                .into_any_element()
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{checked_dimensions, decode_raster, repository_image_url};
    use gpui::{DevicePixels, size};
    use std::io::Cursor;
    #[test]
    fn relative_images_stay_inside_github_repository() {
        let package = "github.com/Test/Mod";
        assert_eq!(repository_image_url(package, "docs/README.md", "../assets/screen.png").as_deref(),
            Some("https://raw.githubusercontent.com/Test/Mod/HEAD/assets/screen.png"));
        assert_eq!(repository_image_url(package, "README.md", "https://github.com/Test/Mod/blob/main/img.png?raw=true").as_deref(),
            Some("https://raw.githubusercontent.com/Test/Mod/main/img.png"));
        assert!(repository_image_url(package, "README.md", "https://github.com/user-attachments/assets/example").is_some());
        assert!(repository_image_url(package, "README.md", "https://github.com/login").is_none());
        for source in ["../../../../private.png", "//localhost/test", "http://raw.githubusercontent.com/x", "https://127.0.0.1/x", "https://raw.githubusercontent.com.evil.test/x", "https://user@raw.githubusercontent.com/x", "file:///etc/passwd"] {
            assert!(repository_image_url(package, "docs/README.md", source).is_none(), "{source}");
        }
    }
    #[test]
    fn raster_dimensions_and_decode_are_bounded() {
        assert!(!checked_dimensions(4096, 4096));
        assert!(!checked_dimensions(4097, 1));
        assert!(checked_dimensions(2048, 2048));
        let mut bytes = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png).expect("encode PNG");
        bytes.set_position(0);
        let image = decode_raster(bytes).expect("decode PNG");
        assert_eq!(image.size(0), size(DevicePixels(2), DevicePixels(2)));
        assert!(decode_raster(Cursor::new(b"<svg/>")).is_err());
    }
}
