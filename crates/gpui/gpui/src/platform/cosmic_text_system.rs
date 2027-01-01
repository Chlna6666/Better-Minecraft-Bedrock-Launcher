use crate::text_system::script::{
    char_cluster_properties, text_cluster_properties, text_font_coverage_probe_character,
    text_uses_stable_vertical_raster_frame,
};
use crate::{
    Bounds, DevicePixels, FallbackFontClass, Font, FontFallbacks, FontFeatures, FontId,
    FontMetrics, FontRun, FontStyle, FontWeight, GlyphId, GlyphRasterization, LineLayout,
    MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem, Point, RenderGlyphParams,
    SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, ShapedGlyph, ShapedRun, SharedString, Size, point,
    size,
};
use anyhow::{Context as _, Ok, Result};
use collections::HashMap;
use cosmic_text::{
    Attrs, AttrsList, CacheKey, CacheKeyFlags, Ellipsize, Family, Font as CosmicTextFont,
    FontFeatures as CosmicFontFeatures, FontSystem, Hinting, ShapeBuffer, ShapeLine,
    SwashContent, SwashImage,
    fontdb::{Query, Source, Stretch, Style as FontDbStyle, Weight},
};

use crate::diagnostics::text::{self, TextBackend, TextOperation};
use parking_lot::{Mutex, MutexGuard, RwLock};
use smallvec::SmallVec;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::{
    borrow::Cow,
    collections::{
        HashSet,
        hash_map::DefaultHasher,
    },
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::Arc,
};
use swash::scale::{Render, ScaleContext, Source as RasterSource, StrikeWith};
use swash::zeno::{Angle, Format, Transform, Vector};
use unicode_segmentation::UnicodeSegmentation;
#[cfg(target_os = "windows")]
use windows::Win32::{
    Graphics::Gdi::LOGFONTW,
    UI::WindowsAndMessaging::{
        SPI_GETICONTITLELOGFONT, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    },
};

#[cfg(target_os = "linux")]
mod colrv1;

#[doc(hidden)]
pub struct CosmicTextSystem {
    state: RwLock<CosmicTextSystemState>,
    raster: Rasterizer,
}

#[cfg(target_os = "linux")]
struct PreparedLinuxSystemFonts {
    database: cosmic_text::fontdb::Database,
    desktop_font_description: Option<String>,
}

#[cfg(target_os = "linux")]
static PREPARED_LINUX_SYSTEM_FONTS: OnceLock<PreparedLinuxSystemFonts> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontKey {
    family: SharedString,
    features: FontFeatures,
    fallbacks: Option<FontFallbacks>,
    automatic_fallbacks: bool,
    source_selection: FontSourceSelection,
}

impl FontKey {
    fn new(
        family: SharedString,
        features: FontFeatures,
        fallbacks: Option<FontFallbacks>,
        automatic_fallbacks: bool,
        source_selection: FontSourceSelection,
    ) -> Self {
        Self {
            family,
            features,
            fallbacks,
            automatic_fallbacks,
            source_selection,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FontSourceSelection {
    Any,
    SystemOnly,
}

impl FontSourceSelection {
    fn matches(self, source: &Source) -> bool {
        match self {
            Self::Any => true,
            Self::SystemOnly => !matches!(source, Source::Binary(_)),
        }
    }
}

#[derive(Clone, Debug)]
struct SystemFallbackFace {
    database_id: cosmic_text::fontdb::ID,
    family: SharedString,
    score: u32,
}

struct CosmicTextSystemState {
    font_system: FontSystem,
    raster_generation: u64,
    platform_font_family: SharedString,
    system_fonts_loaded: bool,
    system_coverage_fallback_face: Option<SystemFallbackFace>,
    system_coverage_fallback_computed: bool,
    coverage_best_fallback_logged: bool,
    scratch: ShapeBuffer,
    /// Contains all already loaded fonts, including all faces. Indexed by `FontId`.
    loaded_fonts: Vec<LoadedFont>,
    /// Caches the `FontId`s associated with a specific family to avoid iterating the font database
    /// for every font face in a family.
    font_ids_by_family_cache: HashMap<FontKey, SmallVec<[FontId; 4]>>,
    loaded_font_paths: HashSet<PathBuf>,
    loaded_embedded_font_hashes: HashSet<u64>,
    missing_glyph_sink: Option<Arc<dyn MissingGlyphSink>>,
}

// The GPU atlas is the long-lived bitmap owner. CPU images are only a
// bounded handoff between measuring a glyph and consuming its pixels.
const PENDING_GLYPH_LIMIT: usize = 256;
const PENDING_GLYPH_BYTES: usize = 2 * 1024 * 1024;

struct RasterState {
    generation: u64,
    pending: HashMap<CacheKey, SwashImage>,
    pending_bytes: usize,
    stable_frames: HashMap<StableVerticalFrameKey, Bounds<DevicePixels>>,
}

impl RasterState {
    fn new() -> Self {
        Self {
            generation: 0,
            pending: HashMap::default(),
            pending_bytes: 0,
            stable_frames: HashMap::default(),
        }
    }

    fn take(&mut self, key: CacheKey) -> Option<SwashImage> {
        let image = self.pending.remove(&key)?;
        self.pending_bytes -= image.data.capacity();
        Some(image)
    }

    fn remember(&mut self, key: CacheKey, image: SwashImage) {
        let bytes = image.data.capacity();
        if bytes > PENDING_GLYPH_BYTES || self.pending.contains_key(&key) {
            return;
        }
        if self.pending.len() >= PENDING_GLYPH_LIMIT
            || self.pending_bytes > PENDING_GLYPH_BYTES - bytes
        {
            self.pending.clear();
            self.pending_bytes = 0;
        }
        self.pending_bytes += bytes;
        self.pending.insert(key, image);
    }

}

const MAX_RASTER_CONTEXTS: usize = 4;

struct Rasterizer {
    cache: Mutex<RasterState>,
    contexts: Box<[Mutex<Option<ScaleContext>>]>,
}

impl Rasterizer {
    fn new() -> Self {
        let count = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_RASTER_CONTEXTS);
        Self::with_capacity(count)
    }

    fn with_capacity(count: usize) -> Self {
        Self {
            cache: Mutex::new(RasterState::new()),
            contexts: (0..count.clamp(1, MAX_RASTER_CONTEXTS))
                .map(|_| Mutex::new(None))
                .collect(),
        }
    }

    // Never hold a cache or registry guard while borrowing a scaler.
    // Contexts are created only when concurrent cache misses need them.
    fn with_context<R>(&self, work: impl FnOnce(&mut ScaleContext) -> R) -> R {
        let mut slot = self
            .contexts
            .iter()
            .find_map(|slot| slot.try_lock())
            .unwrap_or_else(|| self.contexts[0].lock());
        work(slot.get_or_insert_with(ScaleContext::new))
    }

    fn cache(&self, generation: u64) -> Option<MutexGuard<'_, RasterState>> {
        let mut cache = self.cache.lock();
        if generation < cache.generation {
            return None;
        }
        if generation != cache.generation {
            *cache = RasterState::new();
            cache.generation = generation;
        }
        Some(cache)
    }

    fn image(&self, font: &RasterFont) -> Option<SwashImage> {
        if let Some(image) = self.cache(font.generation).and_then(|mut cache| cache.take(font.key)) {
            return Some(image);
        }
        self.with_context(|context| render_glyph(context, &font.font, font.key))
    }

    fn bounds(
        &self,
        font: &RasterFont,
        key: CacheKey,
        retain_image: bool,
    ) -> Option<Bounds<DevicePixels>> {
        if let Some(bounds) = self.cache(font.generation).and_then(|cache| {
            cache.pending.get(&key).map(swash_image_bounds)
        }) {
            return Some(bounds);
        }
        let image = self.with_context(|context| render_glyph(context, &font.font, key))?;
        let bounds = swash_image_bounds(&image);
        if retain_image && bounds.size.width.0 > 0 && bounds.size.height.0 > 0
            && let Some(mut cache) = self.cache(font.generation)
        {
            cache.remember(key, image);
        }
        Some(bounds)
    }
}

// Keep the raster algorithm aligned with cosmic-text 0.19.0 swash.rs
// (MIT OR Apache-2.0). Font lookup is already resolved by the registry.
fn render_glyph(
    context: &mut ScaleContext,
    font: &Arc<CosmicTextFont>,
    key: CacheKey,
) -> Option<SwashImage> {
    #[cfg(target_os = "linux")]
    if colrv1::has_paint(font, key.glyph_id)
        && let Some(image) = colrv1::render(font, key)
    {
        return Some(image);
    }

    let face = font.as_swash();
    let weight_tag = swash::Tag::from_be_bytes(*b"wght");
    let mut builder = context
        .builder(face)
        .size(f32::from_bits(key.font_size_bits))
        .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));
    if let Some(axis) = face.variations().find_by_tag(weight_tag) {
        let weight = f32::from(key.font_weight.0).clamp(axis.min_value(), axis.max_value());
        builder = builder.normalized_coords(
            face.variations().normalized_coords([(weight_tag, weight)]),
        );
    }
    let mut scaler = builder.build();
    let (mut x, mut y) = (key.x_bin.as_float(), key.y_bin.as_float());
    if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
        x = x.round();
        y = y.round();
    }
    let transform = key.flags.contains(CacheKeyFlags::FAKE_ITALIC).then(|| {
        Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0))
    });
    Render::new(&[
        RasterSource::ColorOutline(0),
        RasterSource::ColorBitmap(StrikeWith::BestFit),
        RasterSource::Outline,
    ])
    .format(Format::Alpha)
    .offset(Vector::new(x, y))
    .transform(transform)
    .render(&mut scaler, key.glyph_id)
}

impl Rasterizer {
    fn stable_vertical_frame(
        &self,
        font: &RasterFont,
        params: &RenderGlyphParams,
    ) -> StableVerticalRasterFrame {
        let key = StableVerticalFrameKey {
            font_id: params.font_id,
            font_size_bits: params.font_size.0.to_bits(),
            scale_factor_bits: params.scale_factor.to_bits(),
        };
        let cached = self.cache(font.generation).and_then(|cache| cache.stable_frames.get(&key).copied());
        let bounds = if let Some(bounds) = cached {
            bounds
        } else {
            let face = font.font.as_swash();
            let metrics = face.metrics(&[]);
            let scale = params.font_size.0 * params.scale_factor / metrics.units_per_em as f32;
            let top = (metrics.ascent * scale).ceil() as i32;
            let bottom = (metrics.descent * scale).floor() as i32;
            let mut bounds = Bounds {
                origin: point(DevicePixels(0), DevicePixels(-top)),
                size: size(DevicePixels(0), DevicePixels((top - bottom).max(1))),
            };
            for sample in STABLE_VERTICAL_FRAME_SAMPLE_CHARS {
                let glyph_id = face.charmap().map(*sample);
                if glyph_id != 0 {
                    let sample_key = CacheKey { glyph_id, ..font.key };
                    if let Some(sample_bounds) = self.bounds(font, sample_key, false) {
                        bounds = union_stable_vertical_frame_bounds(sample_bounds, bounds);
                    }
                }
            }
            // Another caller may have published this frame while we computed it.
            // Adopt the published frame, but never repopulate an obsolete generation.
            if let Some(mut cache) = self.cache(font.generation) {
                *cache.stable_frames.entry(key).or_insert(bounds)
            } else {
                bounds
            }
        };
        StableVerticalRasterFrame {
            origin_y: bounds.origin.y,
            height: bounds.size.height,
        }
    }

    fn raster_bounds(
        &self,
        font: &RasterFont,
        params: &RenderGlyphParams,
    ) -> Result<Bounds<DevicePixels>> {
        let Some(bounds) = self.bounds(font, font.key, true) else {
            return Ok(Bounds::default());
        };
        if params.is_cjk && !params.is_emoji {
            Ok(apply_stable_vertical_frame(
                bounds,
                self.stable_vertical_frame(font, params),
            ))
        } else {
            Ok(bounds)
        }
    }
}

struct RasterFont {
    font: Arc<CosmicTextFont>,
    key: CacheKey,
    generation: u64,
}

struct LoadedFont {
    font: Arc<CosmicTextFont>,
    source_features: FontFeatures,
    features: CosmicFontFeatures,
    weight: Weight,
    cache_key_flags: CacheKeyFlags,
    is_known_emoji_font: bool,
    #[cfg(target_os = "linux")]
    has_colrv1: bool,
    user_fallback_chain: Arc<[(FontId, SharedString)]>,
    automatic_system_fallback_pending: bool,
}

#[derive(Clone)]
struct FontMatchProperties {
    primary_family_name: SharedString,
    stretch: Stretch,
    style: FontDbStyle,
    weight: Weight,
    cache_key_flags: CacheKeyFlags,
    features: CosmicFontFeatures,
    fallback_chain: Arc<[(FontId, SharedString)]>,
}

