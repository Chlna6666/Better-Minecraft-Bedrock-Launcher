use super::component::*;
use super::error::ImageCacheError;
use super::source::*;
use crate::{
    AnimatedFrame, App, Asset, AssetLocation, Bounds, CompressedImageBytes, EncodedImage,
    ImageRenderRecord, ImageRenderSize, ObjectFit, Pixels, RenderImage, SMOOTH_SVG_SCALE_FACTOR,
    SharedString, Size, SvgSize, Window, hash, record_image_asset_retained, record_image_metrics,
    swap_rgba_pa_to_bgra_buffer_background,
};
use anyhow::{Context as _, Result};
use futures::{AsyncReadExt, Future};
use image::{Frame, ImageBuffer};
use parking_lot::Mutex;
use smallvec::SmallVec;
use std::{
    any::TypeId,
    borrow::Cow,
    collections::HashMap,
    fs,
    sync::{Arc, OnceLock, Weak},
    time::Instant,
};

/// Metadata-only cache for compressed image bytes.
///
/// The cache deliberately stores only `Weak` references. Active loaders and decode tasks own the
/// compressed vectors; their allocation is released when the last strong owner disappears.
/// Shared slices retain their Arc allocation until dead metadata is pruned.
struct CompressedCache {
    entries: HashMap<u64, WeakCompressedBytes>,
    inserts_since_prune: usize,
}

enum WeakCompressedBytes {
    Shared(Weak<[u8]>),
    Owned(Weak<Vec<u8>>),
}

impl WeakCompressedBytes {
    fn upgrade(&self) -> Option<CompressedImageBytes> {
        match self {
            Self::Shared(bytes) => bytes.upgrade().map(CompressedImageBytes::Shared),
            Self::Owned(bytes) => bytes.upgrade().map(CompressedImageBytes::Owned),
        }
    }

    fn strong_count(&self) -> usize {
        match self {
            Self::Shared(bytes) => bytes.strong_count(),
            Self::Owned(bytes) => bytes.strong_count(),
        }
    }
}

const COMPRESSED_CACHE_PRUNE_INTERVAL: usize = 256;

impl CompressedCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            inserts_since_prune: 0,
        }
    }

    fn get(&mut self, key: u64) -> Option<CompressedImageBytes> {
        let bytes = self
            .entries
            .get(&key)
            .and_then(WeakCompressedBytes::upgrade);
        if bytes.is_none() {
            self.entries.remove(&key);
        }
        bytes
    }

    fn insert(&mut self, key: u64, bytes: &CompressedImageBytes) {
        let weak = match bytes {
            CompressedImageBytes::Static(_) => return,
            CompressedImageBytes::Shared(bytes) => {
                WeakCompressedBytes::Shared(Arc::downgrade(bytes))
            }
            CompressedImageBytes::Owned(bytes) => WeakCompressedBytes::Owned(Arc::downgrade(bytes)),
        };
        self.entries.insert(key, weak);
        self.inserts_since_prune = self.inserts_since_prune.saturating_add(1);
        if self.inserts_since_prune >= COMPRESSED_CACHE_PRUNE_INTERVAL {
            self.prune_dead();
        }
    }

    fn prune_dead(&mut self) {
        let previous_len = self.entries.len();
        self.entries.retain(|_, bytes| bytes.strong_count() != 0);
        if self.entries.len() < previous_len
            && self.entries.capacity() > self.entries.len().saturating_mul(2)
        {
            self.entries.shrink_to(self.entries.len());
        }
        self.inserts_since_prune = 0;
    }

    fn snapshot(&mut self) -> (usize, usize) {
        let mut retained_bytes = 0usize;
        self.entries.retain(|_, weak| {
            if let Some(bytes) = weak.upgrade() {
                retained_bytes = retained_bytes.saturating_add(bytes.retained_capacity());
                true
            } else {
                false
            }
        });
        (self.entries.len(), retained_bytes)
    }
}

static COMPRESSED_CACHE: OnceLock<Mutex<CompressedCache>> = OnceLock::new();

fn compressed_cache() -> &'static Mutex<CompressedCache> {
    COMPRESSED_CACHE.get_or_init(|| Mutex::new(CompressedCache::new()))
}

pub(crate) fn compressed_cache_snapshot() -> (usize, usize) {
    compressed_cache().lock().snapshot()
}

pub(crate) fn trim_compressed_cache() {
    compressed_cache().lock().prune_dead();
}

/// AssetLocation image request for a concrete device-pixel output size.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageRenderRequest {
    resource: AssetLocation,
    size: ImageRenderSize,
    scale_factor_bits: u32,
    object_fit: ObjectFit,
    diagnostic_label: SharedString,
    generation: u64,
}

impl ImageRenderRequest {
    pub(crate) fn new(
        resource: AssetLocation,
        size: ImageRenderSize,
        scale_factor: f32,
        object_fit: ObjectFit,
        generation: u64,
    ) -> Self {
        let scale_factor = normalize_scale_factor(scale_factor);
        Self {
            diagnostic_label: resource_diagnostic_label(&resource),
            resource,
            size,
            scale_factor_bits: scale_factor.to_bits(),
            object_fit,
            generation,
        }
    }

    /// Returns the asset location backing this image request.
    pub fn resource(&self) -> &AssetLocation {
        &self.resource
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn has_same_content(&self, other: &Self) -> bool {
        self.resource == other.resource
            && self.scale_factor_bits == other.scale_factor_bits
            && self.object_fit == other.object_fit
            && self.generation == other.generation
    }
}

/// AssetLocation image source used to cache compressed bytes before size-specific decoding.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CompressedImageSource {
    resource: AssetLocation,
    generation: u64,
}

impl CompressedImageSource {
    pub(crate) fn new(resource: AssetLocation, generation: u64) -> Self {
        Self {
            resource,
            generation,
        }
    }
}

fn resource_diagnostic_label(resource: &AssetLocation) -> SharedString {
    match resource {
        AssetLocation::Path(path) => path.to_string_lossy().into_owned().into(),
        AssetLocation::Uri(uri) => uri.to_string().into(),
        AssetLocation::Embedded(path) => path.clone(),
        AssetLocation::Encoded(bytes) => format!("inline-image:{:016x}", hash(bytes)).into(),
    }
}

/// Asset loader for compressed image bytes reused across multiple size-specific decodes.
#[derive(Clone)]
pub(crate) enum CompressedImageAssetLoader {}

impl Asset for CompressedImageAssetLoader {
    type Source = CompressedImageSource;
    type Output = Result<CompressedImageBytes, ImageCacheError>;

    const RETENTION: crate::AssetRetentionPolicy = crate::AssetRetentionPolicy::TransientAfterReady;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let client = cx.http_client();
        let asset_source = cx.asset_source().clone();
        async move {
            let cache_key = hash(&source);
            if let Some(bytes) = compressed_cache().lock().get(cache_key) {
                return Ok(bytes);
            }
            let source_bytes =
                load_image_resource_data(source.resource, client, asset_source).await?;
            let compressed = source_bytes.into_compressed_image_bytes();
            compressed_cache().lock().insert(cache_key, &compressed);
            Ok(compressed)
        }
    }
}

pub(crate) fn image_size_for_bounds(
    logical_size: Size<Pixels>,
    scale_factor: f32,
) -> Option<ImageRenderSize> {
    let scale_factor = normalize_scale_factor(scale_factor);
    let size = logical_size.to_device_pixels(scale_factor);
    let width = u32::try_from(size.width.0.max(0)).ok()?;
    let height = u32::try_from(size.height.0.max(0)).ok()?;
    let overscan = sampling_overscan_factor(width, height);
    ImageRenderSize::new(
        bucket_image_dimension(((width as f32) * overscan).ceil() as u32),
        bucket_image_dimension(((height as f32) * overscan).ceil() as u32),
    )
}

fn normalize_scale_factor(scale_factor: f32) -> f32 {
    const SCALE_FACTOR_BUCKETS_PER_UNIT: f32 = 1024.0;

    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return 1.0;
    }

    (scale_factor * SCALE_FACTOR_BUCKETS_PER_UNIT).round() / SCALE_FACTOR_BUCKETS_PER_UNIT
}

pub(super) fn image_size_for_window(
    bounds: Bounds<Pixels>,
    window: &Window,
) -> Option<ImageRenderSize> {
    image_size_for_bounds(bounds.size, window.scale_factor())
}

fn sampling_overscan_factor(width: u32, height: u32) -> f32 {
    let max_dimension = width.max(height);
    if max_dimension <= 128 {
        1.0
    } else if max_dimension <= 512 {
        1.25
    } else if max_dimension <= 1024 {
        1.35
    } else {
        1.2
    }
}

fn bucket_image_dimension(value: u32) -> u32 {
    const BUCKET: u32 = 16;
    value.max(1).div_ceil(BUCKET) * BUCKET
}

/// An image loader for the GPUI asset system
#[derive(Clone)]
pub enum ImageAssetLoader {}