impl FontMatchProperties {
    fn attrs<'a>(&'a self, font_id: FontId, family_name: &'a str) -> Attrs<'a> {
        Attrs::new()
            .metadata(font_id.0)
            .family(Family::Name(family_name))
            .stretch(self.stretch)
            .style(self.style)
            .weight(self.weight)
            .cache_key_flags(self.cache_key_flags)
            .font_features(self.features.clone())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StableVerticalFrameKey {
    font_id: FontId,
    font_size_bits: u32,
    scale_factor_bits: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StableVerticalRasterFrame {
    origin_y: DevicePixels,
    height: DevicePixels,
}

impl CosmicTextSystem {
    fn with_state<R>(
        &self,
        operation: TextOperation,
        work: impl FnOnce(&mut CosmicTextSystemState) -> R,
    ) -> R {
        let started = std::time::Instant::now();
        let mut state = self.state.write();
        let acquired = std::time::Instant::now();
        let result = work(&mut state);
        let completed = std::time::Instant::now();
        drop(state);
        text::record(
            TextBackend::Cosmic,
            operation,
            acquired.duration_since(started),
            completed.duration_since(acquired),
        );
        result
    }

    fn with_raster<R>(
        &self,
        operation: TextOperation,
        params: &RenderGlyphParams,
        work: impl FnOnce(&Rasterizer, &RasterFont) -> R,
    ) -> R {
        let started = std::time::Instant::now();
        let font = self.state.read().raster_font(params);
        let acquired = std::time::Instant::now();
        let result = work(&self.raster, &font);
        text::record(
            TextBackend::Cosmic,
            operation,
            acquired.duration_since(started),
            acquired.elapsed(),
        );
        result
    }

    #[doc(hidden)]
    pub fn new() -> Self {
        let (mut font_system, system_fonts_loaded) = minimal_startup_font_system();
        let platform_font_family: SharedString = startup_platform_font_name(&font_system).into();
        font_system
            .db_mut()
            .set_sans_serif_family(platform_font_family.to_string());

        Self {
            state: RwLock::new(CosmicTextSystemState {
                font_system,
                platform_font_family,
                raster_generation: 0,
                system_fonts_loaded,
                system_coverage_fallback_face: None,
                system_coverage_fallback_computed: false,
                coverage_best_fallback_logged: false,
                scratch: ShapeBuffer::default(),
                loaded_fonts: Vec::new(),
                font_ids_by_family_cache: HashMap::default(),
                loaded_font_paths: HashSet::default(),
                loaded_embedded_font_hashes: HashSet::default(),
                missing_glyph_sink: None,
            }),
            raster: Rasterizer::new(),
        }
    }
}

impl Default for CosmicTextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformTextSystem for CosmicTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.state.write().add_fonts(fonts)
    }

    fn add_font_paths(&self, paths: Vec<PathBuf>) -> Result<()> {
        self.state.write().add_font_paths(paths)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.state.write().missing_glyph_sink = sink;
    }

    fn prepare_system_fonts(&self) {
        #[cfg(target_os = "linux")]
        prepare_linux_system_fonts();
    }

    fn publish_prepared_system_fonts(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            return self.state.write().publish_prepared_linux_system_fonts();
        }

        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    fn set_application_font_family(&self, family: SharedString) {
        self.state.write().set_application_font_family(family);
    }

    fn platform_font_family(&self) -> SharedString {
        self.state.read().platform_font_family.clone()
    }

    fn all_font_names(&self) -> Vec<String> {
        let mut result = self
            .state
            .read()
            .font_system
            .db()
            .faces()
            .filter_map(|face| face.families.first().map(|family| family.0.clone()))
            .collect::<Vec<_>>();
        result.sort();
        result.dedup();
        result
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let key = FontKey::new(
            font.family.clone(),
            font.features.clone(),
            font.fallbacks.clone(),
            true,
            FontSourceSelection::Any,
        );
        // A cached family and already registered face require no mutation.
        // Release the read guard before taking the write lock on a miss;
        // the family cache may have been invalidated in the meantime.
        {
            let state = self.state.read();
            if let Some(candidates) = state.font_ids_by_family_cache.get(&key) {
                let database_id = state.select_database_id(candidates, font)?;
                if let Some(id) = state.find_font_id(database_id, &font.features) {
                    return Ok(id);
                }
            }
        }
        let mut state = self.state.write();
        let candidates = if let Some(font_ids) = state.font_ids_by_family_cache.get(&key) {
            font_ids.clone()
        } else {
            let font_ids = state.load_family(
                &font.family,
                &font.features,
                font.fallbacks.as_ref(),
                true,
                FontSourceSelection::Any,
            )?;
            state.font_ids_by_family_cache.insert(key, font_ids.clone());
            font_ids
        };

        let database_id = state.select_database_id(&candidates, font)?;
        state.font_id_for_database_id(database_id, &font.features)
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        #[cfg(target_os = "linux")]
        self.state.write().prewarm_fonts(font_ids);

        #[cfg(not(target_os = "linux"))]
        let _ = font_ids;
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let metrics = self
            .state
            .read()
            .loaded_font(font_id)
            .font
            .as_swash()
            .metrics(&[]);

        FontMetrics {
            units_per_em: metrics.units_per_em as u32,
            ascent: metrics.ascent,
            descent: -metrics.descent, // todo(linux) confirm this is correct
            line_gap: metrics.leading,
            underline_position: metrics.underline_offset,
            underline_thickness: metrics.stroke_size,
            cap_height: metrics.cap_height,
            x_height: metrics.x_height,
            // todo(linux): Compute this correctly
            bounding_box: Bounds {
                origin: point(0.0, 0.0),
                size: size(metrics.max_width, metrics.ascent + metrics.descent),
            },
        }
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let lock = self.state.read();
        let glyph_metrics = lock.loaded_font(font_id).font.as_swash().glyph_metrics(&[]);
        let glyph_id = glyph_id.0 as u16;
        // todo(linux): Compute this correctly
        // see https://github.com/servo/font-kit/blob/master/src/loaders/freetype.rs#L614-L620
        Ok(Bounds {
            origin: point(0.0, 0.0),
            size: size(
                glyph_metrics.advance_width(glyph_id),
                glyph_metrics.advance_height(glyph_id),
            ),
        })
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.state.read().advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.state.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.with_raster(TextOperation::RasterBounds, params, |raster, font| {
            raster.raster_bounds(font, params)
        })
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<GlyphRasterization> {
        if raster_bounds.size.width.0 == 0 || raster_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        }
        // Transfer pending pixels out of the raster state before conversion.
        // Channel conversion, mask expansion and stable-frame padding have
        // no font-state dependency.
        let image = self.with_raster(TextOperation::Rasterize, params, |raster, font| {
            raster.image(font).with_context(|| {
                format!("no image for {params:?} in font {:?}", font.font)
            })
        })?;
        rasterize_owned_image(image, params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let (layout, report) = self.with_state(TextOperation::Shape, |state| {
            state.layout_line(text, font_size, runs)
        });
        if let Some((sink, missing_glyphs)) = report {
            sink.report(missing_glyphs);
        }
        layout
    }
}

impl CosmicTextSystemState {
    fn ensure_system_fonts_loaded(&mut self) {
        if self.system_fonts_loaded {
            return;
        }

        #[cfg(target_os = "linux")]
        if self.publish_prepared_linux_system_fonts() {
            return;
        }

        self.font_system.db_mut().load_system_fonts();
        self.system_fonts_loaded = true;

        #[cfg(target_os = "linux")]
        {
            // Desktop-specific command discovery is intentionally background-only. If the prepared
            // snapshot is not ready, fontdb's generic sans-serif mapping is the safe foreground
            // fallback; a deferred publish will later switch to the desktop family and repaint.
            let resolved_family: SharedString =
                resolved_platform_font_name(&self.font_system).into();
            self.font_system
                .db_mut()
                .set_sans_serif_family(resolved_family.to_string());
            self.platform_font_family = resolved_family;
        }

        #[cfg(not(target_os = "linux"))]
        if !font_family_exists(&self.font_system, self.platform_font_family.as_ref()) {
            let resolved_family: SharedString =
                resolved_platform_font_name(&self.font_system).into();
            self.font_system
                .db_mut()
                .set_sans_serif_family(resolved_family.to_string());
            self.platform_font_family = resolved_family;
        }
        self.font_ids_by_family_cache.clear();
        self.system_coverage_fallback_face = None;
        self.system_coverage_fallback_computed = false;
        self.coverage_best_fallback_logged = false;
    }

    #[cfg(target_os = "linux")]
    fn publish_prepared_linux_system_fonts(&mut self) -> bool {
        let Some(prepared) = PREPARED_LINUX_SYSTEM_FONTS.get() else {
            return false;
        };

        let mut changed = false;
        if !self.system_fonts_loaded {
            let serif = prepared.database.family_name(&Family::Serif).to_owned();
            let sans_serif = prepared.database.family_name(&Family::SansSerif).to_owned();
            let cursive = prepared.database.family_name(&Family::Cursive).to_owned();
            let fantasy = prepared.database.family_name(&Family::Fantasy).to_owned();
            let monospace = prepared.database.family_name(&Family::Monospace).to_owned();

            let database = self.font_system.db_mut();
            let existing = database
                .faces()
                .map(|face| (face.post_script_name.clone(), face.index))
                .collect::<HashSet<_>>();
            for face in prepared.database.faces() {
                if existing.contains(&(face.post_script_name.clone(), face.index)) {
                    continue;
                }
                let mut face = face.clone();
                face.id = cosmic_text::fontdb::ID::dummy();
                database.push_face_info(face);
            }
            database.set_serif_family(serif);
            database.set_sans_serif_family(sans_serif);
            database.set_cursive_family(cursive);
            database.set_fantasy_family(fantasy);
            database.set_monospace_family(monospace);
            self.system_fonts_loaded = true;
            changed = true;
        }

        let resolved_family: SharedString = resolved_platform_font_name(&self.font_system).into();
        if self.platform_font_family != resolved_family {
            self.platform_font_family = resolved_family.clone();
            self.font_system
                .db_mut()
                .set_sans_serif_family(resolved_family.to_string());
            changed = true;
        }

        if changed {
            self.font_ids_by_family_cache.clear();
            self.raster_generation += 1;
            self.system_coverage_fallback_face = None;
            self.system_coverage_fallback_computed = false;
            self.coverage_best_fallback_logged = false;
        }
        changed
    }

    fn load_platform_targeted_fallback_fonts(&mut self) {
        #[cfg(target_os = "windows")]
        {
            let paths = windows_targeted_fallback_font_paths()
                .iter()
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .collect::<Vec<_>>();
            if let Err(error) = self.add_font_paths(paths) {
                log::warn!(
                    "gpui_system_font_fallback: failed to load Windows targeted fallback fonts: {error}"
                );
            }
        }
    }

    fn loaded_font(&self, font_id: FontId) -> &LoadedFont {
        &self.loaded_fonts[font_id.0]
    }

    #[cfg(target_os = "linux")]
    fn font_match_properties(&self, font_id: FontId) -> Option<FontMatchProperties> {
        let loaded_font = self.loaded_fonts.get(font_id.0)?;
        let face = self.font_system.db().face(loaded_font.font.id())?;
        let primary_family_name = face.families.first()?.0.clone().into();
        Some(FontMatchProperties {
            primary_family_name,
            stretch: face.stretch,
            style: face.style,
            weight: face.weight,
            cache_key_flags: loaded_font.cache_key_flags,
            features: loaded_font.features.clone(),
            fallback_chain: Arc::clone(&loaded_font.user_fallback_chain),
        })
    }

    #[cfg(target_os = "linux")]
    fn prewarm_fonts(&mut self, font_ids: &[FontId]) {
        for &font_id in font_ids {
            let Some(properties) = self.font_match_properties(font_id) else {
                continue;
            };
            let primary = properties.attrs(font_id, &properties.primary_family_name);
            self.font_system.get_font_matches(&primary);
            for (fallback_id, fallback_name) in properties.fallback_chain.iter() {
                let fallback = properties.attrs(*fallback_id, fallback_name);
                self.font_system.get_font_matches(&fallback);
            }
        }
    }

    fn set_application_font_family(&mut self, family: SharedString) {
        let requested_family = family;
        let resolved_family: SharedString = if requested_family.as_ref() == ".SystemUIFont" {
            if font_family_exists(&self.font_system, self.platform_font_family.as_ref()) {
                self.platform_font_family.clone()
            } else {
                self.ensure_system_fonts_loaded();
                resolved_platform_font_name(&self.font_system).into()
            }
        } else {
            requested_family.clone()
        };
        self.platform_font_family = resolved_family.clone();
        #[cfg(not(target_os = "linux"))]
        self.font_system
            .db_mut()
            .set_sans_serif_family(resolved_family.to_string());
        self.font_ids_by_family_cache.clear();
        self.raster_generation += 1;
        self.system_coverage_fallback_face = None;
        self.system_coverage_fallback_computed = false;
        self.coverage_best_fallback_logged = false;
        log::info!(
            "gpui_text_font: application_font_family=\"{}\" resolved_family=\"{}\"",
            requested_family,
            resolved_family
        );
    }

    fn automatic_system_fallback_chain(
        &mut self,
        features: &FontFeatures,
        primary_family: &str,
        probe_character: Option<char>,
    ) -> Arc<[(FontId, SharedString)]> {
        let platform_family = self.platform_font_family.clone();
        if !platform_family.eq_ignore_ascii_case(primary_family)
            && let Some(fallback) =
                self.load_system_fallback_family(platform_family.as_ref(), features)
            && charmap_covers_probe_or_system_text_sample(
                self.loaded_font(fallback.0).font.as_swash().charmap(),
                probe_character,
            )
        {
            return Arc::from(vec![fallback]);
        }

        let best_face = probe_character
            .and_then(|character| {
                best_system_text_probe_fallback_face(&self.font_system, character)
            })
            .or_else(|| self.system_coverage_fallback_face());
        if let Some(best_face) = best_face
            && !best_face.family.eq_ignore_ascii_case(primary_family)
            && let Some(fallback) =
                self.load_system_fallback_face(&best_face, features, probe_character)
        {
            return Arc::from(vec![fallback]);
        }

        Arc::from(Vec::new())
    }

    fn ensure_automatic_system_fallback_for_text(&mut self, font_id: FontId, text: &str) {
        let Some((features, primary_family, probe_character)) =
            self.loaded_fonts.get(font_id.0).and_then(|font| {
                if !font.automatic_system_fallback_pending {
                    return None;
                }

                let probe_character = first_missing_font_coverage_probe(text, |character| {
                    font.font.as_swash().charmap().map(character) != 0
                })?;
                let face = self.font_system.db().face(font.font.id())?;
                let family = face.families.first()?.0.clone();
                Some((font.source_features.clone(), family, probe_character))
            })
        else {
            return;
        };

        self.load_platform_targeted_fallback_fonts();
        let fallback_chain = self.automatic_system_fallback_chain(
            &features,
            primary_family.as_str(),
            Some(probe_character),
        );
        if let Some(font) = self.loaded_fonts.get_mut(font_id.0) {
            font.user_fallback_chain = fallback_chain;
            font.automatic_system_fallback_pending = false;
        }
    }

    fn load_system_fallback_family(
        &mut self,
        family: &str,
        features: &FontFeatures,
    ) -> Option<(FontId, SharedString)> {
        let fallback_key = FontKey::new(
            SharedString::from(family.to_owned()),
            features.clone(),
            None,
            false,
            FontSourceSelection::SystemOnly,
        );
        let fallback_ids = if let Some(cached) = self.font_ids_by_family_cache.get(&fallback_key) {
            cached.clone()
        } else {
            let loaded = self
                .load_family(
                    family,
                    features,
                    None,
                    false,
                    FontSourceSelection::SystemOnly,
                )
                .unwrap_or_else(|error| {
                    log::warn!(
                        "gpui_system_font_fallback: failed to load system fallback family \"{}\": {}",
                        family,
                        error
                    );
                    SmallVec::new()
                });
            self.font_ids_by_family_cache
                .insert(fallback_key, loaded.clone());
            loaded
        };

        let fallback_id = fallback_ids.first().copied()?;
        let database_id = self.loaded_fonts[fallback_id.0].font.id();
        let face = self.font_system.db().face(database_id)?;
        let fallback_family = face
            .families
            .first()
            .map(|family| SharedString::from(family.0.clone()))?;
        Some((fallback_id, fallback_family))
    }

    fn load_system_fallback_face(
        &mut self,
        fallback_face: &SystemFallbackFace,
        features: &FontFeatures,
        probe_character: Option<char>,
    ) -> Option<(FontId, SharedString)> {
        let font_id = self
            .font_id_for_database_id(fallback_face.database_id, features)
            .ok()?;
        let face = self.font_system.db().face(fallback_face.database_id)?;
        if !FontSourceSelection::SystemOnly.matches(&face.source)
            || !face_allowed_for_text_fallback(&face.post_script_name, probe_character)
        {
            return None;
        }

        if !charmap_covers_probe_or_system_text_sample(
            self.loaded_font(font_id).font.as_swash().charmap(),
            probe_character,
        ) {
            log::warn!(
                "gpui_system_font_fallback: coverage fallback face did not retain text coverage after load family=\"{}\" postscript=\"{}\" face_id={:?}",
                fallback_face.family,
                face.post_script_name,
                face.id,
            );
            return None;
        }

        if !self.coverage_best_fallback_logged {
            log::info!(
                "gpui_system_font_fallback: coverage_best_font_used family=\"{}\" postscript=\"{}\" score={} face_id={:?}",
                fallback_face.family,
                face.post_script_name,
                fallback_face.score,
                face.id,
            );
            self.coverage_best_fallback_logged = true;
        }
        Some((font_id, fallback_face.family.clone()))
    }

    fn system_coverage_fallback_face(&mut self) -> Option<SystemFallbackFace> {
        if self.system_coverage_fallback_computed {
            return self.system_coverage_fallback_face.clone();
        }

        self.system_coverage_fallback_computed = true;
        self.system_coverage_fallback_face = best_system_text_fallback_face(&self.font_system);
        self.system_coverage_fallback_face.clone()
    }

    #[profiling::function]
    fn add_fonts(&mut self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let db = self.font_system.db_mut();
        for bytes in fonts {
            let font_hash = font_bytes_hash(bytes.as_ref());
            if self.loaded_embedded_font_hashes.contains(&font_hash) {
                continue;
            }

            match bytes {
                Cow::Borrowed(embedded_font) => {
                    db.load_font_data(embedded_font.to_vec());
                }
                Cow::Owned(bytes) => {
                    db.load_font_data(bytes);
                }
            }
            self.loaded_embedded_font_hashes.insert(font_hash);
        }
        self.font_ids_by_family_cache.clear();
        self.raster_generation += 1;
        self.system_coverage_fallback_face = None;
        self.system_coverage_fallback_computed = false;
        self.coverage_best_fallback_logged = false;
        Ok(())
    }

    fn add_font_paths(&mut self, paths: Vec<PathBuf>) -> Result<()> {
        let db = self.font_system.db_mut();
        for path in paths {
            let path = path.canonicalize().unwrap_or(path);
            if self.loaded_font_paths.contains(&path) {
                continue;
            }

            db.load_font_file(&path)
                .with_context(|| format!("loading default font from {}", path.display()))?;
            self.loaded_font_paths.insert(path);
        }
        self.font_ids_by_family_cache.clear();
        self.raster_generation += 1;
        self.system_coverage_fallback_face = None;
        self.system_coverage_fallback_computed = false;
        self.coverage_best_fallback_logged = false;
        Ok(())
    }

    #[profiling::function]
    fn load_family(
        &mut self,
        name: &str,
        features: &FontFeatures,
        fallbacks: Option<&FontFallbacks>,
        automatic_fallbacks: bool,
        source_selection: FontSourceSelection,
    ) -> Result<SmallVec<[FontId; 4]>> {
        let requested_name = name;
        // Linux's native fallback resolves scripts and locale per shaped span. A single
        // coverage-scored family (biased toward a fixed multilingual sample) hides that
        // resolution, e.g. routing Japanese kana through a Hong Kong CJK face.
        let automatic_system_fallback = !cfg!(target_os = "linux")
            && automatic_fallbacks
            && fallbacks.is_none_or(|fallbacks| fallbacks.fallback_list().is_empty());
        let user_fallback_chain: Arc<[(FontId, SharedString)]> = match fallbacks {
            Some(fallbacks) if !fallbacks.fallback_list().is_empty() => {
                let mut chain = Vec::new();
                for fallback_name in fallbacks.fallback_list() {
                    let fallback_key = FontKey::new(
                        SharedString::from(fallback_name.clone()),
                        features.clone(),
                        None,
                        false,
                        FontSourceSelection::Any,
                    );
                    let fallback_ids =
                        if let Some(cached) = self.font_ids_by_family_cache.get(&fallback_key) {
                            cached.clone()
                        } else {
                            let loaded = self.load_family(
                                fallback_name,
                                features,
                                None,
                                false,
                                FontSourceSelection::Any,
                            )?;
                            self.font_ids_by_family_cache
                                .insert(fallback_key.clone(), loaded.clone());
                            loaded
                        };
                    let Some(&fallback_id) = fallback_ids.first() else {
                        continue;
                    };
                    let database_id = self.loaded_fonts[fallback_id.0].font.id();
                    if let Some(face) = self.font_system.db().face(database_id)
                        && let Some(family) = face.families.first()
                    {
                        chain.push((fallback_id, SharedString::from(family.0.clone())));
                    }
                }
                Arc::from(chain)
            }
            _ if automatic_system_fallback => {
                self.automatic_system_fallback_chain(features, name, None)
            }
            _ => Arc::from(Vec::new()),
        };
        let automatic_system_fallback_pending = automatic_system_fallback
            && user_fallback_chain.is_empty()
            && !self.system_fonts_loaded;

        let name = crate::text_system::fallback_font_name(name, self.platform_font_family.as_ref())
            .to_owned();

        let families = self
            .font_system
            .db()
            .faces()
            .filter(|face| {
                source_selection.matches(&face.source)
                    && face.families.iter().any(|family| *name == family.0)
            })
            .map(|face| (face.id, face.post_script_name.clone(), face.weight))
            .collect::<SmallVec<[_; 4]>>();

        if families.is_empty() && !self.system_fonts_loaded {
            self.ensure_system_fonts_loaded();
            return self.load_family(
                requested_name,
                features,
                fallbacks,
                automatic_fallbacks,
                source_selection,
            );
        }

        let mut loaded_font_ids = SmallVec::new();
        for (font_id, postscript_name, weight) in families {
            if let Some(existing_font_id) = self.loaded_font_id(
                font_id,
                weight,
                features,
                default_cache_key_flags(),
                &user_fallback_chain,
                automatic_system_fallback_pending,
            ) {
                loaded_font_ids.push(existing_font_id);
                continue;
            }

            let font = self
                .font_system
                .get_font(font_id, weight)
                .context("Could not load font")?;

            // HACK: To let the storybook run and render Windows caption icons. We should actually do better font fallback.
            let allowed_bad_font_names = [
                "SegoeFluentIcons", // NOTE: Segoe fluent icons postscript name is inconsistent
                "Segoe Fluent Icons",
            ];

            // A Linux font can legitimately cover only a script absent from this sample.
            // Do not remove such a face from the native fallback catalog.
            if !cfg!(target_os = "linux")
                && font.as_swash().charmap().map('m') == 0
                && !allowed_bad_font_names.contains(&postscript_name.as_str())
                && !charmap_covers_system_text_sample(font.as_swash().charmap())
            {
                self.font_system.db_mut().remove_face(font.id());
                continue;
            };

            let font_id = FontId(self.loaded_fonts.len());
            loaded_font_ids.push(font_id);
            self.loaded_fonts.push(LoadedFont {
                #[cfg(target_os = "linux")]
                has_colrv1: colrv1::has_colrv1(&font),
                font,
                source_features: features.clone(),
                features: features.try_into()?,
                weight,
                cache_key_flags: default_cache_key_flags(),
                is_known_emoji_font: check_is_known_emoji_font(&postscript_name),
                user_fallback_chain: Arc::clone(&user_fallback_chain),
                automatic_system_fallback_pending,
            });
        }

        Ok(loaded_font_ids)
    }

    fn loaded_font_id(
        &self,
        database_id: cosmic_text::fontdb::ID,
        weight: Weight,
        features: &FontFeatures,
        cache_key_flags: CacheKeyFlags,
        user_fallback_chain: &Arc<[(FontId, SharedString)]>,
        automatic_system_fallback_pending: bool,
    ) -> Option<FontId> {
        self.loaded_fonts
            .iter()
            .enumerate()
            .find(|(_, loaded_font)| {
                loaded_font.font.id() == database_id
                    && loaded_font.weight == weight
                    && loaded_font.source_features == *features
                    && loaded_font.cache_key_flags == cache_key_flags
                    && loaded_font.user_fallback_chain.as_ref() == user_fallback_chain.as_ref()
                    && loaded_font.automatic_system_fallback_pending
                        == automatic_system_fallback_pending
            })
            .map(|(index, _)| FontId(index))
    }

    fn select_database_id(
        &self,
        candidates: &[FontId],
        font: &Font,
    ) -> Result<cosmic_text::fontdb::ID> {
        let selection_weight = font.weight.into();
        let family = font.family.as_ref();
        // load_family expands GPUI aliases. Query the same installed family, or fontdb
        // misses the alias and the weight-only fallback can pick an italic desktop face.
        #[cfg(target_os = "linux")]
        let family =
            crate::text_system::fallback_font_name(family, self.platform_font_family.as_ref());
        let names = [Family::Name(family)];
        let query = Query {
            families: &names,
            weight: selection_weight,
            stretch: Stretch::Normal,
            style: font.style.into(),
        };

        if let Some(database_id) = self.font_system.db().query(&query)
            && candidates
                .iter()
                .copied()
                .any(|font_id| self.loaded_font(font_id).font.id() == database_id)
        {
            return Ok(database_id);
        }

        let closest = candidates
            .iter()
            .copied()
            .min_by_key(|font_id| {
                let database_id = self.loaded_font(*font_id).font.id();
                let face = self.font_system.db().face(database_id);
                face.map_or(u16::MAX, |face| {
                    face.weight.0.abs_diff(font.weight.0 as u16)
                })
            })
            .context("requested font family contains no font matching the other parameters")?;

        Ok(self.loaded_font(closest).font.id())
    }

    fn find_font_id(
        &self,
        database_id: cosmic_text::fontdb::ID,
        features: &FontFeatures,
    ) -> Option<FontId> {
        self.loaded_fonts
            .iter()
            .position(|loaded_font| {
                loaded_font.font.id() == database_id && loaded_font.source_features == *features
            })
            .map(FontId)
    }

    fn font_id_for_database_id(
        &mut self,
        database_id: cosmic_text::fontdb::ID,
        features: &FontFeatures,
    ) -> Result<FontId> {
        if let Some(id) = self.find_font_id(database_id, features) {
            return Ok(id);
        }

        let Some(face) = self.font_system.db().face(database_id) else {
            anyhow::bail!("font face not found");
        };
        let weight = face.weight;
        let post_script_name = face.post_script_name.clone();
        let font = self
            .font_system
            .get_font(database_id, weight)
            .context("Could not load font")?;
        let font_id = FontId(self.loaded_fonts.len());
        self.loaded_fonts.push(LoadedFont {
            #[cfg(target_os = "linux")]
            has_colrv1: colrv1::has_colrv1(&font),
            font,
            source_features: features.clone(),
            features: features.try_into()?,
            weight,
            cache_key_flags: default_cache_key_flags(),
            is_known_emoji_font: check_is_known_emoji_font(&post_script_name),
            user_fallback_chain: Arc::from(Vec::new()),
            automatic_system_fallback_pending: false,
        });
        Ok(font_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let glyph_metrics = self.loaded_font(font_id).font.as_swash().glyph_metrics(&[]);
        Ok(Size {
            width: glyph_metrics.advance_width(glyph_id.0 as u16),
            height: glyph_metrics.advance_height(glyph_id.0 as u16),
        })
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let glyph_id = self.loaded_font(font_id).font.as_swash().charmap().map(ch);
        if glyph_id == 0 {
            None
        } else {
            Some(GlyphId(glyph_id.into()))
        }
    }

    fn glyph_cache_key(&self, params: &RenderGlyphParams) -> CacheKey {
        let loaded_font = self.loaded_font(params.font_id);
        let subpixel_shift = point(
            params.subpixel_variant.x as f32 / SUBPIXEL_VARIANTS_X as f32 / params.scale_factor,
            params.subpixel_variant.y as f32 / SUBPIXEL_VARIANTS_Y as f32 / params.scale_factor,
        );

        CacheKey::new(
            loaded_font.font.id(),
            params.glyph_id.0 as u16,
            (params.font_size * params.scale_factor).0,
            (subpixel_shift.x, subpixel_shift.y.trunc()),
            loaded_font.weight,
            loaded_font.cache_key_flags,
        )
        .0
    }

    fn raster_font(&self, params: &RenderGlyphParams) -> RasterFont {
        RasterFont {
            font: self.loaded_font(params.font_id).font.clone(),
            key: self.glyph_cache_key(params),
            generation: self.raster_generation,
        }
    }

    /// This is used when cosmic_text has chosen a fallback font instead of using the requested
    /// font, typically to handle some unicode characters. When this happens, `loaded_fonts` may not
    /// yet have an entry for this fallback font, and so one is added.
    ///
    /// Note that callers shouldn't use this `FontId` somewhere that will retrieve the corresponding
    /// `LoadedFont.features`, as it will have an arbitrarily chosen or empty value. The only
    /// current use of this field is for the *input* of `layout_line`, and so it's fine to use
    /// `font_id_for_cosmic_id` when computing the *output* of `layout_line`.
    fn font_id_for_cosmic_id(
        &mut self,
        id: cosmic_text::fontdb::ID,
        weight: Weight,
        cache_key_flags: CacheKeyFlags,
    ) -> Option<FontId> {
        if let Some(ix) = self.loaded_fonts.iter().position(|loaded_font| {
            loaded_font.font.id() == id
                && loaded_font.source_features == FontFeatures::default()
                && loaded_font.weight == weight
                && loaded_font.cache_key_flags == cache_key_flags
        }) {
            Some(FontId(ix))
        } else {
            let face = self.font_system.db().face(id)?;
            let post_script_name = face.post_script_name.clone();
            let font = self.font_system.get_font(id, weight)?;

            let font_id = FontId(self.loaded_fonts.len());
            self.loaded_fonts.push(LoadedFont {
                #[cfg(target_os = "linux")]
                has_colrv1: colrv1::has_colrv1(&font),
                font,
                source_features: FontFeatures::default(),
                features: CosmicFontFeatures::new(),
                weight,
                cache_key_flags,
                is_known_emoji_font: check_is_known_emoji_font(&post_script_name),
                user_fallback_chain: Arc::from(Vec::new()),
                automatic_system_fallback_pending: false,
            });

            Some(font_id)
        }
    }

    #[profiling::function]
    fn layout_line(
        &mut self,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> (LineLayout, Option<(Arc<dyn MissingGlyphSink>, Vec<MissingGlyph>)>) {
        let mut attrs_list = AttrsList::new(&Attrs::new());
        let mut offs = 0;
        for run in font_runs {
            let run_end = offs + run.len;
            self.ensure_automatic_system_fallback_for_text(
                run.font_id,
                text.get(offs..run_end).unwrap_or_default(),
            );
            let loaded_font = self.loaded_font(run.font_id);
            let Some(font) = self.font_system.db().face(loaded_font.font.id()) else {
                log::warn!(
                    "font face not found in database for font_id {:?}",
                    run.font_id
                );
                offs = run_end;
                continue;
            };
            let Some(first_family) = font.families.first() else {
                log::warn!(
                    "font face has no family names for font_id {:?}",
                    run.font_id
                );
                offs = run_end;
                continue;
            };

            let primary_family_name: SharedString = first_family.0.clone().into();
            let primary_stretch = font.stretch;
            let primary_style = font.style;
            let primary_weight = font.weight;
            let primary_cache_key_flags = loaded_font.cache_key_flags;
            let primary_features = loaded_font.features.clone();
            let fallback_chain = Arc::clone(&loaded_font.user_fallback_chain);
            let fallback_trace_families =
                if script_text_trace_enabled() && !fallback_chain.is_empty() {
                    Some(
                        fallback_chain
                            .iter()
                            .map(|(_, family)| family.to_string())
                            .collect::<Vec<_>>(),
                    )
                } else {
                    None
                };

            let primary_attrs = Attrs::new()
                .metadata(run.font_id.0)
                .family(Family::Name(&primary_family_name))
                .stretch(primary_stretch)
                .style(primary_style)
                .weight(primary_weight)
                .cache_key_flags(primary_cache_key_flags)
                .font_features(primary_features.clone());
            let fallback_attrs: SmallVec<[Attrs<'_>; 4]> = fallback_chain
                .iter()
                .map(|(fallback_id, fallback_name)| {
                    Attrs::new()
                        .metadata(fallback_id.0)
                        .family(Family::Name(fallback_name))
                        .stretch(primary_stretch)
                        .style(primary_style)
                        .weight(primary_weight)
                        .cache_key_flags(primary_cache_key_flags)
                        .font_features(primary_features.clone())
                })
                .collect();

            let spans = if fallback_chain.is_empty() {
                let mut spans = SmallVec::<[RunSpan; 4]>::new();
                spans.push(RunSpan {
                    start: offs,
                    end: run_end,
                    slot: None,
                    font_id: run.font_id,
                });
                spans
            } else {
                let loaded_fonts = &self.loaded_fonts;
                let covers = |id: FontId, ch: char| charmap_covers(loaded_fonts, id, ch);
                compute_run_spans(text, offs, run.len, run.font_id, &fallback_chain, &covers)
            };

            for span in spans {
                let attrs = match span.slot {
                    None => &primary_attrs,
                    Some(index) => &fallback_attrs[index],
                };
                let span_text = text.get(span.start..span.end).unwrap_or_default();
                if let Some(fallback_trace_families) = fallback_trace_families.as_ref()
                    && span.slot.is_some()
                    && text_font_coverage_probe_character(span_text).is_some()
                {
                    let properties = text_cluster_properties(span_text);
                    let fallback_family = span
                        .slot
                        .and_then(|slot| fallback_trace_families.get(slot))
                        .map(String::as_str)
                        .unwrap_or("<unknown>");
                    log::info!(
                        "gpui_script_text_trace: fallback_span text={:?} script=\"{}\" direction={:?} primary_family=\"{}\" fallback_family=\"{}\" fallback_font_id={:?}",
                        span_text,
                        properties.script.name(),
                        properties.direction,
                        primary_family_name,
                        fallback_family,
                        span.font_id,
                    );
                }
                attrs_list.add_span(span.start..span.end, attrs);
            }
            offs = run_end;
        }

        let line = ShapeLine::new(
            &mut self.font_system,
            text,
            &attrs_list,
            cosmic_text::Shaping::Advanced,
            4,
        );
        let mut layout_lines = Vec::with_capacity(1);
        line.layout_to_buffer(
            &mut self.scratch,
            font_size.0,
            None, // We do our own wrapping
            cosmic_text::Wrap::None,
            Ellipsize::None,
            None,
            &mut layout_lines,
            None,
            Hinting::default(),
        );
        let layout = layout_lines.first().unwrap();

        let missing_glyphs = self.missing_glyph_sink.as_ref().map(|_| {
            self.missing_glyphs(
                text,
                font_runs,
                layout
                    .glyphs
                    .iter()
                    .filter(|glyph| glyph.glyph_id == 0)
                    .map(|glyph| glyph.start),
            )
        });

        let mut runs: Vec<ShapedRun> =
            Vec::with_capacity(layout.glyphs.len().min(font_runs.len().max(1)));
        let trace_script_text = script_text_trace_enabled();
        for glyph in &layout.glyphs {
            let mut font_id = FontId(glyph.metadata);
            let mut loaded_font = self.loaded_font(font_id);
            if loaded_font.font.id() != glyph.font_id
                || loaded_font.weight != glyph.font_weight
                || loaded_font.cache_key_flags != glyph.cache_key_flags
            {
                let Some(resolved_font_id) = self.font_id_for_cosmic_id(
                    glyph.font_id,
                    glyph.font_weight,
                    glyph.cache_key_flags,
                ) else {
                    continue;
                };
                font_id = resolved_font_id;
                loaded_font = self.loaded_font(font_id);
            }
            let is_emoji = loaded_font.is_known_emoji_font;

            // HACK: Prevent crash caused by variation selectors in known emoji faces.
            if glyph.glyph_id == 3 && is_emoji {
                continue;
            }
            let cluster_text = text.get(glyph.start..glyph.end).unwrap_or_default();
            #[cfg(target_os = "linux")]
            let is_emoji = is_emoji
                || (loaded_font.has_colrv1
                    && text_cluster_properties(cluster_text).contains_emoji
                    && colrv1::has_paint(&loaded_font.font, glyph.glyph_id));
            let uses_stable_vertical_raster_frame =
                text_uses_stable_vertical_raster_frame(cluster_text);
            if trace_script_text
                && text_font_coverage_probe_character(cluster_text).is_some()
                && let Some(face) = self.font_system.db().face(loaded_font.font.id())
            {
                let properties = text_cluster_properties(cluster_text);
                let family = face
                    .families
                    .first()
                    .map(|family| family.0.as_str())
                    .unwrap_or("<unknown>");
                log::info!(
                    "gpui_script_text_trace: text={:?} script=\"{}\" direction={:?} glyph_id={} font_id={:?} family=\"{}\" postscript=\"{}\" weight={:?} face_id={:?} layout_x={} layout_y={} glyph_font_size={}",
                    cluster_text,
                    properties.script.name(),
                    properties.direction,
                    glyph.glyph_id,
                    font_id,
                    family,
                    face.post_script_name,
                    face.weight,
                    face.id,
                    glyph.x,
                    glyph.y,
                    glyph.font_size,
                );
            }

            let shaped_glyph = ShapedGlyph {
                id: GlyphId(glyph.glyph_id as u32),
                position: point(glyph.x.into(), glyph.y.into()),
                render_offset: Point::default(),
                font_size: glyph.font_size.into(),
                index: glyph.start,
                is_emoji,
                is_cjk: uses_stable_vertical_raster_frame,
            };

            if let Some(last_run) = runs
                .last_mut()
                .filter(|last_run| last_run.font_id == font_id)
            {
                last_run.glyphs.push(shaped_glyph);
            } else {
                runs.push(ShapedRun {
                    font_id,
                    glyphs: vec![shaped_glyph],
                });
            }
        }

        let report = self.missing_glyph_sink.clone().zip(missing_glyphs);
        (
            LineLayout {
                font_size,
                width: layout.w.into(),
                ascent: layout.max_ascent.into(),
                descent: layout.max_descent.into(),
                runs,
                len: text.len(),
            },
            report,
        )
    }

    fn missing_glyphs(
        &self,
        text: &str,
        font_runs: &[FontRun],
        missing_text_indices: impl IntoIterator<Item = usize>,
    ) -> Vec<MissingGlyph> {
        let mut missing_text_indices = missing_text_indices.into_iter().peekable();
        if missing_text_indices.peek().is_none() {
            return Vec::new();
        }

        let mut missing_text_indices = missing_text_indices.collect::<Vec<_>>();
        missing_text_indices.sort_unstable();
        missing_text_indices.dedup();

        let mut font_run_index = 0;
        let mut font_run_end = font_runs.first().map_or(0, |run| run.len);
        let mut missing_glyphs = Vec::new();
        let mut missing_index = 0;

        for (grapheme_start, grapheme) in text.grapheme_indices(true) {
            let grapheme_end = grapheme_start + grapheme.len();
            while missing_text_indices
                .get(missing_index)
                .is_some_and(|text_index| *text_index < grapheme_start)
            {
                missing_index += 1;
            }

            let Some(&text_index) = missing_text_indices.get(missing_index) else {
                break;
            };
            if text_index >= grapheme_end {
                continue;
            }

            while font_run_end <= text_index && font_run_index + 1 < font_runs.len() {
                font_run_index += 1;
                font_run_end += font_runs[font_run_index].len;
            }

            let font_class = self.fallback_font_class(
                font_runs
                    .get(font_run_index)
                    .or_else(|| font_runs.last())
                    .map(|run| run.font_id),
            );
            missing_glyphs.push(MissingGlyph::new(grapheme.to_owned().into(), font_class));

            while missing_text_indices
                .get(missing_index)
                .is_some_and(|text_index| *text_index < grapheme_end)
            {
                missing_index += 1;
            }
        }

        missing_glyphs
    }

    fn fallback_font_class(&self, font_id: Option<FontId>) -> FallbackFontClass {
        let Some(font_id) = font_id else {
            return FallbackFontClass::Proportional;
        };
        let loaded_font = self.loaded_font(font_id);
        let is_monospace = self
            .font_system
            .db()
            .face(loaded_font.font.id())
            .is_some_and(|face| face.monospaced);
        if is_monospace {
            FallbackFontClass::Monospace
        } else {
            FallbackFontClass::Proportional
        }
    }
}

impl TryFrom<&FontFeatures> for CosmicFontFeatures {
    type Error = anyhow::Error;

    fn try_from(features: &FontFeatures) -> Result<Self> {
        let mut result = CosmicFontFeatures::new();
        for feature in features.0.iter() {
            let name_bytes: [u8; 4] = feature
                .0
                .as_bytes()
                .try_into()
                .context("Incorrect feature flag format")?;

            let tag = cosmic_text::FeatureTag::new(&name_bytes);

            result.set(tag, feature.1);
        }
        Ok(result)
    }
}

impl From<FontWeight> for cosmic_text::Weight {
    fn from(value: FontWeight) -> Self {
        cosmic_text::Weight(value.0 as u16)
    }
}

impl From<FontStyle> for cosmic_text::Style {
    fn from(style: FontStyle) -> Self {
        match style {
            FontStyle::Normal => cosmic_text::Style::Normal,
            FontStyle::Italic => cosmic_text::Style::Italic,
            FontStyle::Oblique => cosmic_text::Style::Oblique,
        }
    }
}

fn check_is_known_emoji_font(postscript_name: &str) -> bool {
    // TODO: Include other common emoji fonts
    matches!(
        postscript_name,
        "NotoColorEmoji" | "SegoeUIEmoji" | "AppleColorEmoji"
    )
}

fn default_cache_key_flags() -> CacheKeyFlags {
    CacheKeyFlags::empty()
}

fn script_text_trace_enabled() -> bool {
    log::log_enabled!(target: "gpui::text", log::Level::Trace)
}

fn font_bytes_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

const STABLE_VERTICAL_FRAME_SAMPLE_CHARS: &[char] = &[
    '\u{56fe}', '\u{8d44}', '\u{6e90}', '\u{5305}', '\u{6982}', '\u{89c8}', '\u{5bfc}', '\u{822a}',
    '\u{590d}', '\u{5236}', '\u{8def}', '\u{5f84}', '\u{65e5}', '\u{672c}', '\u{97e9}', '\u{9ad8}',
    '\u{4e2d}', '\u{6587}', '\u{56fd}', '\u{95e8}',
];

fn swash_image_bounds(image: &SwashImage) -> Bounds<DevicePixels> {
    Bounds {
        origin: point(image.placement.left.into(), (-image.placement.top).into()),
        size: size(image.placement.width.into(), image.placement.height.into()),
    }
}

fn union_stable_vertical_frame_bounds(
    glyph_bounds: Bounds<DevicePixels>,
    frame_bounds: Bounds<DevicePixels>,
) -> Bounds<DevicePixels> {
    let origin = point(
        glyph_bounds.origin.x.min(frame_bounds.origin.x),
        glyph_bounds.origin.y.min(frame_bounds.origin.y),
    );
    let right = (glyph_bounds.origin.x.0 + glyph_bounds.size.width.0)
        .max(frame_bounds.origin.x.0 + frame_bounds.size.width.0);
    let bottom = (glyph_bounds.origin.y.0 + glyph_bounds.size.height.0)
        .max(frame_bounds.origin.y.0 + frame_bounds.size.height.0);
    Bounds {
        origin,
        size: size(
            DevicePixels((right - origin.x.0).max(1)),
            DevicePixels((bottom - origin.y.0).max(1)),
        ),
    }
}

fn apply_stable_vertical_frame(
    glyph_bounds: Bounds<DevicePixels>,
    frame: StableVerticalRasterFrame,
) -> Bounds<DevicePixels> {
    let top = glyph_bounds.origin.y.min(frame.origin_y);
    let bottom = (glyph_bounds.origin.y.0 + glyph_bounds.size.height.0)
        .max(frame.origin_y.0 + frame.height.0);
    Bounds {
        origin: point(glyph_bounds.origin.x, top),
        size: size(
            glyph_bounds.size.width,
            DevicePixels((bottom - top.0).max(1)),
        ),
    }
}

fn first_missing_font_coverage_probe(
    text: &str,
    mut covers: impl FnMut(char) -> bool,
) -> Option<char> {
    text.graphemes(true)
        .filter_map(text_font_coverage_probe_character)
        .find(|character| !covers(*character))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunSpan {
    start: usize,
    end: usize,
    slot: Option<usize>,
    font_id: FontId,
}

fn compute_run_spans(
    text: &str,
    run_offset: usize,
    run_len: usize,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> SmallVec<[RunSpan; 4]> {
    let mut spans = SmallVec::new();
    let run_end = run_offset + run_len;
    if run_end <= run_offset {
        return spans;
    }
    if fallback_chain.is_empty() {
        spans.push(RunSpan {
            start: run_offset,
            end: run_end,
            slot: None,
            font_id: primary,
        });
        return spans;
    }

    let run_text = &text[run_offset..run_end];
    let mut span_start = run_offset;
    let mut span_slot = None;
    let mut span_font_id = primary;

    for (grapheme_index, grapheme) in run_text.grapheme_indices(true) {
        let absolute_index = run_offset + grapheme_index;
        let next_slot = if let Some(character) = text_font_coverage_probe_character(grapheme) {
            pick_covering_slot(character, span_slot, primary, fallback_chain, covers)
        } else if grapheme.chars().all(|character| character.is_ascii()) {
            None
        } else {
            span_slot
        };
        if next_slot == span_slot {
            continue;
        }
        if absolute_index > span_start {
            spans.push(RunSpan {
                start: span_start,
                end: absolute_index,
                slot: span_slot,
                font_id: span_font_id,
            });
        }
        span_start = absolute_index;
        span_slot = next_slot;
        span_font_id = slot_font_id(next_slot, primary, fallback_chain);
    }

    if span_start < run_end {
        spans.push(RunSpan {
            start: span_start,
            end: run_end,
            slot: span_slot,
            font_id: span_font_id,
        });
    }

    spans
}

fn slot_font_id(
    slot: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
) -> FontId {
    match slot {
        None => primary,
        Some(index) => fallback_chain[index].0,
    }
}

fn pick_covering_slot(
    character: char,
    current: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> Option<usize> {
    if (character as u32) <= 0x7F || covers(primary, character) {
        return None;
    }
    let current_id = slot_font_id(current, primary, fallback_chain);
    if covers(current_id, character) {
        return current;
    }
    for (index, (fallback_id, _)) in fallback_chain.iter().enumerate() {
        if covers(*fallback_id, character) {
            return Some(index);
        }
    }
    None
}

fn charmap_covers(loaded_fonts: &[LoadedFont], id: FontId, character: char) -> bool {
    loaded_fonts
        .get(id.0)
        .is_some_and(|loaded_font| loaded_font.font.as_swash().charmap().map(character) != 0)
}

fn charmap_covers_probe_or_system_text_sample(
    charmap: swash::Charmap<'_>,
    probe_character: Option<char>,
) -> bool {
    match probe_character {
        Some(character) => charmap.map(character) != 0,
        None => charmap_covers_system_text_sample(charmap),
    }
}

fn charmap_covers_system_text_sample(charmap: swash::Charmap<'_>) -> bool {
    SYSTEM_FALLBACK_COVERAGE_SAMPLE
        .iter()
        .any(|(character, _)| !character.is_ascii() && charmap.map(*character) != 0)
}

fn best_system_text_fallback_face(font_system: &FontSystem) -> Option<SystemFallbackFace> {
    font_system
        .db()
        .faces()
        .filter(|face| FontSourceSelection::SystemOnly.matches(&face.source))
        .filter(|face| face_allowed_for_text_fallback(&face.post_script_name, None))
        .filter_map(|face| {
            let score = system_text_coverage_score(font_system, face, None);
            let family = face.families.first()?.0.clone();
            (score > 0).then_some((score, normal_weight_distance(face.weight), family, face.id))
        })
        .max_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| right.2.cmp(&left.2))
        })
        .map(|(score, _, family, database_id)| SystemFallbackFace {
            database_id,
            family: SharedString::from(family),
            score,
        })
}

fn best_system_text_probe_fallback_face(
    font_system: &FontSystem,
    probe_character: char,
) -> Option<SystemFallbackFace> {
    font_system
        .db()
        .faces()
        .filter(|face| FontSourceSelection::SystemOnly.matches(&face.source))
        .filter(|face| {
            face_allowed_for_text_fallback(&face.post_script_name, Some(probe_character))
        })
        .filter_map(|face| {
            let score = system_text_coverage_score(font_system, face, Some(probe_character));
            let family = face.families.first()?.0.clone();
            (score > 0).then_some((score, normal_weight_distance(face.weight), family, face.id))
        })
        .max_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| right.2.cmp(&left.2))
        })
        .map(|(score, _, family, database_id)| SystemFallbackFace {
            database_id,
            family: SharedString::from(family),
            score,
        })
}

fn system_text_coverage_score(
    font_system: &FontSystem,
    face: &cosmic_text::fontdb::FaceInfo,
    probe_character: Option<char>,
) -> u32 {
    if !FontSourceSelection::SystemOnly.matches(&face.source)
        || !face_allowed_for_text_fallback(&face.post_script_name, probe_character)
    {
        return 0;
    }

    font_system
        .db()
        .with_face_data(face.id, |data, index| {
            let Some(font) = swash::FontRef::from_index(data, index as usize) else {
                return 0;
            };
            let charmap = font.charmap();
            if let Some(character) = probe_character {
                return if charmap.map(character) != 0 {
                    1_000
                        + SYSTEM_FALLBACK_COVERAGE_SAMPLE
                            .iter()
                            .filter_map(|(sample, weight)| {
                                (charmap.map(*sample) != 0).then_some(*weight)
                            })
                            .sum::<u32>()
                } else {
                    0
                };
            }
            let mut score = 0;
            let mut covers_non_ascii = false;
            for (character, weight) in SYSTEM_FALLBACK_COVERAGE_SAMPLE {
                if charmap.map(*character) != 0 {
                    score += *weight;
                    covers_non_ascii |= !character.is_ascii();
                }
            }
            if covers_non_ascii { score } else { 0 }
        })
        .unwrap_or(0)
}

fn normal_weight_distance(weight: Weight) -> u16 {
    weight.0.abs_diff(Weight::NORMAL.0)
}

fn face_allowed_for_text_fallback(postscript_name: &str, probe_character: Option<char>) -> bool {
    let probe_is_emoji = probe_character
        .map(|character| char_cluster_properties(character).contains_emoji)
        .unwrap_or(false);
    if check_is_known_emoji_font(postscript_name) {
        return probe_is_emoji;
    }
    !is_icon_font_name(postscript_name)
}

fn is_icon_font_name(postscript_name: &str) -> bool {
    let name = postscript_name.to_ascii_lowercase();
    name.contains("icon")
        || name.contains("symbol")
        || name.contains("emoji")
        || name.contains("codicon")
        || name.contains("fluent")
        || name.contains("material")
        || name.contains("awesome")
}

const SYSTEM_FALLBACK_COVERAGE_SAMPLE: &[(char, u32)] = &[
    ('A', 1),
    ('z', 1),
    ('0', 1),
    (' ', 1),
    ('-', 1),
    ('，', 2),
    ('。', 2),
    ('、', 2),
    ('图', 20),
    ('资', 20),
    ('源', 20),
    ('包', 20),
    ('概', 20),
    ('览', 20),
    ('导', 20),
    ('航', 20),
    ('復', 8),
    ('日', 8),
    ('本', 8),
    ('한', 8),
    ('글', 8),
    ('あ', 8),
    ('ア', 8),
    ('ا', 12),
    ('ع', 12),
    ('ב', 10),
    ('ש', 10),
    ('ह', 12),
    ('न', 12),
    ('ก', 10),
    ('ไ', 10),
    ('မ', 10),
    ('က', 10),
];

#[profiling::function]
fn rasterize_owned_image(
    image: SwashImage,
    params: &RenderGlyphParams,
    glyph_bounds: Bounds<DevicePixels>,
) -> Result<GlyphRasterization> {
    let bitmap_size = glyph_bounds.size;
    let bytes = if params.is_emoji {
        swash_image_to_polychrome_bitmap(image, bitmap_size)?
    } else if params.is_cjk {
        swash_image_to_stable_vertical_frame_mask(image, glyph_bounds)?
    } else {
        swash_image_to_monochrome_mask(image, bitmap_size)?
    };
    Ok(GlyphRasterization::Bitmap { size: bitmap_size, bytes })
}

fn swash_image_to_monochrome_mask(
    image: SwashImage,
    bitmap_size: Size<DevicePixels>,
) -> Result<Vec<u8>> {
    let pixel_count = glyph_pixel_count(bitmap_size)?;
    match image.content {
        SwashContent::Mask => {
            anyhow::ensure!(
                image.data.len() == pixel_count,
                "monochrome glyph mask has {} bytes for {} pixels",
                image.data.len(),
                pixel_count
            );
            Ok(image.data)
        }
        SwashContent::SubpixelMask => rgba_mask_to_alpha(image.data, pixel_count),
        SwashContent::Color => rgba_color_to_alpha(image.data, pixel_count),
    }
}

fn swash_image_to_stable_vertical_frame_mask(
    image: SwashImage,
    frame_bounds: Bounds<DevicePixels>,
) -> Result<Vec<u8>> {
    let glyph_bounds = swash_image_bounds(&image);
    let glyph_mask = swash_image_to_monochrome_mask(image, glyph_bounds.size)?;
    copy_mask_to_frame(glyph_mask, glyph_bounds, frame_bounds)
}

fn copy_mask_to_frame(
    source: Vec<u8>,
    source_bounds: Bounds<DevicePixels>,
    frame_bounds: Bounds<DevicePixels>,
) -> Result<Vec<u8>> {
    let source_width =
        usize::try_from(source_bounds.size.width.0).context("invalid source glyph bitmap width")?;
    let source_height = usize::try_from(source_bounds.size.height.0)
        .context("invalid source glyph bitmap height")?;
    let frame_width = usize::try_from(frame_bounds.size.width.0)
        .context("invalid stable vertical frame bitmap width")?;
    let frame_height = usize::try_from(frame_bounds.size.height.0)
        .context("invalid stable vertical frame bitmap height")?;
    let expected_source_len = source_width
        .checked_mul(source_height)
        .context("source glyph bitmap is too large")?;
    anyhow::ensure!(
        source.len() == expected_source_len,
        "source glyph mask has {} bytes for {} pixels",
        source.len(),
        expected_source_len
    );

    if source_bounds == frame_bounds {
        return Ok(source);
    }
    let frame_len = frame_width.checked_mul(frame_height)
        .context("stable vertical frame bitmap is too large")?;
    let offset_x = source_bounds.origin.x.0 - frame_bounds.origin.x.0;
    let offset_y = source_bounds.origin.y.0 - frame_bounds.origin.y.0;
    anyhow::ensure!(
        offset_x >= 0
            && offset_y >= 0
            && offset_x + source_width as i32 <= frame_width as i32
            && offset_y + source_height as i32 <= frame_height as i32,
        "stable vertical frame {:?} does not contain source glyph bounds {:?}",
        frame_bounds,
        source_bounds
    );

    let mut frame = vec![0; frame_len];
    // One contiguous copy per row, instead of per-pixel address arithmetic.
    // Bounds were validated before allocating the destination.
    for source_y in 0..source_height {
        let source_start = source_y * source_width;
        let target_start = (offset_y as usize + source_y) * frame_width + offset_x as usize;
        frame[target_start..target_start + source_width]
            .copy_from_slice(&source[source_start..source_start + source_width]);
    }

    Ok(frame)
}

fn swash_image_to_polychrome_bitmap(
    image: SwashImage,
    bitmap_size: Size<DevicePixels>,
) -> Result<Vec<u8>> {
    let pixel_count = glyph_pixel_count(bitmap_size)?;
    match image.content {
        SwashContent::Color => rgba_to_bgra(image.data, pixel_count),
        SwashContent::Mask => alpha_mask_to_bgra(image.data, pixel_count),
        SwashContent::SubpixelMask => {
            let alpha = rgba_mask_to_alpha(image.data, pixel_count)?;
            alpha_mask_to_bgra(alpha, pixel_count)
        }
    }
}

fn glyph_pixel_count(bitmap_size: Size<DevicePixels>) -> Result<usize> {
    let width = usize::try_from(bitmap_size.width.0).context("invalid glyph bitmap width")?;
    let height = usize::try_from(bitmap_size.height.0).context("invalid glyph bitmap height")?;
    width
        .checked_mul(height)
        .context("glyph bitmap is too large")
}

fn rgba_to_bgra(mut bytes: Vec<u8>, pixel_count: usize) -> Result<Vec<u8>> {
    ensure_rgba_len(bytes.len(), pixel_count, "color glyph bitmap")?;
    let len = bytes.len();
    crate::swap_rgba_to_bgra_rows(&mut bytes, len, 1);
    Ok(bytes)
}

fn rgba_color_to_alpha(bytes: Vec<u8>, pixel_count: usize) -> Result<Vec<u8>> {
    ensure_rgba_len(bytes.len(), pixel_count, "color glyph bitmap")?;
    Ok(bytes.chunks_exact(4).map(|pixel| pixel[3]).collect())
}

fn rgba_mask_to_alpha(bytes: Vec<u8>, pixel_count: usize) -> Result<Vec<u8>> {
    ensure_rgba_len(bytes.len(), pixel_count, "subpixel glyph mask")?;
    Ok(bytes
        .chunks_exact(4)
        .map(|pixel| pixel[0].max(pixel[1]).max(pixel[2]).max(pixel[3]))
        .collect())
}

fn alpha_mask_to_bgra(bytes: Vec<u8>, pixel_count: usize) -> Result<Vec<u8>> {
    anyhow::ensure!(
        bytes.len() == pixel_count,
        "glyph alpha mask has {} bytes for {} pixels",
        bytes.len(),
        pixel_count
    );
    let mut output = Vec::with_capacity(pixel_count.saturating_mul(4));
    for alpha in bytes {
        output.extend_from_slice(&[0, 0, 0, alpha]);
    }
    Ok(output)
}

fn ensure_rgba_len(actual_len: usize, pixel_count: usize, description: &str) -> Result<()> {
    let expected_len = pixel_count
        .checked_mul(4)
        .context("glyph bitmap is too large")?;
    anyhow::ensure!(
        actual_len == expected_len,
        "{description} has {actual_len} bytes for {pixel_count} pixels"
    );
    Ok(())
}

#[cfg(target_os = "windows")]
fn platform_font_name(_font_system: &FontSystem) -> String {
    let mut info = LOGFONTW::default();
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut info as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };

    if result.is_ok() {
        let font_name = String::from_utf16_lossy(&info.lfFaceName);
        let font_name = font_name.trim_matches(char::from(0)).trim();
        if !font_name.is_empty() {
            return font_name.to_owned();
        }
    }

    "Microsoft YaHei UI".to_owned()
}

#[cfg(target_os = "macos")]
fn platform_font_name(_font_system: &FontSystem) -> String {
    ".AppleSystemUIFont".to_owned()
}

#[cfg(target_os = "linux")]
fn platform_font_name(font_system: &FontSystem) -> String {
    if let Some(family) = linux_desktop_font_family(font_system) {
        return family;
    }

    font_system
        .db()
        .family_name(&Family::SansSerif)
        .trim()
        .to_owned()
}

#[cfg(target_os = "linux")]
fn linux_desktop_font_family(font_system: &FontSystem) -> Option<String> {
    if font_system.db().is_empty() {
        return None;
    }

    let description = linux_desktop_font_description()?;
    installed_family_from_font_description(font_system, &description)
}

#[cfg(target_os = "linux")]
fn linux_desktop_font_description() -> Option<String> {
    PREPARED_LINUX_SYSTEM_FONTS
        .get()
        .and_then(|prepared| prepared.desktop_font_description.clone())
}

#[cfg(target_os = "linux")]
fn query_linux_desktop_font_description() -> Option<String> {
    let desktops = [
        std::env::var_os("XDG_CURRENT_DESKTOP"),
        std::env::var_os("XDG_SESSION_DESKTOP"),
        std::env::var_os("DESKTOP_SESSION"),
    ]
    .into_iter()
    .flatten()
    .flat_map(|desktop| {
        desktop
            .to_string_lossy()
            .split(':')
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>()
    })
    .collect::<Vec<_>>();

    for desktop in desktops {
        let description = match desktop.as_str() {
            "gnome" | "ubuntu" | "unity" | "budgie" => {
                query_gsettings_font("org.gnome.desktop.interface", "font-name")
            }
            "cinnamon" | "x-cinnamon" => {
                query_gsettings_font("org.cinnamon.desktop.interface", "font-name")
            }
            "mate" => query_gsettings_font("org.mate.interface", "font-name"),
            "kde" | "plasma" => query_kde_font(),
            "xfce" => {
                query_command_font("xfconf-query", &["-c", "xsettings", "-p", "/Gtk/FontName"])
            }
            "pantheon" => query_gsettings_font("io.elementary.desktop.interface", "font-name"),
            "deepin" | "dde" => query_gsettings_font("com.deepin.dde.appearance", "font"),
            "ukui" => query_gsettings_font("org.ukui.style", "system-font"),
            _ => None,
        };
        if let Some(description) = description {
            return Some(description);
        }
    }

    None
}

#[cfg(target_os = "linux")]
fn query_gsettings_font(schema: &str, key: &str) -> Option<String> {
    query_command_font("gsettings", &["get", schema, key])
}

#[cfg(target_os = "linux")]
fn query_kde_font() -> Option<String> {
    query_command_font(
        "kreadconfig6",
        &[
            "--file",
            "kdeglobals",
            "--group",
            "General",
            "--key",
            "font",
        ],
    )
    .or_else(|| {
        query_command_font(
            "kreadconfig5",
            &[
                "--file",
                "kdeglobals",
                "--group",
                "General",
                "--key",
                "font",
            ],
        )
    })
}

#[cfg(target_os = "linux")]
fn query_command_font(command: &str, arguments: &[&str]) -> Option<String> {
    let output = std::process::Command::new(command)
        .args(arguments)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let output = String::from_utf8(output.stdout).ok()?;
    let output = output.trim();
    (!output.is_empty()).then(|| output.to_owned())
}

#[cfg(target_os = "linux")]
fn installed_family_from_font_description(
    font_system: &FontSystem,
    description: &str,
) -> Option<String> {
    matching_family_from_font_description(
        description,
        font_system
            .db()
            .faces()
            .filter_map(|face| face.families.first().map(|family| family.0.as_str())),
    )
}

#[cfg(target_os = "linux")]
fn matching_family_from_font_description<'a>(
    description: &str,
    families: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let description = description
        .trim()
        .trim_matches(|character| character == '\'' || character == '"');
    let description_lowercase = description.to_lowercase();

    families
        .filter(|family| {
            let family_lowercase = family.to_lowercase();
            description_lowercase == family_lowercase
                || description_lowercase
                    .strip_prefix(&family_lowercase)
                    .is_some_and(|suffix| {
                        suffix.starts_with(char::is_whitespace) || suffix.starts_with(',')
                    })
        })
        .max_by_key(|family| family.len())
        .map(str::to_owned)
}

#[cfg(target_os = "android")]
fn platform_font_name(_font_system: &FontSystem) -> String {
    "Roboto".to_owned()
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android")))]
fn platform_font_name(_font_system: &FontSystem) -> String {
    "IBM Plex Sans".to_owned()
}

fn startup_platform_font_name(font_system: &FontSystem) -> String {
    #[cfg(target_os = "linux")]
    {
        let generic = font_system.db().family_name(&Family::SansSerif).trim();
        if font_family_exists(font_system, generic) {
            return generic.to_owned();
        }
        for fallback in platform_font_fallbacks() {
            if font_family_exists(font_system, fallback) {
                return (*fallback).to_owned();
            }
        }
        return generic.to_owned();
    }

    #[cfg(not(target_os = "linux"))]
    {
        resolved_platform_font_name(font_system)
    }
}

#[cfg(target_os = "linux")]
fn prepare_linux_system_fonts() {
    PREPARED_LINUX_SYSTEM_FONTS.get_or_init(|| {
        let mut database = cosmic_text::fontdb::Database::new();
        database.load_system_fonts();
        PreparedLinuxSystemFonts {
            database,
            desktop_font_description: query_linux_desktop_font_description(),
        }
    });
}

fn resolved_platform_font_name(font_system: &FontSystem) -> String {
    let preferred = platform_font_name(font_system);
    if font_family_exists(font_system, &preferred) {
        return preferred;
    }

    for fallback in platform_font_fallbacks() {
        if font_family_exists(font_system, fallback) {
            return (*fallback).to_owned();
        }
    }

    preferred
}

fn font_family_exists(font_system: &FontSystem, family_name: &str) -> bool {
    font_system
        .db()
        .faces()
        .any(|face| face.families.iter().any(|family| family.0 == family_name))
}

fn minimal_startup_font_system() -> (FontSystem, bool) {
    #[cfg(target_os = "windows")]
    {
        let locale = String::from("en-US");
        let mut db = cosmic_text::fontdb::Database::new();
        for path in windows_startup_font_paths() {
            let _ = db.load_font_file(path);
        }
        return (FontSystem::new_with_locale_and_db(locale, db), false);
    }

    #[cfg(target_os = "linux")]
    {
        // Register one ubiquitous sans face so .SystemUIFont can shape the first frame without a
        // recursive system-font scan. The complete catalog is prepared on a separate background
        // database and published after launch.
        let locale = linux_font_locale();
        let mut database = cosmic_text::fontdb::Database::new();
        for path in linux_startup_latin_font_paths() {
            if database.load_font_file(path).is_ok() {
                break;
            }
        }
        let startup_family = database
            .faces()
            .find_map(|face| face.families.first().map(|family| family.0.clone()));
        if let Some(family) = startup_family {
            database.set_sans_serif_family(family);
        }
        // Keep Latin-only startup fast; for a non-English locale register the fontconfig
        // match as well, so the initial frame need not wait for the full font scan.
        if !locale.starts_with("en") {
            let language = linux_fontconfig_language(&locale);
            let pattern = format!("sans-serif:lang={language}:slant=roman");
            if let Some(path) = linux_fontconfig_face(&pattern) {
                load_linux_startup_font(&mut database, &path);
            }
        }
        // A TTC may contain every regional CJK face, and package paths vary by distro.
        // If the known fast paths miss, let the system resolve a covering font instead.
        if !linux_startup_cjk_font_paths()
            .iter()
            .any(|path| load_linux_startup_font(&mut database, PathBuf::from(path).as_path()))
            && let Some(path) = linux_fontconfig_face("sans-serif:lang=zh-cn:charset=4e2d:slant=roman")
        {
            load_linux_startup_font(&mut database, &path);
        }
        return (FontSystem::new_with_locale_and_db(locale, database), false);
    }

    #[cfg(target_os = "android")]
    {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_fonts_dir("/system/fonts");
        db.load_fonts_dir("/product/fonts");
        db.set_sans_serif_family("Roboto");
        let locale = std::env::var("LANG").unwrap_or_else(|_| "en-US".to_owned());
        (FontSystem::new_with_locale_and_db(locale, db), true)
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
    {
        let locale = std::env::var("LANG").unwrap_or_else(|_| "en-US".to_owned());
        let database = cosmic_text::fontdb::Database::new();
        (FontSystem::new_with_locale_and_db(locale, database), false)
    }
}

#[cfg(target_os = "linux")]
fn linux_font_locale() -> String {
    ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .flat_map(|value| value.split(':').map(str::to_owned).collect::<Vec<_>>())
        .find(|value| !value.trim().is_empty())
        .map_or_else(|| "en-US".to_owned(), |value| normalize_linux_font_locale(&value))
}

#[cfg(target_os = "linux")]
fn normalize_linux_font_locale(value: &str) -> String {
    let locale = value.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
    let lowercase = locale.to_ascii_lowercase();
    let mut parts = lowercase.split('-');
    match parts.next() {
        Some("ja") => "ja".to_owned(),
        Some("ko") => "ko".to_owned(),
        Some("zh") => {
            let subtags = parts.collect::<Vec<_>>();
            if subtags.iter().any(|tag| matches!(*tag, "hk" | "mo")) {
                "zh-HK".to_owned()
            } else if subtags.iter().any(|tag| matches!(*tag, "tw" | "hant")) {
                "zh-TW".to_owned()
            } else {
                "zh-CN".to_owned()
            }
        }
        Some("c" | "posix" | "") | None => "en-US".to_owned(),
        _ => locale,
    }
}

#[cfg(target_os = "linux")]
fn linux_fontconfig_language(locale: &str) -> &str {
    // Fontconfig's orthographies are generally keyed by language, not country (e.g. ar,
    // not ar-SA). Keep the Chinese regional tags, which have distinct orthographies.
    if locale.starts_with("zh-") {
        locale
    } else {
        locale.split('-').next().unwrap_or(locale)
    }
}

#[cfg(target_os = "linux")]
fn linux_fontconfig_face(pattern: &str) -> Option<PathBuf> {
    query_command_font("fc-match", &["--format", "%{file}", pattern])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

#[cfg(target_os = "linux")]
fn load_linux_startup_font(database: &mut cosmic_text::fontdb::Database, path: &std::path::Path) -> bool {
    if database.faces().any(|face| match &face.source {
        Source::File(existing) | Source::SharedFile(existing, _) => existing == path,
        Source::Binary(_) => false,
    }) {
        return true;
    }

    let before = database.len();
    database.load_font_file(path).is_ok() && database.len() > before
}

#[cfg(target_os = "linux")]
fn linux_startup_latin_font_paths() -> &'static [&'static str] {
    &[
        "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/TTF/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
        "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
    ]
}

#[cfg(target_os = "linux")]
fn linux_startup_cjk_font_paths() -> &'static [&'static str] {
    &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk-vf-fonts/NotoSansCJK-VF.ttc",
        "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc",
    ]
}