impl Asset for ImageAssetLoader {
    type Source = AssetLocation;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let generation = cx.image_resource_generation(&source);
        let compressed_preload = cx.fetch_asset::<CompressedImageLoader>(
            &CompressedImageSource::new(source.clone(), generation),
        );
        let svg_renderer = cx.svg_renderer();
        let pipeline_config = cx.image_pipeline_config();
        let image_config = pipeline_config.animated;
        let slow_image_threshold = pipeline_config.slow_image_threshold;
        async move {
            let source_bytes = compressed_preload.wait().await?;
            let bytes = source_bytes.as_bytes();
            let compressed_len = source_bytes.len();

            let processing_started = Instant::now();
            let mut data = if let Ok(format) = image::guess_format(&bytes) {
                EncodedImage::new(format, source_bytes).render(image_config)?
            } else {
                let pixmap =
                    // TODO: Can we make svgs always rescale?
                    svg_renderer
                        .render_pixmap(bytes, SvgSize::ScaleFactor(SMOOTH_SVG_SCALE_FACTOR))?;

                let mut buffer =
                    ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take()).unwrap();
                swap_rgba_pa_to_bgra_buffer_background(buffer.as_mut());

                let mut image = RenderImage::new(SmallVec::from_elem(Frame::new(buffer), 1));
                image.scale_factor = SMOOTH_SVG_SCALE_FACTOR;
                image
            };

            let processing_duration = processing_started.elapsed();
            data = data.with_processing_metrics(compressed_len, processing_duration);
            // Reuse the same ImageId across re-decodes of this resource so a pending atlas
            // retirement can be canceled when the same pixels become visible again.
            data.id = crate::interned_render_image_id(
                TypeId::of::<ImageAssetLoader>(),
                hash(&(&source, generation)),
            );
            record_image_metrics(
                compressed_len,
                data.resident_byte_len(),
                data.frame_count(),
                processing_duration,
                slow_image_threshold,
            );
            log::trace!(target: "gpui::diagnostics",
                "image_processing kind=source resource_key={} image_id={:?} output_bytes={} frames={} processing_us={}",
                hash(&source), data.id, data.resident_byte_len(), data.frame_count(),
                processing_duration.as_micros());
            if processing_duration >= slow_image_threshold {
                log::debug!(
                    "slow image processing: source={source:?} compressed_bytes={} output_bytes={} frames={} processing_ms={:.3}",
                    compressed_len,
                    data.resident_byte_len(),
                    data.frame_count(),
                    processing_duration.as_secs_f64() * 1000.0
                );
            }

            Ok(Arc::new(data))
        }
    }
}

/// Asset loader for resource images decoded to an element's current paint bounds.
///
/// Elements pin active requests. Successful small static images may remain in a bounded idle
/// cache after their final element releases them; pending, animated and larger images retire.
/// Memory trimming and explicit request removal also release idle images.
#[derive(Clone)]
pub enum SizedImageAssetLoader {}

impl Asset for SizedImageAssetLoader {
    type Source = ImageRenderRequest;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    const RETENTION: crate::AssetRetentionPolicy = crate::AssetRetentionPolicy::ElementOwned;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let svg_renderer = cx.svg_renderer();
        let pipeline_config = cx.image_pipeline_config();
        let image_config = pipeline_config.animated;
        let slow_image_threshold = pipeline_config.slow_image_threshold;
        let image_input = SizedImageInput::PreloadedBytes(cx.fetch_asset::<CompressedImageLoader>(
            &CompressedImageSource::new(source.resource.clone(), source.generation()),
        ));
        async move {
            let processing_started = Instant::now();
            let scale_factor = f32::from_bits(source.scale_factor_bits);
            let (mut data, metadata, compressed_len) = render_sized_input(
                image_input,
                svg_renderer,
                image_config,
                source.size,
                source.object_fit,
            )
            .await?;

            let processing_duration = processing_started.elapsed();
            data = data
                .with_scale_factor(scale_factor)
                .with_processing_metrics(compressed_len, processing_duration);
            // The source hash covers the resource, generation, decode target, scale factor,
            // and object fit, so a matching key always yields pixel-identical frames and can
            // safely reuse the previous ImageId (and therefore a still-pending GPU allocation).
            data.id = crate::interned_render_image_id(
                TypeId::of::<SizedImageAssetLoader>(),
                hash(&source),
            );
            record_image_metrics(
                compressed_len,
                data.resident_byte_len(),
                data.frame_count(),
                processing_duration,
                slow_image_threshold,
            );

            log::trace!(target: "gpui::diagnostics",
                "image_processing kind=sized resource_key={} request_key={} image_id={:?} target_px={}x{} output_bytes={} frames={} processing_us={}",
                hash(&source.resource), hash(&source), data.id, source.size.width, source.size.height,
                data.resident_byte_len(), data.frame_count(), processing_duration.as_micros());
            let image = Arc::new(data);
            record_image_asset_retained(
                hash(&source),
                ImageRenderRecord {
                    source: source.diagnostic_label.to_string(),
                    original_width: metadata.original_width,
                    original_height: metadata.original_height,
                    target_width: metadata.size.width,
                    target_height: metadata.size.height,
                    resident_bytes: image.resident_byte_len(),
                    render_path: metadata.render_path.to_string(),
                },
            );

            Ok(image)
        }
    }
}