#[cfg(target_os = "windows")]
fn platform_font_fallbacks() -> &'static [&'static str] {
    &["Segoe UI", "Arial", "Microsoft YaHei UI", "Microsoft YaHei"]
}

#[cfg(target_os = "windows")]
fn windows_startup_font_paths() -> &'static [&'static str] {
    &[
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\segoeuib.ttf",
        "C:\\Windows\\Fonts\\segoeuii.ttf",
        "C:\\Windows\\Fonts\\segoeuiz.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "C:\\Windows\\Fonts\\arialbd.ttf",
        "C:\\Windows\\Fonts\\ariali.ttf",
        "C:\\Windows\\Fonts\\arialbi.ttf",
    ]
}

#[cfg(target_os = "windows")]
fn windows_targeted_fallback_font_paths() -> &'static [&'static str] {
    &[
        "C:\\Windows\\Fonts\\seguiemj.ttf",
        "C:\\Windows\\Fonts\\seguisym.ttf",
        "C:\\Windows\\Fonts\\tahoma.ttf",
        "C:\\Windows\\Fonts\\tahomabd.ttf",
        "C:\\Windows\\Fonts\\nirmala.ttf",
        "C:\\Windows\\Fonts\\nirmalab.ttf",
        "C:\\Windows\\Fonts\\nirmalas.ttf",
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simsun.ttc",
        "C:\\Windows\\Fonts\\msjh.ttc",
        "C:\\Windows\\Fonts\\mingliu.ttc",
        "C:\\Windows\\Fonts\\meiryo.ttc",
        "C:\\Windows\\Fonts\\msgothic.ttc",
        "C:\\Windows\\Fonts\\malgun.ttf",
    ]
}

#[cfg(target_os = "macos")]
fn platform_font_fallbacks() -> &'static [&'static str] {
    &[".AppleSystemUIFont", "Helvetica Neue", "Arial"]
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_font_fallbacks() -> &'static [&'static str] {
    &[
        "IBM Plex Sans",
        "Noto Sans",
        "Adwaita Sans",
        "Cantarell",
        "DejaVu Sans",
        "Arial",
    ]
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;

    #[test]
    fn desktop_font_alias_respects_style_with_italic_face_first() {
        // Duplicate only metadata: this test checks which face is selected, not its outlines.
        let mut fixture = cosmic_text::fontdb::Database::new();
        fixture.load_font_data(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../vendor/sctk-adwaita/src/title/Cantarell-Regular.ttf"
            ))
            .to_vec(),
        );
        let source = fixture.faces().next().unwrap().clone();
        let family = "GPUI desktop style fixture";
        let text_system = CosmicTextSystem::new();
        {
            let mut state = text_system.state.write();
            state.platform_font_family = family.into();
            state.system_fonts_loaded = true;
            for style in [FontDbStyle::Italic, FontDbStyle::Normal] {
                let mut face = source.clone();
                face.id = cosmic_text::fontdb::ID::dummy();
                face.families[0].0 = family.into();
                face.style = style;
                face.weight = Weight::MEDIUM;
                state.font_system.db_mut().push_face_info(face);
            }
        }
        for style in [FontStyle::Normal, FontStyle::Italic, FontStyle::Normal] {
            let mut descriptor = crate::font(".SystemUIFont");
            descriptor.style = style;
            descriptor.weight = FontWeight::MEDIUM;
            let id = text_system.font_id(&descriptor).unwrap();
            let state = text_system.state.read();
            let face = state
                .font_system
                .db()
                .face(state.loaded_font(id).font.id())
                .unwrap();
            assert_eq!(face.style, FontDbStyle::from(style));
            assert_eq!(face.weight, Weight::MEDIUM);
        }
    }

    #[test]
    fn font_locale_matches_native_script_fallback_keys() {
        for (input, expected) in [
            ("ja_JP.UTF-8", "ja"),
            ("ko_KR.UTF-8", "ko"),
            ("zh_CN.UTF-8", "zh-CN"),
            ("zh_TW.UTF-8", "zh-TW"),
            ("zh_HK.UTF-8", "zh-HK"),
            ("zh-Hant", "zh-TW"),
            ("zh-Hant-HK", "zh-HK"),
            ("ar_SA.UTF-8", "ar-SA"),
            ("C.UTF-8", "en-US"),
        ] {
            assert_eq!(normalize_linux_font_locale(input), expected);
        }
        assert_eq!(linux_fontconfig_language("ar-SA"), "ar");
        assert_eq!(linux_fontconfig_language("hi-IN"), "hi");
        assert_eq!(linux_fontconfig_language("zh-HK"), "zh-HK");
    }

    #[test]
    fn native_script_fallback_uses_regional_cjk_when_available() {
        let (startup, _) = minimal_startup_font_system();
        let (_, mut database) = startup.into_locale_and_db();
        let Some(path) = linux_fontconfig_face("sans-serif:lang=ja:charset=304b:slant=roman") else {
            return;
        };
        load_linux_startup_font(&mut database, &path);

        // Test the actual installed regional font if available; no mandatory font dependency
        // on other distributions or CI. Native fallback must not substitute a fixed HK face.
        if !database.faces().any(|face| {
            face.families.iter().any(|family| family.0 == "Noto Sans CJK JP")
        }) {
            return;
        }
        let family = database.family_name(&Family::SansSerif).to_owned();
        let text_system = CosmicTextSystem::new();
        {
            let mut state = text_system.state.write();
            state.font_system = FontSystem::new_with_locale_and_db("ja".into(), database);
            state.platform_font_family = family.into();
            state.system_fonts_loaded = true;
        }
        let font_id = text_system.font_id(&crate::font(".SystemUIFont")).unwrap();
        let text = "日本語かなカナ";
        let layout = text_system.layout_line(
            text,
            crate::px(24.0),
            &[FontRun { len: text.len(), font_id }],
        );
        let state = text_system.state.read();
        assert!(!layout.runs.is_empty());
        for run in layout.runs {
            let face = state.font_system.db().face(state.loaded_font(run.font_id).font.id()).unwrap();
            assert!(face.families.iter().any(|family| family.0 == "Noto Sans CJK JP"),
                "Japanese text shaped with {}", face.post_script_name);
            assert!(run.glyphs.iter().all(|glyph| glyph.id.native_id() != 0));
        }
    }

    #[test]
    fn installed_cjk_font_is_available_before_full_catalog_publication() {
        let Some(path) = linux_fontconfig_face("sans-serif:lang=zh-cn:charset=4e2d:slant=roman") else {
            return;
        };
        let mut fixture = cosmic_text::fontdb::Database::new();
        if !load_linux_startup_font(&mut fixture, &path) {
            return;
        }
        let covers = |database: &cosmic_text::fontdb::Database| {
            database.faces().any(|face| {
                database
                    .with_face_data(face.id, |data, index| {
                        swash::FontRef::from_index(data, index as usize)
                            .is_some_and(|font| font.charmap().map('中') != 0)
                    })
                    .unwrap_or(false)
            })
        };
        if !covers(&fixture) {
            return; // The host has no installed CJK font.
        }
        let (font_system, loaded) = minimal_startup_font_system();
        assert!(!loaded);
        assert!(covers(font_system.db()));
    }

    #[test]
    fn startup_platform_font_uses_loaded_generic_without_desktop_probe() {
        let mut database = cosmic_text::fontdb::Database::new();
        // Use a checked-in font fixture rather than an untracked local MiSans
        // asset. CI must be able to compile this test from a clean checkout.
        database.load_font_data(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../vendor/sctk-adwaita/src/title/Cantarell-Regular.ttf"
            ))
            .to_vec(),
        );
        database.set_sans_serif_family("Cantarell");
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), database);

        assert_eq!(startup_platform_font_name(&font_system), "Cantarell");
    }

    #[test]
    fn platform_font_prefers_configured_sans_serif_family() {
        let mut database = cosmic_text::fontdb::Database::new();
        database.set_sans_serif_family("User Preferred Sans");
        let font_system = FontSystem::new_with_locale_and_db("en-US".to_owned(), database);

        assert_eq!(platform_font_name(&font_system), "User Preferred Sans");
        assert_eq!(
            resolved_platform_font_name(&font_system),
            "User Preferred Sans"
        );
    }

    #[test]
    fn desktop_font_description_prefers_longest_installed_family() {
        assert_eq!(
            matching_family_from_font_description(
                "'Maple Mono NF CN Medium 11'",
                ["Maple Mono", "Maple Mono NF CN", "Noto Sans"].into_iter(),
            ),
            Some("Maple Mono NF CN".to_owned())
        );
    }

    #[test]
    fn active_desktop_font_precedes_fontconfig_default() {
        let text_system = CosmicTextSystem::new();
        let mut state = text_system.state.write();
        state.ensure_system_fonts_loaded();
        let Some(expected_family) = linux_desktop_font_family(&state.font_system) else {
            return;
        };

        assert_eq!(state.platform_font_family.as_ref(), expected_family);
    }

    #[test]
    fn custom_font_does_not_replace_system_default_mapping() {
        let text_system = CosmicTextSystem::new();
        let mut state = text_system.state.write();
        state.ensure_system_fonts_loaded();
        let expected_system_family = resolved_platform_font_name(&state.font_system);

        state.set_application_font_family("Application Custom Font".into());
        state.set_application_font_family(".SystemUIFont".into());

        assert_eq!(state.platform_font_family.as_ref(), expected_system_family);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use std::hash::{Hash, Hasher};

    use super::*;
    use crate::{FontWeight, Point, RenderGlyphParams, font, px};

    fn use_segoe_ui_as_platform_font(text_system: &CosmicTextSystem) {
        let mut state = text_system.state.write();
        state.platform_font_family = "Segoe UI".into();
        state.font_system.db_mut().set_sans_serif_family("Segoe UI");
        state.font_ids_by_family_cache.clear();
        state.loaded_fonts.clear();
        state.system_coverage_fallback_face = None;
        state.system_coverage_fallback_computed = false;
    }

    fn system_font_covers_character(state: &CosmicTextSystemState, character: char) -> bool {
        state.font_system.db().faces().any(|face| {
            FontSourceSelection::SystemOnly.matches(&face.source)
                && state
                    .font_system
                    .db()
                    .with_face_data(face.id, |data, index| {
                        swash::FontRef::from_index(data, index as usize)
                            .is_some_and(|font| font.charmap().map(character) != 0)
                    })
                    .unwrap_or(false)
        })
    }

    #[test]
    fn cjk_layout_uses_common_horizontal_baseline() {
        let text_system = CosmicTextSystem::new();
        let text = "\u{6a21}\u{5757}\u{8d44}\u{6e90}\u{5730}\u{56fe}\u{622a}\u{56fe}";

        for weight in [FontWeight::NORMAL, FontWeight::SEMIBOLD, FontWeight::BOLD] {
            let mut font = font(".SystemUIFont");
            font.weight = weight;
            let font_id = text_system.font_id(&font).expect("system font loads");
            for font_size in [px(12.), px(18.), px(36.)] {
                let layout = text_system.layout_line(
                    text,
                    font_size,
                    &[FontRun {
                        len: text.len(),
                        font_id,
                    }],
                );
                let mut glyph_count = 0;
                let mut baseline = None;

                for run in &layout.runs {
                    for glyph in &run.glyphs {
                        glyph_count += 1;
                        let glyph_baseline = glyph.position.y + glyph.render_offset.y;
                        let expected_baseline = match baseline {
                            Some(expected_baseline) => expected_baseline,
                            None => *baseline.insert(glyph_baseline),
                        };
                        assert_eq!(
                            glyph_baseline, expected_baseline,
                            "glyph {:?} drifted from the common baseline at size {:?} and weight {:?}",
                            glyph.id, font_size, weight
                        );
                        assert_eq!(
                            glyph.render_offset,
                            Point::default(),
                            "glyph {:?} used an unexpected render offset at size {:?} and weight {:?}",
                            glyph.id,
                            font_size,
                            weight
                        );
                    }
                }

                assert!(glyph_count > 0);
            }
        }
    }

    #[test]
    fn cjk_glyphs_have_non_empty_raster_bounds_at_larger_sizes() {
        let text_system = CosmicTextSystem::new();
        let text = "\u{4e2d}\u{6587}\u{5b57}\u{5f62}\u{6e32}\u{67d3}";

        for weight in [FontWeight::NORMAL, FontWeight::SEMIBOLD, FontWeight::BOLD] {
            let mut font = font(".SystemUIFont");
            font.weight = weight;
            let font_id = text_system.font_id(&font).expect("system font loads");
            let runs = [FontRun {
                len: text.len(),
                font_id,
            }];

            for font_size in [px(12.), px(18.), px(36.), px(48.)] {
                let layout = text_system.layout_line(text, font_size, &runs);
                let mut visible_glyph_count = 0;

                for run in &layout.runs {
                    for glyph in &run.glyphs {
                        if glyph.is_emoji {
                            continue;
                        }

                        visible_glyph_count += 1;
                        let params = RenderGlyphParams {
                            font_id: run.font_id,
                            glyph_id: glyph.id,
                            font_size: glyph.font_size,
                            subpixel_variant: Point::default(),
                            scale_factor: 1.0,
                            grayscale_antialiasing: true,
                            is_emoji: false,
                            is_cjk: glyph.is_cjk,
                        };
                        let bounds = text_system
                            .glyph_raster_bounds(&params)
                            .expect("glyph raster bounds");

                        assert!(
                            bounds.size.width.0 > 0 && bounds.size.height.0 > 0,
                            "empty raster bounds for glyph {:?} at size {:?} and weight {:?}",
                            glyph.id,
                            font_size,
                            weight
                        );
                    }
                }

                assert!(visible_glyph_count > 0);
            }
        }
    }

    #[test]
    fn cjk_glyphs_use_common_vertical_raster_frame() {
        let text_system = CosmicTextSystem::new();
        let text = "\u{56fe}\u{8d44}\u{6e90}\u{5305}\u{6982}\u{89c8}\u{5bfc}\u{822a}";

        for weight in [FontWeight::NORMAL, FontWeight::SEMIBOLD, FontWeight::BOLD] {
            let mut font = font(".SystemUIFont");
            font.weight = weight;
            let font_id = text_system.font_id(&font).expect("system font loads");
            let runs = [FontRun {
                len: text.len(),
                font_id,
            }];

            for font_size in [px(12.), px(13.), px(18.)] {
                let layout = text_system.layout_line(text, font_size, &runs);
                let mut expected_origin_y = None;
                let mut expected_height = None;
                let mut glyph_count = 0;

                for run in &layout.runs {
                    for glyph in &run.glyphs {
                        assert!(
                            glyph.is_cjk,
                            "test glyph should use stable vertical raster frame"
                        );
                        glyph_count += 1;
                        let params = RenderGlyphParams {
                            font_id: run.font_id,
                            glyph_id: glyph.id,
                            font_size: glyph.font_size,
                            subpixel_variant: Point::default(),
                            scale_factor: 1.0,
                            grayscale_antialiasing: true,
                            is_emoji: false,
                            is_cjk: true,
                        };
                        let bounds = text_system
                            .glyph_raster_bounds(&params)
                            .expect("glyph raster bounds");
                        let origin_y = match expected_origin_y {
                            Some(origin_y) => origin_y,
                            None => *expected_origin_y.insert(bounds.origin.y),
                        };
                        let height = match expected_height {
                            Some(height) => height,
                            None => *expected_height.insert(bounds.size.height),
                        };

                        assert_eq!(
                            bounds.origin.y, origin_y,
                            "glyph {:?} used an unstable raster origin at size {:?} and weight {:?}",
                            glyph.id, font_size, weight
                        );
                        assert_eq!(
                            bounds.size.height, height,
                            "glyph {:?} used an unstable raster height at size {:?} and weight {:?}",
                            glyph.id, font_size, weight
                        );
                    }
                }

                assert!(glyph_count > 0);
            }
        }
    }

    #[test]
    fn cjk_stable_frame_contains_exact_swash_bounds() {
        let text_system = CosmicTextSystem::new();
        let text = "\u{56fe}\u{8d44}\u{6e90}\u{5305}\u{6982}\u{89c8}\u{5bfc}\u{822a}";
        let font_id = text_system
            .font_id(&font(".SystemUIFont"))
            .expect("system font loads");
        let layout = text_system.layout_line(
            text,
            px(13.),
            &[FontRun {
                len: text.len(),
                font_id,
            }],
        );

        for run in &layout.runs {
            for glyph in &run.glyphs {
                let cjk_params = RenderGlyphParams {
                    font_id: run.font_id,
                    glyph_id: glyph.id,
                    font_size: glyph.font_size,
                    subpixel_variant: Point::default(),
                    scale_factor: 1.0,
                    grayscale_antialiasing: true,
                    is_emoji: false,
                    is_cjk: true,
                };
                let exact_params = RenderGlyphParams {
                    is_cjk: false,
                    ..cjk_params.clone()
                };
                let exact_bounds = text_system
                    .glyph_raster_bounds(&exact_params)
                    .expect("exact glyph raster bounds");
                let frame_bounds = text_system
                    .glyph_raster_bounds(&cjk_params)
                    .expect("stable frame raster bounds");

                assert!(
                    frame_bounds.origin.y.0 <= exact_bounds.origin.y.0
                        && frame_bounds.origin.y.0 + frame_bounds.size.height.0
                            >= exact_bounds.origin.y.0 + exact_bounds.size.height.0,
                    "stable frame {:?} clipped exact glyph bounds {:?}",
                    frame_bounds,
                    exact_bounds
                );
                assert_eq!(
                    frame_bounds.origin.x, exact_bounds.origin.x,
                    "stable frame should keep the exact glyph x origin to avoid widening the sample region"
                );
                assert_eq!(
                    frame_bounds.size.width, exact_bounds.size.width,
                    "stable frame should keep the exact glyph width to avoid horizontal halo"
                );
            }
        }
    }

    #[test]
    fn cjk_raster_key_is_distinct_from_non_cjk_key() {
        let mut non_cjk = RenderGlyphParams {
            font_id: FontId(0),
            glyph_id: GlyphId(42),
            font_size: px(13.),
            subpixel_variant: Point::default(),
            scale_factor: 1.0,
            grayscale_antialiasing: true,
            is_emoji: false,
            is_cjk: false,
        };
        let cjk = {
            non_cjk.is_cjk = true;
            non_cjk.clone()
        };
        non_cjk.is_cjk = false;

        assert_ne!(non_cjk, cjk);
        let mut non_cjk_hasher = std::collections::hash_map::DefaultHasher::new();
        let mut cjk_hasher = std::collections::hash_map::DefaultHasher::new();
        non_cjk.hash(&mut non_cjk_hasher);
        cjk.hash(&mut cjk_hasher);
        assert_ne!(non_cjk_hasher.finish(), cjk_hasher.finish());
    }

    #[test]
    fn run_spans_use_primary_when_primary_covers_cjk() {
        let primary = FontId(0);
        let fallbacks = [(FontId(1), SharedString::from("Fallback"))];
        let covers = |font_id: FontId, character: char| {
            font_id == primary || (font_id == FontId(1) && character == '\u{56fe}')
        };

        let spans = compute_run_spans(
            "\u{56fe}",
            0,
            "\u{56fe}".len(),
            primary,
            &fallbacks,
            &covers,
        );

        assert_eq!(
            spans.as_slice(),
            &[RunSpan {
                start: 0,
                end: "\u{56fe}".len(),
                slot: None,
                font_id: primary,
            }]
        );
    }

    #[test]
    fn run_spans_move_cjk_to_configured_fallback() {
        let primary = FontId(0);
        let fallback = FontId(1);
        let fallbacks = [(fallback, SharedString::from("Fallback"))];
        let text = "abc\u{56fe}\u{8d44}def";
        let covers = |font_id: FontId, character: char| {
            font_id == primary && character.is_ascii()
                || font_id == fallback && !character.is_ascii()
        };

        let spans = compute_run_spans(text, 0, text.len(), primary, &fallbacks, &covers);

        assert_eq!(
            spans.as_slice(),
            &[
                RunSpan {
                    start: 0,
                    end: 3,
                    slot: None,
                    font_id: primary,
                },
                RunSpan {
                    start: 3,
                    end: 9,
                    slot: Some(0),
                    font_id: fallback,
                },
                RunSpan {
                    start: 9,
                    end: 12,
                    slot: None,
                    font_id: primary,
                },
            ]
        );
    }

    #[test]
    fn run_spans_keep_combining_marks_with_base() {
        let primary = FontId(0);
        let fallback = FontId(1);
        let fallbacks = [(fallback, SharedString::from("Fallback"))];
        let text = "\u{00e9}\u{0301}";
        let covers =
            |font_id: FontId, character: char| font_id == fallback && character == '\u{00e9}';

        let spans = compute_run_spans(text, 0, text.len(), primary, &fallbacks, &covers);

        assert_eq!(
            spans.as_slice(),
            &[RunSpan {
                start: 0,
                end: text.len(),
                slot: Some(0),
                font_id: fallback,
            }]
        );
    }

    #[test]
    fn run_spans_keep_emoji_zwj_sequence_together() {
        let primary = FontId(0);
        let fallback = FontId(1);
        let fallbacks = [(fallback, SharedString::from("Emoji"))];
        let text = "\u{1f469}\u{200d}\u{1f4bb}";
        let covers =
            |font_id: FontId, character: char| font_id == fallback && character == '\u{1f469}';

        let spans = compute_run_spans(text, 0, text.len(), primary, &fallbacks, &covers);

        assert_eq!(
            spans.as_slice(),
            &[RunSpan {
                start: 0,
                end: text.len(),
                slot: Some(0),
                font_id: fallback,
            }]
        );
    }

    #[test]
    fn layout_line_uses_configured_fallback_for_cjk_when_primary_lacks_coverage() {
        let text_system = CosmicTextSystem::new();
        let mut primary = font("Segoe UI");
        primary.fallbacks = Some(FontFallbacks::from_fonts(vec!["Microsoft YaHei UI".into()]));
        let fallback = font("Microsoft YaHei UI");
        let primary_id = text_system.font_id(&primary).expect("primary font loads");
        let fallback_id = text_system.font_id(&fallback).expect("fallback font loads");

        if text_system.glyph_for_char(primary_id, '\u{56fe}').is_some()
            || text_system
                .glyph_for_char(fallback_id, '\u{56fe}')
                .is_none()
        {
            return;
        }

        let text = "A\u{56fe}B";
        let layout = text_system.layout_line(
            text,
            px(13.),
            &[FontRun {
                len: text.len(),
                font_id: primary_id,
            }],
        );

        assert!(
            layout.runs.iter().any(|run| run.font_id == fallback_id),
            "configured fallback was not used for CJK text"
        );
    }

    #[test]
    fn explicit_user_fallbacks_override_system_global_fallback() {
        let text_system = CosmicTextSystem::new();
        let mut primary = font("Segoe UI");
        primary.fallbacks = Some(FontFallbacks::from_fonts(vec!["Microsoft YaHei UI".into()]));
        let primary_id = text_system.font_id(&primary).expect("primary font loads");
        let fallback_id = text_system
            .font_id(&font("Microsoft YaHei UI"))
            .expect("fallback font loads");

        let state = text_system.state.read();
        let loaded = state.loaded_font(primary_id);
        if loaded.font.as_swash().charmap().map('图') != 0 {
            return;
        }

        assert_eq!(
            loaded.user_fallback_chain.as_ref(),
            &[(fallback_id, SharedString::from("Microsoft YaHei UI"))]
        );
    }

    #[test]
    fn platform_ui_font_is_preferred_for_missing_cjk_when_it_covers_text() {
        let text_system = CosmicTextSystem::new();
        let primary_id = text_system
            .font_id(&font("Segoe UI"))
            .expect("primary font loads");
        let platform_id = text_system
            .font_id(&font(".SystemUIFont"))
            .expect("platform UI font loads");

        let state = text_system.state.read();
        if state
            .loaded_font(primary_id)
            .font
            .as_swash()
            .charmap()
            .map('图')
            != 0
            || state
                .loaded_font(platform_id)
                .font
                .as_swash()
                .charmap()
                .map('图')
                == 0
        {
            return;
        }

        let loaded = state.loaded_font(primary_id);
        assert_eq!(
            loaded
                .user_fallback_chain
                .first()
                .map(|(font_id, _)| *font_id),
            Some(platform_id)
        );
    }

    #[test]
    fn coverage_scored_system_fallback_is_used_when_platform_ui_font_does_not_cover_text() {
        let text_system = CosmicTextSystem::new();
        use_segoe_ui_as_platform_font(&text_system);

        let primary_id = text_system
            .font_id(&font("Segoe UI"))
            .expect("primary font loads");
        if text_system
            .state
            .read()
            .loaded_font(primary_id)
            .font
            .as_swash()
            .charmap()
            .map('图')
            != 0
        {
            return;
        }
        assert!(
            !text_system.state.read().system_fonts_loaded,
            "minimal startup should not eagerly scan all system fonts"
        );

        text_system.layout_line(
            "图",
            px(14.),
            &[FontRun {
                len: "图".len(),
                font_id: primary_id,
            }],
        );

        let state = text_system.state.read();
        assert!(
            !state.system_fonts_loaded,
            "targeted fallback should not scan the complete system font catalog"
        );
        if !system_font_covers_character(&state, '图') {
            return;
        }

        let loaded = state.loaded_font(primary_id);
        let chain_debug = loaded
            .user_fallback_chain
            .iter()
            .map(|(font_id, family)| {
                let supports = state
                    .loaded_font(*font_id)
                    .font
                    .as_swash()
                    .charmap()
                    .map('图')
                    != 0;
                format!("{family}:{font_id:?}:supports_图={supports}")
            })
            .collect::<Vec<_>>();
        assert!(
            loaded.user_fallback_chain.iter().any(|(font_id, _)| state
                .loaded_font(*font_id)
                .font
                .as_swash()
                .charmap()
                .map('图')
                != 0),
            "installed fallback fonts did not produce a capable fallback chain; chain={:?}",
            chain_debug
        );
    }

    #[test]
    fn ascii_layout_keeps_full_system_font_scan_deferred() {
        let text_system = CosmicTextSystem::new();
        use_segoe_ui_as_platform_font(&text_system);
        let primary_id = text_system
            .font_id(&font("Segoe UI"))
            .expect("primary font loads");

        text_system.layout_line(
            "ASCII only",
            px(14.),
            &[FontRun {
                len: "ASCII only".len(),
                font_id: primary_id,
            }],
        );

        assert!(
            !text_system.state.read().system_fonts_loaded,
            "ASCII layout should preserve lazy system font loading"
        );
    }

    #[test]
    fn automatic_system_fallback_returns_single_system_font() {
        let text_system = CosmicTextSystem::new();
        let primary_id = text_system
            .font_id(&font("Segoe UI"))
            .expect("primary font loads");
        let state = text_system.state.read();
        let loaded = state.loaded_font(primary_id);

        assert!(
            loaded.user_fallback_chain.len() <= 1,
            "automatic fallback should use a single unified system font, got {:?}",
            loaded
                .user_fallback_chain
                .iter()
                .map(|(_, family)| family.to_string())
                .collect::<Vec<_>>()
        );
        for (font_id, _) in loaded.user_fallback_chain.iter() {
            let database_id = state.loaded_font(*font_id).font.id();
            let Some(face) = state.font_system.db().face(database_id) else {
                continue;
            };
            assert!(
                FontSourceSelection::SystemOnly.matches(&face.source),
                "automatic fallback must not use embedded application fonts"
            );
        }
    }

    #[test]
    fn automatic_system_fallback_ignores_embedded_fonts() {
        let mut font_system = FontSystem::new();
        font_system.db_mut().load_font_data(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../assets/fonts/MiSans/MiSans-Medium.ttf"
            ))
            .to_vec(),
        );

        assert_ne!(
            best_system_text_fallback_face(&font_system)
                .as_ref()
                .map(|face| face.family.as_ref()),
            Some("MiSans"),
            "embedded font was selected as GPUI automatic system fallback"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn startup_font_system_keeps_full_catalog_deferred() {
        let (font_system, system_fonts_loaded) = minimal_startup_font_system();

        assert!(!system_fonts_loaded);
        #[cfg(target_os = "linux")]
        assert!(
            font_system.db().faces().count() <= 64,
            "startup must stay bounded to targeted Latin/CJK font files"
        );
        #[cfg(not(target_os = "linux"))]
        assert_eq!(font_system.db().faces().count(), 0);
    }

    #[test]
    fn glyphs_keep_exact_swash_bounds() {
        let text_system = CosmicTextSystem::new();
        let font_id = text_system
            .font_id(&font(".SystemUIFont"))
            .expect("system font loads");
        let layout = text_system.layout_line(
            "A",
            px(13.),
            &[FontRun {
                len: "A".len(),
                font_id,
            }],
        );
        let run = layout.runs.first().expect("text shapes into a run");
        let glyph = run.glyphs.first().expect("text shapes into a glyph");
        let params = RenderGlyphParams {
            font_id: run.font_id,
            glyph_id: glyph.id,
            font_size: glyph.font_size,
            subpixel_variant: Point::default(),
            scale_factor: 1.0,
            grayscale_antialiasing: true,
            is_emoji: false,
            is_cjk: glyph.is_cjk,
        };
        let mut state = text_system.state.write();
        let key = state.glyph_cache_key(&params);
        let image = cosmic_text::SwashCache::new()
            .get_image_uncached(&mut state.font_system, key)
            .expect("reference glyph image");
        drop(state);
        let exact_bounds = swash_image_bounds(&image);
        let actual = text_system.with_raster(TextOperation::Rasterize, &params, |raster, font| {
            raster.image(font).expect("direct glyph image")
        });
        assert_eq!(actual.content, image.content);
        assert_eq!(swash_image_bounds(&actual), exact_bounds);
        assert_eq!(actual.data, image.data);

        assert_eq!(
            text_system.glyph_raster_bounds(&params).expect("glyph raster bounds"),
            exact_bounds
        );
    }

    #[test]
    fn text_metrics_record_calls_after_state_lock_release() {
        use crate::{TextBackend, TextOperation};

        let text_system = CosmicTextSystem::new();
        let calls_before = crate::diagnostics::text::snapshot()
            .iter()
            .filter(|row| {
                row.backend == TextBackend::Cosmic && row.operation == TextOperation::Shape
            })
            .map(|row| row.calls)
            .sum::<u64>();
        let guard = text_system.state.write();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (completed_tx, completed_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                started_tx.send(()).expect("start observer");
                text_system.with_state(TextOperation::Shape, |_| ());
                completed_tx.send(()).expect("completion observer");
            });
            started_rx.recv().expect("worker started");
            assert!(completed_rx.try_recv().is_err());
            drop(guard);
            completed_rx
                .recv()
                .expect("worker completes after lock release");
        });
        assert!(text_system.state.try_write().is_some());
        let row = crate::diagnostics::text::snapshot()
            .into_iter()
            .find(|row| row.backend == TextBackend::Cosmic && row.operation == TextOperation::Shape)
            .expect("observed operation");
        assert!(row.calls > calls_before);
        assert!(row.lock_wait.sample_count > 0);
    }

    #[test]
    fn swash_color_bitmap_converts_to_bgra_for_polychrome_glyphs() {
        let image = SwashImage {
            content: SwashContent::Color,
            data: vec![10, 20, 30, 40, 50, 60, 70, 80],
            ..Default::default()
        };

        let bytes =
            swash_image_to_polychrome_bitmap(image, Size::new(DevicePixels(2), DevicePixels(1)))
                .expect("color bitmap converts");

        assert_eq!(bytes, vec![30, 20, 10, 40, 70, 60, 50, 80]);
    }

    #[test]
    fn swash_color_bitmap_uses_alpha_for_monochrome_glyphs() {
        let image = SwashImage {
            content: SwashContent::Color,
            data: vec![10, 20, 30, 40, 50, 60, 70, 80],
            ..Default::default()
        };

        let bytes =
            swash_image_to_monochrome_mask(image, Size::new(DevicePixels(2), DevicePixels(1)))
                .expect("color bitmap alpha extracts");

        assert_eq!(bytes, vec![40, 80]);
    }

    #[test]
    fn copy_mask_to_frame_keeps_padding_alpha_zero() {
        let source = vec![10, 20, 30, 40];
        let source_bounds = Bounds {
            origin: point(DevicePixels(3), DevicePixels(-6)),
            size: size(DevicePixels(2), DevicePixels(2)),
        };
        let frame_bounds = Bounds {
            origin: point(DevicePixels(3), DevicePixels(-7)),
            size: size(DevicePixels(2), DevicePixels(4)),
        };

        let frame =
            copy_mask_to_frame(source, source_bounds, frame_bounds).expect("frame copy succeeds");

        assert_eq!(frame, vec![0, 0, 10, 20, 30, 40, 0, 0]);
    }
}