async fn render_sized_input(
    source: SizedImageInput,
    svg_renderer: crate::SvgRenderer,
    image_config: crate::AnimatedImageConfig,
    target: ImageRenderSize,
    object_fit: ObjectFit,
) -> Result<(RenderImage, crate::ImageRenderInfo, usize), ImageCacheError> {
    match source {
        SizedImageInput::PreloadedBytes(compressed_preload) => {
            let compressed_bytes = compressed_preload.wait().await?;
            let compressed_len = compressed_bytes.len();
            let (image, metadata) = render_sized_bytes(
                compressed_bytes,
                &svg_renderer,
                image_config,
                target,
                object_fit,
            )?;
            Ok((image, metadata, compressed_len))
        }
    }
}

fn render_sized_bytes(
    source: CompressedImageBytes,
    svg_renderer: &crate::SvgRenderer,
    image_config: crate::AnimatedImageConfig,
    target: ImageRenderSize,
    object_fit: ObjectFit,
) -> Result<(RenderImage, crate::ImageRenderInfo)> {
    if let Ok(format) = image::guess_format(source.as_bytes()) {
        return EncodedImage::new(format, source).render_sized(target, object_fit, image_config);
    }

    let bytes = source.as_bytes();
    let (natural_size, pixmap) = svg_renderer.render_fitted_pixmap(bytes, target, object_fit)?;
    let fitted_target = ImageRenderSize {
        width: pixmap.width(),
        height: pixmap.height(),
    };
    let mut buffer = ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take())
        .ok_or_else(|| anyhow::anyhow!("invalid SVG raster dimensions"))?;
    swap_rgba_pa_to_bgra_buffer_background(buffer.as_mut());

    Ok((
        RenderImage::from_resident_frames(SmallVec::from_elem(
            AnimatedFrame::from_bgra_image(0, buffer),
            1,
        )),
        crate::ImageRenderInfo {
            original_width: u32::from(natural_size.width),
            original_height: u32::from(natural_size.height),
            size: fitted_target,
            render_path: "svg_target_raster",
        },
    ))
}

async fn load_image_resource_data(
    resource: AssetLocation,
    client: Arc<dyn http_client::HttpClient>,
    asset_source: Arc<dyn crate::AssetSource>,
) -> Result<ResourceImageBytes, ImageCacheError> {
    Ok(match resource {
        AssetLocation::Encoded(bytes) => ResourceImageBytes::Shared(bytes.compressed_bytes()),
        AssetLocation::Path(uri) => ResourceImageBytes::Owned(fs::read(uri.as_ref())?),
        AssetLocation::Uri(uri) => {
            let mut response = client
                .get(uri.as_ref(), ().into(), true)
                .await
                .with_context(|| format!("loading image asset from {uri:?}"))?;
            let mut body = Vec::new();
            response.body_mut().read_to_end(&mut body).await?;
            if !response.status().is_success() {
                let mut body = String::from_utf8_lossy(&body).into_owned();
                let first_line = body.lines().next().unwrap_or("").trim_end();
                body.truncate(first_line.len());
                return Err(ImageCacheError::BadStatus {
                    uri,
                    status: response.status(),
                    body,
                });
            }
            ResourceImageBytes::Owned(body)
        }
        AssetLocation::Embedded(path) => {
            let data = asset_source.load(&path).map_err(|error| {
                ImageCacheError::Asset(format!("loading embedded resource {path}: {error:#}").into())
            })?;
            if let Some(data) = data {
                match data {
                    Cow::Borrowed(bytes) => ResourceImageBytes::Static(bytes),
                    Cow::Owned(bytes) => ResourceImageBytes::Owned(bytes),
                }
            } else {
                return Err(ImageCacheError::Asset(
                    format!("Embedded resource not found: {path}").into(),
                ));
            }
        }
    })
}

#[cfg(test)]
mod tests;