#[cfg(test)]
mod owned_raster_tests {
    use super::*;

    fn glyph_key(glyph: u16) -> CacheKey {
        CacheKey::new(
            cosmic_text::fontdb::ID::dummy(),
            glyph,
            16.0,
            (0.0, 0.0),
            Weight::NORMAL,
            CacheKeyFlags::empty(),
        )
        .0
    }

    #[test]
    fn pending_bitmap_transfers_its_allocation() {
        let mut raster = RasterState::new();
        let image = SwashImage {
            data: vec![7; 1024],
            ..Default::default()
        };
        let pointer = image.data.as_ptr();
        let capacity = image.data.capacity();
        let key = glyph_key(1);
        raster.remember(key, image);
        assert_eq!(raster.pending_bytes, capacity);
        let output = raster.take(key).expect("pending bitmap");
        assert_eq!(output.data.as_ptr(), pointer);
        assert_eq!(raster.pending_bytes, 0);
        assert!(raster.pending.is_empty());
    }

    #[test]
    fn raster_contexts_are_lazy_and_use_an_available_slot() {
        let raster = Rasterizer::with_capacity(2);
        let first = raster.contexts[0].lock();
        assert!(first.is_none());
        raster.with_context(|_| {
            assert!(raster.contexts[1].try_lock().is_none());
        });
        assert!(raster.contexts[1].lock().is_some());
        assert!(first.is_none());
    }

    #[test]
    fn stale_raster_generation_cannot_repopulate_cache() {
        let raster = Rasterizer::with_capacity(1);
        raster.cache(1).expect("initial generation").remember(
            glyph_key(1),
            SwashImage {
                data: vec![1; 8],
                ..Default::default()
            },
        );
        assert_eq!(raster.cache(2).expect("new generation").pending_bytes, 0);
        assert!(raster.cache(1).is_none());
        assert_eq!(raster.cache(2).expect("current generation").generation, 2);
    }

    #[test]
    fn pending_bitmaps_have_bounded_count_and_capacity() {
        let mut raster = RasterState::new();
        for index in 0..=PENDING_GLYPH_LIMIT {
            raster.remember(
                glyph_key(index as u16),
                SwashImage {
                    data: vec![0; 1],
                    ..Default::default()
                },
            );
            assert!(raster.pending.len() <= PENDING_GLYPH_LIMIT);
        }
        for index in 0..3 {
            raster.remember(
                glyph_key(index + 300),
                SwashImage {
                    data: vec![0; PENDING_GLYPH_BYTES / 2],
                    ..Default::default()
                },
            );
            assert!(raster.pending_bytes <= PENDING_GLYPH_BYTES);
        }
        let before = raster.pending_bytes;
        raster.remember(
            glyph_key(400),
            SwashImage {
                data: vec![0; PENDING_GLYPH_BYTES + 1],
                ..Default::default()
            },
        );
        assert_eq!(raster.pending_bytes, before);
        assert!(!raster.pending.contains_key(&glyph_key(400)));
    }

    #[test]
    fn stable_frame_with_identical_bounds_reuses_bitmap_allocation() {
        let bounds = Bounds {
            origin: point(DevicePixels(2), DevicePixels(-8)),
            size: size(DevicePixels(17), DevicePixels(19)),
        };
        let bytes = vec![123; 17 * 19];
        let ptr = bytes.as_ptr();
        let output = copy_mask_to_frame(bytes, bounds, bounds).unwrap();
        assert_eq!(output.as_ptr(), ptr);
        assert_eq!(output, vec![123; 17 * 19]);
    }

    #[test]
    fn color_glyph_channel_conversion_matches_scalar_for_tails() {
        for count in [0, 1, 15, 16, 17, 33, 257] {
            let input: Vec<u8> = (0..count * 4).map(|index| (index * 73 + 17) as u8).collect();
            let mut expected = input.clone();
            for pixel in expected.chunks_exact_mut(4) { pixel.swap(0, 2); }
            assert_eq!(rgba_to_bgra(input, count).unwrap(), expected);
        }
    }
}
