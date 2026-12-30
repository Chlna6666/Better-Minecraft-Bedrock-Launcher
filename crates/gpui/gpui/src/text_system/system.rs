use crate::{
    Bounds, DevicePixels, GlyphRasterization, GpuiMemoryTrimLevel, Pixels, PlatformTextSystem,
    Result, SharedString, Size, px,
};
use anyhow::{Context as _, anyhow};
use collections::FxHashMap;
use derive_more::Deref;
use parking_lot::{Mutex, RwLock};
use smallvec::SmallVec;
use std::{
    borrow::Cow,
    cell::RefCell,
    cmp,
    collections::VecDeque,
    hash::Hash,
    mem,
    ops::{Deref, DerefMut, Range},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

#[cfg(test)]
use super::MissingGlyph;

use super::{
    Font, FontId, FontMetrics, FontRun, FontWeight, LineLayout, LineLayoutCache,
    LineLayoutFrameMetrics, LineLayoutIndex, LineWrapper, MissingGlyphReceiver, RecentShapes,
    MissingGlyphReporter, RenderGlyphParams, ShapedLine, TextRun, WrappedLine, font,
    font_catalog::FontCatalog, missing_glyph::channel, push_decoration_run, TextRunCursor,
};

pub(super) const MAX_WRAPPER_POOL_KEYS: usize = 128;
const MAX_WRAPPERS_PER_KEY: usize = 4;
pub(super) const FONT_RUNS_MIN_RETAINED_CAPACITY: usize = 32;
const FONT_RUNS_TRIM_WATERMARK_MULTIPLIER: usize = 4;
const TEXT_CACHE_MIN_RETAINED_CAPACITY: usize = 64;
const TEXT_CACHE_TRIM_WATERMARK_MULTIPLIER: usize = 4;
// Raster-bounds entries are cheap, but a fixed byte or glyph-count cap is a poor fit for IDE/editor
// workloads. Use epoch-LRU aging instead: cache hits update a relaxed last-used epoch under the
// read lock, while insertion/pressure paths evict entries that are genuinely cold.
const RASTER_BOUNDS_LRU_SWEEP_DIVISOR: usize = 4;
const RASTER_BOUNDS_LRU_MIN_SWEEP_INSERTS: usize = 256;

/// The GPUI text rendering sub system.
pub struct TextSystem {
    pub(super) platform_text_system: Arc<dyn PlatformTextSystem>,
    system_font_family: RwLock<Option<SharedString>>,
    pub(super) font_decision_logged: RwLock<bool>,
    font_id_cache: RwLock<FontIdCache>,
    font_cache_generation: Arc<AtomicU64>,
    recent_shapes: Arc<Mutex<RecentShapes>>,
    font_metrics: RwLock<FxHashMap<FontId, FontMetrics>>,
    raster_bounds: RwLock<RasterBoundsCache>,
    wrapper_pool: Mutex<FxHashMap<FontIdWithSize, VecDeque<LineWrapper>>>,
    font_catalog: FontCatalog,
    missing_glyph_reporter: Arc<MissingGlyphReporter>,
    missing_glyph_receiver: Mutex<Option<MissingGlyphReceiver>>,
}

#[derive(Default)]
struct FontIdCache {
    ids_by_font: FxHashMap<Font, Result<FontId>>,
    fonts_by_id: FxHashMap<FontId, Font>,
    resolved_fonts: FxHashMap<Font, Result<FontId>>,
}

struct RasterBoundsEntry {
    bounds: Bounds<DevicePixels>,
    last_used_epoch: AtomicU64,
    last_used_frame: AtomicU64,
}

impl RasterBoundsEntry {
    fn new(bounds: Bounds<DevicePixels>, epoch: u64) -> Self {
        Self {
            bounds,
            last_used_epoch: AtomicU64::new(epoch),
            last_used_frame: AtomicU64::new(0),
        }
    }

    #[inline]
    fn touch(&self, epoch: u64, frame: u64) -> Bounds<DevicePixels> {
        self.last_used_epoch.store(epoch, Ordering::Relaxed);
        self.last_used_frame.store(frame, Ordering::Relaxed);
        self.bounds
    }

    #[inline]
    fn last_used_epoch(&self) -> u64 {
        self.last_used_epoch.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct RasterBoundsCache {
    entries: FxHashMap<RenderGlyphParams, RasterBoundsEntry>,
    next_epoch: AtomicU64,
    frame_epoch: AtomicU64,
    lookups_since_sweep: AtomicUsize,
    hits_since_sweep: AtomicUsize,
    inserts_since_sweep: usize,
}

impl RasterBoundsCache {
    fn get(&self, params: &RenderGlyphParams) -> Option<Bounds<DevicePixels>> {
        self.lookups_since_sweep.fetch_add(1, Ordering::Relaxed);
        let epoch = self.next_access_epoch();
        let entry = self.entries.get(params)?;
        self.hits_since_sweep.fetch_add(1, Ordering::Relaxed);
        Some(entry.touch(epoch, self.frame_epoch.load(Ordering::Relaxed)))
    }

    fn insert_if_absent(
        &mut self,
        params: RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> Bounds<DevicePixels> {
        let epoch = self.next_access_epoch();
        if let Some(existing) = self.entries.get(&params) {
            self.lookups_since_sweep.fetch_add(1, Ordering::Relaxed);
            self.hits_since_sweep.fetch_add(1, Ordering::Relaxed);
            return existing.touch(epoch, self.frame_epoch.load(Ordering::Relaxed));
        }

        self.lookups_since_sweep.fetch_add(1, Ordering::Relaxed);
        let entry = RasterBoundsEntry::new(bounds, epoch);
        entry
            .last_used_frame
            .store(self.frame_epoch.load(Ordering::Relaxed), Ordering::Relaxed);
        self.entries.insert(params, entry);
        self.inserts_since_sweep = self.inserts_since_sweep.saturating_add(1);
        self.sweep();
        bounds
    }

    #[inline]
    fn next_access_epoch(&self) -> u64 {
        self.next_epoch
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    #[inline]
    fn current_epoch(&self) -> u64 {
        self.next_epoch.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn finish_frame(&self) {
        self.frame_epoch.fetch_add(1, Ordering::Relaxed);
    }

    fn sweep(&mut self) {
        let threshold = self
            .entries
            .len()
            .saturating_div(RASTER_BOUNDS_LRU_SWEEP_DIVISOR)
            .max(RASTER_BOUNDS_LRU_MIN_SWEEP_INSERTS);
        if self.inserts_since_sweep < threshold {
            return;
        }

        self.inserts_since_sweep = 0;
        self.evict_idle_entries();
    }

    fn evict_idle_entries(&mut self) {
        let live_len = self.entries.len();
        if live_len <= TEXT_CACHE_MIN_RETAINED_CAPACITY {
            self.take_hit_ratio_percent();
            return;
        }

        let hit_ratio = self.take_hit_ratio_percent();
        let divisor = match hit_ratio {
            90..=usize::MAX => 1,
            70..=89 => 2,
            40..=69 => 4,
            _ => 8,
        };
        let recent_access_window = live_len
            .saturating_div(divisor)
            .max(TEXT_CACHE_MIN_RETAINED_CAPACITY) as u64;
        let current_epoch = self.current_epoch();
        let frame = self.frame_epoch.load(Ordering::Relaxed);
        self.entries.retain(|_, entry| {
            // Repeated text can advance the access epoch many times within one draw.
            // Resize variants must not evict the working set before the next frame can reuse it.
            frame.saturating_sub(entry.last_used_frame.load(Ordering::Relaxed)) <= 1
                || current_epoch.saturating_sub(entry.last_used_epoch()) <= recent_access_window
        });
    }

    fn take_hit_ratio_percent(&self) -> usize {
        let lookups = self.lookups_since_sweep.swap(0, Ordering::Relaxed);
        let hits = self
            .hits_since_sweep
            .swap(0, Ordering::Relaxed)
            .min(lookups);
        if lookups == 0 {
            100
        } else {
            hits.saturating_mul(100) / lookups
        }
    }

    fn evict_lru_to_len(&mut self, target_len: usize) {
        let live_len = self.entries.len();
        if live_len <= target_len {
            return;
        }

        let remove_count = live_len - target_len;
        let mut epochs = self
            .entries
            .values()
            .map(RasterBoundsEntry::last_used_epoch)
            .collect::<Vec<_>>();
        let cutoff = *epochs.select_nth_unstable(remove_count - 1).1;
        let mut tied_removals =
            remove_count - epochs.iter().filter(|epoch| **epoch < cutoff).count();
        // Only epochs need temporary storage. Retain live glyph keys in place and handle equal
        // epochs explicitly so pressure always removes exactly the requested number of entries.
        self.entries
            .retain(|_, entry| match entry.last_used_epoch().cmp(&cutoff) {
                cmp::Ordering::Less => false,
                cmp::Ordering::Equal if tied_removals > 0 => {
                    tied_removals -= 1;
                    false
                }
                _ => true,
            });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.next_epoch.store(0, Ordering::Relaxed);
        self.frame_epoch.store(0, Ordering::Relaxed);
        self.lookups_since_sweep.store(0, Ordering::Relaxed);
        self.hits_since_sweep.store(0, Ordering::Relaxed);
        self.inserts_since_sweep = 0;
    }

    fn trim_retained_capacity_for_level(&mut self, level: GpuiMemoryTrimLevel) {
        match level {
            GpuiMemoryTrimLevel::Light | GpuiMemoryTrimLevel::Moderate => {
                let current_len = self.entries.len();
                let target_len = match level {
                    GpuiMemoryTrimLevel::Light => current_len.saturating_mul(3) / 4,
                    GpuiMemoryTrimLevel::Moderate => current_len / 2,
                    GpuiMemoryTrimLevel::Aggressive => unreachable!(),
                };
                self.evict_lru_to_len(target_len);

                let retained_capacity = self.entries.len();
                trim_map_capacity(
                    &mut self.entries,
                    retained_capacity,
                    TEXT_CACHE_TRIM_WATERMARK_MULTIPLIER,
                );
            }
            GpuiMemoryTrimLevel::Aggressive => {
                self.clear();
                self.entries.shrink_to(0);
            }
        }
    }
}

impl TextSystem {
    pub(crate) fn new(platform_text_system: Arc<dyn PlatformTextSystem>) -> Self {
        let (missing_glyph_reporter, missing_glyph_receiver) = channel();
        TextSystem {
            platform_text_system,
            system_font_family: RwLock::default(),
            font_decision_logged: RwLock::new(false),
            font_metrics: RwLock::default(),
            raster_bounds: RwLock::default(),
            font_id_cache: RwLock::default(),
            font_cache_generation: Arc::new(AtomicU64::new(0)),
            recent_shapes: Arc::default(),
            wrapper_pool: Mutex::default(),
            font_catalog: FontCatalog::default(),
            missing_glyph_reporter,
            missing_glyph_receiver: Mutex::new(Some(missing_glyph_receiver)),
        }
    }

    /// Returns a shared snapshot of all available font names.
    pub fn font_names(&self) -> Arc<[String]> {
        self.font_catalog
            .available_font_names(|| self.platform_text_system.all_font_names())
    }

    /// Get a list of all available font names from the operating system.
    pub fn all_font_names(&self) -> Vec<String> {
        self.font_names().as_ref().to_vec()
    }

    /// Prewarms platform font-match caches for previously loaded font descriptors.
    ///
    /// Resolve against the current platform catalog rather than reusing IDs from
    /// before publication. Leave the application font caches invalidated so their
    /// normal resolution path remains responsible for choosing any fallbacks.
    pub fn prewarm_fonts(&self, fonts: &[Font]) {
        let mut font_ids = SmallVec::<[FontId; 8]>::new();
        for font in fonts {
            if let Ok(font_id) = self.platform_text_system.font_id(font)
                && !font_ids.contains(&font_id)
            {
                font_ids.push(font_id);
            }
        }
        if !font_ids.is_empty() {
            self.platform_text_system.prewarm_fonts(&font_ids);
        }
    }

    /// Returns whether a font family can be selected by the platform text system.
    pub fn is_font_family_available(&self, family: &str) -> bool {
        let family = family.trim();
        !family.is_empty() && self.font_id(&font(family.to_owned())).is_ok()
    }

    /// Returns the application default font family, or the platform default when unset.
    pub fn default_font_family(&self) -> SharedString {
        self.system_font_family
            .read()
            .clone()
            .unwrap_or_else(|| self.platform_font_family())
    }

    /// Returns the effective fallback families in resolution order.
    pub fn fallback_font_families(&self) -> Arc<[SharedString]> {
        self.font_catalog.fallback_families()
    }

    /// Add a font's data to the text system.
    pub fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.platform_text_system.add_fonts(fonts)?;
        self.font_catalog.invalidate_available_names();
        self.clear_caches();
        Ok(())
    }

    /// Takes the single receiver for missing-glyph reports.
    ///
    /// The receiver is normally consumed once by App::on_missing_glyphs. A nonblocking try-lock
    /// avoids making callback registration wait behind unrelated text-system maintenance.
    pub(crate) fn take_missing_glyph_receiver(&self) -> Option<MissingGlyphReceiver> {
        self.missing_glyph_receiver
            .try_lock()
            .and_then(|mut receiver| receiver.take())
    }

    pub(crate) fn enable_missing_glyph_reporting(&self) {
        self.platform_text_system
            .set_missing_glyph_sink(Some(self.missing_glyph_reporter.clone()));
    }

    pub(crate) fn disable_missing_glyph_reporting(&self) {
        self.platform_text_system.set_missing_glyph_sink(None);
        self.missing_glyph_reporter.reset();
    }

    #[cfg(test)]
    pub(crate) fn report_missing_glyphs_in_test(&self, missing_glyphs: Vec<MissingGlyph>) {
        self.missing_glyph_reporter.report_for_test(missing_glyphs);
    }

    /// Add font files to the text system by path.
    pub fn add_font_paths(&self, paths: Vec<PathBuf>) -> Result<()> {
        self.platform_text_system.add_font_paths(paths)?;
        self.font_catalog.invalidate_available_names();
        self.clear_caches();
        Ok(())
    }

    /// Builds expensive system-font metadata away from the live shaping database.
    pub fn prepare_system_fonts(&self) {
        self.platform_text_system.prepare_system_fonts();
    }

    /// Publishes an already-prepared system-font database and invalidates derived caches.
    ///
    /// On a catalog change, returns the previously loaded font descriptors for
    /// background prewarming. `None` indicates that the catalog did not change.
    pub fn publish_prepared_system_fonts(&self) -> Option<Vec<Font>> {
        if !self.platform_text_system.publish_prepared_system_fonts() {
            return None;
        }
        let fonts = self.font_id_cache.read().ids_by_font.iter()
            .filter(|(_, result)| result.is_ok()).map(|(font, _)| font.clone())
            .collect();
        self.font_catalog.invalidate_available_names();
        self.clear_caches();
        Some(fonts)
    }

    pub(crate) fn platform_font_family(&self) -> SharedString {
        self.platform_text_system.platform_font_family()
    }

    pub(crate) fn log_platform_default_font_once(&self) {
        let mut logged = self.font_decision_logged.write();
        if *logged {
            return;
        }

        log::info!(
            "GPUI text font: using platform default \"{}\"",
            self.platform_font_family()
        );
        *logged = true;
    }

    pub(crate) fn log_application_default_font(&self, family: &SharedString) {
        log::info!("GPUI text font: using application default \"{}\"", family);
        *self.font_decision_logged.write() = true;
    }

    pub(crate) fn log_application_default_font_fallback(
        &self,
        family: &SharedString,
        error: &anyhow::Error,
    ) {
        log::warn!(
            "GPUI text font: failed to use application default \"{}\" ({}); falling back to platform default \"{}\"",
            family,
            error,
            self.platform_font_family()
        );
        *self.font_decision_logged.write() = true;
    }

    pub(crate) fn set_system_font_family(&self, family: SharedString) {
        let mut system_font_family = self.system_font_family.write();
        if system_font_family.as_ref() == Some(&family) {
            return;
        }

        self.platform_text_system
            .set_application_font_family(family.clone());
        *system_font_family = Some(family);
        drop(system_font_family);
        self.clear_caches();
    }

    pub(crate) fn set_fallback_font_families(&self, families: Vec<SharedString>) {
        if self.font_catalog.set_fallback_font_families(families) {
            self.clear_caches();
        }
    }

    pub(crate) fn preload_font_family(&self, family: SharedString) -> Result<()> {
        let mut font = font(family);
        font.weight = FontWeight::NORMAL;
        self.font_id(&font)?;
        Ok(())
    }

    pub(crate) fn clear_caches(&self) {
        let mut font_id_cache = self.font_id_cache.write();
        let mut font_metrics = self.font_metrics.write();
        font_id_cache.ids_by_font.clear();
        font_id_cache.fonts_by_id.clear();
        font_id_cache.resolved_fonts.clear();
        font_metrics.clear();
        self.font_cache_generation.fetch_add(1, Ordering::Release);
        self.missing_glyph_reporter.reset();
        drop(font_metrics);
        drop(font_id_cache);
        self.raster_bounds.write().clear();
        self.wrapper_pool.lock().clear();
        self.recent_shapes.lock().clear();
    }

    /// Get the FontId for the configure font family and style.
    pub(super) fn font_id(&self, font: &Font) -> Result<FontId> {
        let resolved_font;
        let font = if font.family == ".SystemUIFont" {
            if let Some(system_font_family) = self.system_font_family.read().as_ref().cloned() {
                resolved_font = Font {
                    family: system_font_family,
                    ..font.clone()
                };
                &resolved_font
            } else {
                font
            }
        } else {
            font
        };

        loop {
            let generation = {
                let font_id_cache = self.font_id_cache.read();
                if let Some(font_id) = font_id_cache.ids_by_font.get(font).map(Self::clone_font_id)
                {
                    return font_id;
                }
                self.font_cache_generation.load(Ordering::Acquire)
            };

            // Platform font discovery can enter DirectWrite/CoreText/fontdb and should not hold the
            // shared cache lock. Different font misses may resolve concurrently; a same-key race is
            // reconciled under the short write section below.
            let font_id = self.platform_text_system.font_id(font);
            let mut font_id_cache = self.font_id_cache.write();
            if let Some(cached) = font_id_cache.ids_by_font.get(font).map(Self::clone_font_id) {
                return cached;
            }
            if self.font_cache_generation.load(Ordering::Acquire) != generation {
                drop(font_id_cache);
                continue;
            }

            font_id_cache
                .ids_by_font
                .insert(font.clone(), Self::clone_font_id(&font_id));
            if let Ok(font_id) = font_id.as_ref() {
                font_id_cache
                    .fonts_by_id
                    .entry(*font_id)
                    .or_insert_with(|| font.clone());
            }
            return font_id;
        }
    }

    /// Get the Font for the Font Id.
    pub fn font_for_id(&self, id: FontId) -> Option<Font> {
        self.font_id_cache.read().fonts_by_id.get(&id).cloned()
    }

    fn clone_font_id(font_id: &Result<FontId>) -> Result<FontId> {
        match font_id {
            Ok(font_id) => Ok(*font_id),
            Err(err) => Err(anyhow!("{err}")),
        }
    }

    /// Tries to resolve the specified font, preserving its weight, style, and
    /// OpenType features while checking configured fallback families.
    pub fn try_resolve_font(&self, font: &Font) -> Result<FontId> {
        loop {
            let generation = {
                let cache = self.font_id_cache.read();
                if let Some(resolved) = cache.resolved_fonts.get(font) {
                    return Self::clone_font_id(resolved);
                }
                self.font_cache_generation.load(Ordering::Acquire)
            };
            let resolved = self.resolve_font_uncached(font);
            let mut cache = self.font_id_cache.write();
            if self.font_cache_generation.load(Ordering::Acquire) != generation {
                continue;
            }
            return Self::clone_font_id(
                cache.resolved_fonts.entry(font.clone()).or_insert(resolved),
            );
        }
    }

    fn resolve_font_uncached(&self, font: &Font) -> Result<FontId> {
        let mut attempted_families = SmallVec::<[SharedString; 8]>::new();
        attempted_families.push(font.family.clone());
        let mut last_error = match self.font_id(font) {
            Ok(font_id) => return Ok(font_id),
            Err(error) => error,
        };

        let configured_fallbacks = self.fallback_font_families();
        let run_fallbacks = font
            .fallbacks
            .as_ref()
            .map(|fallbacks| fallbacks.fallback_list())
            .unwrap_or_default();
        for family in run_fallbacks.iter().chain(configured_fallbacks.iter()) {
            if attempted_families
                .iter()
                .any(|attempted| attempted.eq_ignore_ascii_case(family.as_ref()))
            {
                continue;
            }
            let family = family.clone();
            attempted_families.push(family.clone());
            let mut fallback = font.clone();
            fallback.family = family.clone();
            fallback.fallbacks = None;
            match self.font_id(&fallback) {
                Ok(font_id) => return Ok(font_id),
                Err(error) => last_error = error,
            }
        }

        let attempted_families = attempted_families
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(", ");
        Err(last_error.context(format!(
            "failed to resolve font '{}' using families [{attempted_families}]",
            font.family
        )))
    }

    /// Resolves the specified font, falling back to the configured font stack if
    /// the font fails to load.
    ///
    /// # Panics
    ///
    /// Panics if the font and none of the fallbacks can be resolved.
    pub fn resolve_font(&self, font: &Font) -> FontId {
        self.try_resolve_font(font)
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// Get the bounding box for the given font and font size.
    /// A font's bounding box is the smallest rectangle that could enclose all glyphs
    /// in the font. superimposed over one another.
    pub fn bounding_box(&self, font_id: FontId, font_size: Pixels) -> Bounds<Pixels> {
        self.read_metrics(font_id, |metrics| metrics.bounding_box(font_size))
    }

    /// Get the typographic bounds for the given character, in the given font and size.
    pub fn typographic_bounds(
        &self,
        font_id: FontId,
        font_size: Pixels,
        character: char,
    ) -> Result<Bounds<Pixels>> {
        let glyph_id = self
            .platform_text_system
            .glyph_for_char(font_id, character)
            .with_context(|| format!("glyph not found for character '{character}'"))?;
        let bounds = self
            .platform_text_system
            .typographic_bounds(font_id, glyph_id)?;
        Ok(self.read_metrics(font_id, |metrics| {
            (bounds / metrics.units_per_em as f32 * font_size.0).map(px)
        }))
    }

    /// Get the advance width for the given character, in the given font and size.
    pub fn advance(&self, font_id: FontId, font_size: Pixels, ch: char) -> Result<Size<Pixels>> {
        let glyph_id = self
            .platform_text_system
            .glyph_for_char(font_id, ch)
            .with_context(|| format!("glyph not found for character '{ch}'"))?;
        let result = self.platform_text_system.advance(font_id, glyph_id)?
            / self.units_per_em(font_id) as f32;

        Ok(result * font_size)
    }

    /// Returns the width of an `em`.
    ///
    /// Uses the width of the `m` character in the given font and size.
    pub fn em_width(&self, font_id: FontId, font_size: Pixels) -> Result<Pixels> {
        Ok(self.typographic_bounds(font_id, font_size, 'm')?.size.width)
    }

    /// Returns the advance width of an `em`.
    ///
    /// Uses the advance width of the `m` character in the given font and size.
    pub fn em_advance(&self, font_id: FontId, font_size: Pixels) -> Result<Pixels> {
        Ok(self.advance(font_id, font_size, 'm')?.width)
    }

    /// Returns the width of an `ch`.
    ///
    /// Uses the width of the `0` character in the given font and size.
    pub fn ch_width(&self, font_id: FontId, font_size: Pixels) -> Result<Pixels> {
        Ok(self.typographic_bounds(font_id, font_size, '0')?.size.width)
    }

    /// Returns the advance width of an `ch`.
    ///
    /// Uses the advance width of the `0` character in the given font and size.
    pub fn ch_advance(&self, font_id: FontId, font_size: Pixels) -> Result<Pixels> {
        Ok(self.advance(font_id, font_size, '0')?.width)
    }

    /// Get the number of font size units per 'em square',
    /// Per MDN: "an abstract square whose height is the intended distance between
    /// lines of type in the same text size"
    pub fn units_per_em(&self, font_id: FontId) -> u32 {
        self.read_metrics(font_id, |metrics| metrics.units_per_em)
    }

    /// Get the height of a capital letter in the given font and size.
    pub fn cap_height(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.read_metrics(font_id, |metrics| metrics.cap_height(font_size))
    }

    /// Get the height of the x character in the given font and size.
    pub fn x_height(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.read_metrics(font_id, |metrics| metrics.x_height(font_size))
    }

    /// Get the recommended distance from the baseline for the given font
    pub fn ascent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.read_metrics(font_id, |metrics| metrics.ascent(font_size))
    }

    /// Get the recommended distance below the baseline for the given font,
    /// in single spaced text.
    pub fn descent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.read_metrics(font_id, |metrics| metrics.descent(font_size))
    }

    /// Get the recommended baseline offset for the given font and line height.
    pub fn baseline_offset(
        &self,
        font_id: FontId,
        font_size: Pixels,
        line_height: Pixels,
    ) -> Pixels {
        self.read_metrics(font_id, |metrics| {
            let ascent = metrics.ascent(font_size);
            let descent = metrics.descent(font_size);
            let padding_top = (line_height - ascent - descent) / 2.;
            padding_top + ascent
        })
    }

    fn read_metrics<T>(&self, font_id: FontId, read: impl FnOnce(&FontMetrics) -> T) -> T {
        let metrics = loop {
            let generation = {
                let cache = self.font_metrics.read();
                if let Some(metrics) = cache.get(&font_id) {
                    break *metrics;
                }
                self.font_cache_generation.load(Ordering::Acquire)
            };

            // Platform metric extraction may enter DirectWrite/CoreText/fontdb. Keep that work
            // outside the shared metrics lock so unrelated font misses can proceed concurrently.
            let computed = self.platform_text_system.font_metrics(font_id);
            let mut cache = self.font_metrics.write();
            if let Some(metrics) = cache.get(&font_id) {
                break *metrics;
            }
            if self.font_cache_generation.load(Ordering::Acquire) != generation {
                drop(cache);
                continue;
            }
            cache.insert(font_id, computed);
            break computed;
        };

        read(&metrics)
    }

    /// Returns a handle to a line wrapper, for the given font and font size.
    pub fn line_wrapper(self: &Arc<Self>, font: Font, font_size: Pixels) -> LineWrapperHandle {
        let font_id = self.resolve_font(&font);
        let key = FontIdWithSize { font_id, font_size };
        let wrapper = {
            let mut pool = self.wrapper_pool.lock();
            pool.get_mut(&key).and_then(VecDeque::pop_back)
        }
        .unwrap_or_else(|| LineWrapper::new(font_id, font_size, self.platform_text_system.clone()));

        LineWrapperHandle {
            wrapper: Some(wrapper),
            text_system: self.clone(),
        }
    }

    pub(crate) fn cached_raster_bounds_batch<'a>(
        &self,
        params: impl ExactSizeIterator<Item = &'a RenderGlyphParams>,
        output: &mut [Option<Bounds<DevicePixels>>],
    ) {
        assert_eq!(params.len(), output.len());
        let cache = self.raster_bounds.read();
        // Reserve the whole batch in LRU order. Sweeps require the write lock,
        // so accounting once per batch still gives them exact lookup/hit totals.
        let mut epoch = cache.next_epoch.fetch_add(params.len() as u64, Ordering::Relaxed);
        let frame = cache.frame_epoch.load(Ordering::Relaxed);
        cache.lookups_since_sweep.fetch_add(params.len(), Ordering::Relaxed);
        let mut hits = 0;
        for (params, bounds) in params.zip(output) {
            epoch = epoch.wrapping_add(1);
            *bounds = cache.entries.get(params).map(|entry| {
                hits += 1;
                entry.touch(epoch, frame)
            });
        }
        cache.hits_since_sweep.fetch_add(hits, Ordering::Relaxed);
    }

    /// Get the rasterized size and location of a specific, rendered glyph.
    pub(crate) fn raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if let Some(bounds) = self.raster_bounds.read().get(params) {
            return Ok(bounds);
        }

        // Platform glyph analysis can enter DirectWrite/FreeType and is much more expensive than
        // the cache operation itself. Do it without the global raster-bounds write lock so misses
        // for unrelated glyphs can proceed concurrently across windows. A same-key race is benign:
        // the first completed result is retained and all callers observe the same cached bounds.
        let computed = self.platform_text_system.glyph_raster_bounds(params)?;
        let mut raster_bounds = self.raster_bounds.write();
        Ok(raster_bounds.insert_if_absent(params.clone(), computed))
    }

    pub(crate) fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<GlyphRasterization> {
        self.platform_text_system
            .rasterize_glyph(params, raster_bounds)
    }

    pub(crate) fn trim_retained_capacity_for_level(&self, level: GpuiMemoryTrimLevel) {
        trim_wrapper_pool(&mut self.wrapper_pool.lock(), level);
        self.recent_shapes.lock().trim(level);
        self.raster_bounds
            .write()
            .trim_retained_capacity_for_level(level);
    }

    #[cfg(test)]
    pub(super) fn wrapper_pool_len(&self) -> usize {
        self.wrapper_pool.lock().len()
    }
}

// A weak identity keeps the allocation address unique without retaining any
// glyphs. Both font changes and the window's raster settings invalidate it.
struct LineOverhang {
    layout: std::sync::Weak<LineLayout>,
    key: (u64, u32, bool),
    measured: bool,
    ink: Option<LineInk>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LineInk {
    pub(crate) offset_x: Pixels,
    pub(crate) offset_top: Pixels,
    pub(crate) offset_bottom: Pixels,
    pub(crate) left: DevicePixels,
    pub(crate) top: DevicePixels,
    pub(crate) max_origin_y: DevicePixels,
    pub(crate) max_height: DevicePixels,
}

/// The GPUI text layout subsystem.
#[derive(Deref)]
pub struct WindowTextSystem {
    line_layout_cache: LineLayoutCache,
    font_runs_buffer: RefCell<Vec<FontRun>>,
    line_overhangs: RefCell<FxHashMap<usize, LineOverhang>>,
    #[deref]
    text_system: Arc<TextSystem>,
}

impl WindowTextSystem {
    fn take_font_runs_buffer(&self) -> Vec<FontRun> {
        mem::take(&mut *self.font_runs_buffer.borrow_mut())
    }

    pub(super) fn recycle_font_runs_buffer(&self, mut font_runs: Vec<FontRun>) {
        font_runs.clear();
        trim_vec_capacity(
            &mut font_runs,
            FONT_RUNS_MIN_RETAINED_CAPACITY,
            FONT_RUNS_TRIM_WATERMARK_MULTIPLIER,
        );
        *self.font_runs_buffer.borrow_mut() = font_runs;
    }

    #[cfg(test)]
    pub(super) fn font_runs_buffer_capacity(&self) -> usize {
        self.font_runs_buffer.borrow().capacity()
    }

    pub(crate) fn new(text_system: Arc<TextSystem>) -> Self {
        Self {
            line_layout_cache: LineLayoutCache::with_recent_shapes(
                text_system.platform_text_system.clone(),
                text_system.font_cache_generation.clone(),
                text_system.recent_shapes.clone(),
            ),
            font_runs_buffer: RefCell::default(),
            line_overhangs: RefCell::default(),
            text_system,
        }
    }

    /// Query only on a potentially clipped line. Defer phase enumeration until
    /// the second use, so transient labels only pay for the glyphs they draw.
    pub(crate) fn line_ink(
        &self, layout: &Arc<LineLayout>, scale: f32, grayscale: bool, defer_first: bool,
    ) -> Option<LineInk> {
        let id = Arc::as_ptr(layout) as usize;
        let key = (self.font_generation(), scale.to_bits(), grayscale);
        {
            let mut cache = self.line_overhangs.borrow_mut();
            if let Some(entry) = cache.get(&id)
                && entry.key == key
            {
                if entry.measured {
                    return entry.ink;
                }
            } else {
                // A leaf update does not sweep the window. Reclaim expired
                // weak references before growing this table.
                if cache.len() == cache.capacity() { cache.retain(|_, entry| entry.layout.strong_count() != 0); }
                cache.insert(id, LineOverhang {
                    layout: Arc::downgrade(layout), key, measured: false, ink: None,
                });
                if defer_first { return None; }
            }
        }
        let ink = Self::measure_ink(layout, scale, grayscale, |params| self.raster_bounds(params).ok());
        if let Some(entry) = self.line_overhangs.borrow_mut().get_mut(&id)
            && entry.key == key
        {
            entry.measured = true;
            entry.ink = ink;
        }
        ink
    }

    fn measure_ink(
        layout: &LineLayout, scale: f32, grayscale: bool,
        mut bounds: impl FnMut(&RenderGlyphParams) -> Option<Bounds<DevicePixels>>,
    ) -> Option<LineInk> {
        let mut distinct = collections::FxHashSet::default();
        let mut previous = f32::NEG_INFINITY;
        let mut ink = LineInk::default();
        for run in &layout.runs {
            for glyph in &run.glyphs {
                if !glyph.position.x.0.is_finite() || !glyph.render_offset.x.0.is_finite()
                    || !glyph.render_offset.y.0.is_finite() || glyph.position.x.0 < previous
                {
                    return None;
                }
                previous = glyph.position.x.0;
                ink.offset_x = ink.offset_x.min(glyph.render_offset.x);
                ink.offset_top = ink.offset_top.min(glyph.render_offset.y);
                ink.offset_bottom = ink.offset_bottom.max(glyph.render_offset.y);
                distinct.insert(RenderGlyphParams {
                    font_id: run.font_id,
                    glyph_id: glyph.id,
                    font_size: glyph.font_size,
                    subpixel_variant: Default::default(),
                    scale_factor: scale,
                    grayscale_antialiasing: glyph.is_emoji || grayscale,
                    is_emoji: glyph.is_emoji,
                    is_cjk: !glyph.is_emoji && glyph.uses_stable_vertical_raster_frame(),
                });
                // Do not multiply analysis costs for a large, unique alphabet.
                if distinct.len() > 256 {
                    return None;
                }
            }
        }
        for mut params in distinct {
            let phases = if params.is_emoji { 1 } else { crate::SUBPIXEL_VARIANTS_X };
            for x in 0..phases {
                for y in 0..crate::SUBPIXEL_VARIANTS_Y.min(phases) {
                    params.subpixel_variant = crate::point(x, y);
                    let raster = bounds(&params)?;
                    ink.left = ink.left.min(raster.origin.x);
                    ink.top = ink.top.min(raster.origin.y);
                    ink.max_origin_y = ink.max_origin_y.max(raster.origin.y);
                    ink.max_height = ink.max_height.max(raster.size.height);
                }
            }
        }
        Some(ink)
    }

    /// Revision of font inputs shared by retained text measurements.
    pub(crate) fn font_generation(&self) -> u64 {
        self.text_system.font_cache_generation.load(Ordering::Acquire)
    }

    pub(crate) fn record_row_accesses(&self) -> impl Drop + '_ {
        self.line_layout_cache.record_row_accesses()
    }

    pub(crate) fn text_accesses(&self, source: crate::TextAccessSource) -> crate::TextAccessContext<'_> {
        self.line_layout_cache.text_accesses(source)
    }

    pub(crate) fn boundary_layouts_ready(&self, generation: u64, prepared: bool) -> bool {
        self.line_layout_cache.boundary_layouts_ready(generation, prepared)
    }

    pub(crate) fn committed_layout_index(&self) -> Option<LineLayoutIndex> {
        self.line_layout_cache.committed_layout_index()
    }

    pub(crate) fn layout_index(&self) -> LineLayoutIndex {
        self.line_layout_cache.layout_index()
    }

    pub(crate) fn can_reuse_layouts(&self, index: Range<LineLayoutIndex>) -> bool {
        self.line_layout_cache.can_reuse_layouts(index)
    }

    pub(crate) fn reuse_layouts(&self, index: Range<LineLayoutIndex>) {
        self.line_layout_cache.reuse_layouts(index)
    }

    /// Adopt independent boundary accesses before the ordinary text frame
    /// finish. The Window must validate all other Frame owners first.
    #[allow(dead_code)]
    pub(crate) fn prepare_boundary_layouts(
        &self,
        generation: u64,
        lines: &crate::window::RecordSplicePlan,
        wrapped: &crate::window::RecordSplicePlan,
    ) -> Option<()> {
        self.line_layout_cache.prepare_boundary_layouts(generation, lines, wrapped)
    }

    pub(crate) fn commit_boundary_layouts(&self) -> LineLayoutFrameMetrics {
        self.line_overhangs.borrow_mut().retain(|_, entry| entry.layout.strong_count() != 0);
        self.text_system.raster_bounds.read().finish_frame();
        self.line_layout_cache.commit_boundary_layouts()
    }

    pub(crate) fn begin_leaf_update(&self) -> Option<u64> {
        self.line_layout_cache.begin_leaf_update()
    }

    pub(crate) fn finish_leaf_update(&self, generation: u64) -> Option<LineLayoutFrameMetrics> {
        let metrics = self.line_layout_cache.finish_leaf_update(generation)?;
        self.text_system.raster_bounds.read().finish_frame();
        Some(metrics)
    }

    pub(crate) fn cancel_boundary_layouts(&self) {
        self.line_layout_cache.cancel_boundary_layouts();
    }

    pub(crate) fn truncate_layouts(&self, index: LineLayoutIndex) {
        self.line_layout_cache.truncate_layouts(index)
    }

    pub(crate) fn clear_layout_cache(&self) {
        self.line_overhangs.borrow_mut().clear();
        self.line_layout_cache.clear()
    }

    pub(crate) fn clear_raster_cache(&self) {
        self.line_overhangs.borrow_mut().clear();
        self.raster_bounds.write().clear();
    }

    pub(crate) fn trim_retained_capacity_for_level(&self, level: GpuiMemoryTrimLevel) {
        self.line_layout_cache
            .trim_retained_capacity_for_level(level);
        *self.line_overhangs.borrow_mut() = FxHashMap::default();
        let mut font_runs = self.font_runs_buffer.borrow_mut();
        if level == GpuiMemoryTrimLevel::Aggressive {
            *font_runs = Vec::new();
        } else {
            trim_vec_capacity(
                &mut font_runs,
                FONT_RUNS_MIN_RETAINED_CAPACITY,
                FONT_RUNS_TRIM_WATERMARK_MULTIPLIER,
            );
        }
        self.text_system.trim_retained_capacity_for_level(level);
    }

    /// Shape the given line, at the given font_size, for painting to the screen.
    /// Subsets of the line can be styled independently with the `runs` parameter.
    ///
    /// Note that this method can only shape a single line of text. It will panic
    /// if the text contains newlines. If you need to shape multiple lines of text,
    /// use [`Self::shape_text`] instead.
    pub fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> ShapedLine {
        debug_assert!(
            text.find('\n').is_none(),
            "text argument should not contain newlines"
        );

        let mut decoration_runs = SmallVec::new();
        for run in runs {
            push_decoration_run(&mut decoration_runs, run, run.len);
        }

        let layout = self.layout_line(&text, font_size, runs, force_width);

        ShapedLine {
            layout,
            text,
            decoration_runs,
        }
    }

    /// Shape a multi line string of text, at the given font_size, for painting to the screen.
    /// Subsets of the text can be styled independently with the `runs` parameter.
    /// If `wrap_width` is provided, the line breaks will be adjusted to fit within the given width.
    pub fn shape_text(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        wrap_width: Option<Pixels>,
        line_clamp: Option<usize>,
    ) -> Result<SmallVec<[WrappedLine; 1]>> {
        let mut cursor = TextRunCursor::new(runs);
        let mut font_runs = self.take_font_runs_buffer();
        let mut lines = SmallVec::new();
        let mut remaining = line_clamp.unwrap_or(usize::MAX);
        let mut shape = |text: SharedString| {
            if !lines.is_empty() {
                cursor.consume(1, |_, _| {}); // Hard newline.
            }
            let mut decoration_runs = SmallVec::new();
            let mut previous_font = None;
            font_runs.clear();
            cursor.consume(text.len(), |run, len| {
                push_decoration_run(&mut decoration_runs, run, len);
                self.push_font_run(&mut font_runs, &mut previous_font, run, len);
            });
            let layout = self.line_layout_cache.layout_wrapped_line(
                &text, font_size, &font_runs, wrap_width, Some(remaining),
            );
            remaining -= layout.wrap_boundaries.len();
            lines.push(WrappedLine { layout, text, decoration_runs });
        };

        let mut split = text.split('\n');
        let first = split.next().unwrap();
        if first.len() == text.len() {
            shape(text);
        } else {
            shape(SharedString::new(first));
            for line in split {
                shape(SharedString::new(line));
            }
        }
        self.recycle_font_runs_buffer(font_runs);

        Ok(lines)
    }

    pub(crate) fn finish_frame(&self) -> LineLayoutFrameMetrics {
        self.line_overhangs.borrow_mut().retain(|_, entry| entry.layout.strong_count() != 0);
        self.text_system.raster_bounds.read().finish_frame();
        self.line_layout_cache.finish_frame()
    }

    fn push_font_run<'a>(
        &self,
        font_runs: &mut Vec<FontRun>,
        previous: &mut Option<&'a Font>,
        run: &'a TextRun,
        len: usize,
    ) {
        if let Some(last) = font_runs.last_mut() {
            if *previous == Some(&run.font) {
                last.len += len;
                return;
            }
        }
        *previous = Some(&run.font);
        let font_id = self.resolve_font(&run.font);
        if let Some(last) = font_runs.last_mut() && last.font_id == font_id {
            last.len += len;
        } else {
            font_runs.push(FontRun { len, font_id });
        }
    }

    /// Layout the given line of text, at the given font_size.
    /// Subsets of the line can be styled independently with the `runs` parameter.
    /// Generally, you should prefer to use [`Self::shape_line`] instead, which
    /// can be painted directly.
    pub fn layout_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let mut font_runs = self.take_font_runs_buffer();
        font_runs.clear();

        let mut previous_font = None;
        for run in runs.iter().filter(|run| run.len > 0) {
            self.push_font_run(&mut font_runs, &mut previous_font, run, run.len);
        }

        let layout = self
            .line_layout_cache
            .layout_line(text, font_size, &font_runs, force_width);

        self.recycle_font_runs_buffer(font_runs);

        layout
    }
}

#[derive(Hash, Eq, PartialEq)]
struct FontIdWithSize {
    font_id: FontId,
    font_size: Pixels,
}

/// A handle into the text system, which can be used to compute the wrapped layout of text
pub struct LineWrapperHandle {
    wrapper: Option<LineWrapper>,
    text_system: Arc<TextSystem>,
}

impl Drop for LineWrapperHandle {
    fn drop(&mut self) {
        let mut state = self.text_system.wrapper_pool.lock();
        let wrapper = self.wrapper.take().unwrap();
        let key = FontIdWithSize {
            font_id: wrapper.font_id,
            font_size: wrapper.font_size,
        };
        if let Some(wrappers) = state.get_mut(&key) {
            if wrappers.len() >= MAX_WRAPPERS_PER_KEY {
                wrappers.pop_front();
            }
            wrappers.push_back(wrapper);
        } else if state.len() < MAX_WRAPPER_POOL_KEYS {
            let mut wrappers = VecDeque::new();
            wrappers.push_back(wrapper);
            state.insert(key, wrappers);
        }
    }
}

fn trim_wrapper_pool(
    wrapper_pool: &mut FxHashMap<FontIdWithSize, VecDeque<LineWrapper>>,
    level: GpuiMemoryTrimLevel,
) {
    match level {
        GpuiMemoryTrimLevel::Light | GpuiMemoryTrimLevel::Moderate => {
            for wrappers in wrapper_pool.values_mut() {
                trim_vec_deque_capacity(
                    wrappers,
                    MAX_WRAPPERS_PER_KEY,
                    TEXT_CACHE_TRIM_WATERMARK_MULTIPLIER,
                );
            }

            let floor = match level {
                GpuiMemoryTrimLevel::Light => MAX_WRAPPER_POOL_KEYS,
                GpuiMemoryTrimLevel::Moderate => MAX_WRAPPER_POOL_KEYS / 2,
                GpuiMemoryTrimLevel::Aggressive => unreachable!(),
            };
            trim_map_capacity(wrapper_pool, floor, TEXT_CACHE_TRIM_WATERMARK_MULTIPLIER);
        }
        GpuiMemoryTrimLevel::Aggressive => {
            wrapper_pool.clear();
            wrapper_pool.shrink_to(0);
        }
    }
}

fn trim_map_capacity<K, V>(map: &mut FxHashMap<K, V>, floor: usize, multiplier: usize)
where
    K: Eq + Hash,
{
    let target = floor.max(map.len());
    if map.capacity() > target.saturating_mul(multiplier) {
        map.shrink_to(target);
    }
}

fn trim_vec_capacity<T>(vec: &mut Vec<T>, floor: usize, multiplier: usize) {
    let target = floor.max(vec.len());
    if vec.capacity() > target.saturating_mul(multiplier) {
        vec.shrink_to(target);
    }
}

fn trim_vec_deque_capacity<T>(vec: &mut VecDeque<T>, floor: usize, multiplier: usize) {
    let target = floor.max(vec.len());
    if vec.capacity() > target.saturating_mul(multiplier) {
        vec.shrink_to(target);
    }
}

impl Deref for LineWrapperHandle {
    type Target = LineWrapper;

    fn deref(&self) -> &Self::Target {
        self.wrapper.as_ref().unwrap()
    }
}

impl DerefMut for LineWrapperHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.wrapper.as_mut().unwrap()
    }
}

#[cfg(test)]
mod tests {
    mod profile;
    use super::*;
    use crate::{DevicePixels, FontId, GlyphId, GpuiMemoryTrimLevel, point, px, size};

    fn test_raster_bounds() -> Bounds<DevicePixels> {
        Bounds {
            origin: point(DevicePixels(0), DevicePixels(0)),
            size: size(DevicePixels(8), DevicePixels(12)),
        }
    }

    fn test_glyph_params(glyph_id: u32) -> RenderGlyphParams {
        RenderGlyphParams {
            font_id: FontId(1),
            glyph_id: GlyphId(glyph_id),
            font_size: px(14.),
            subpixel_variant: point(0_u8, 0_u8),
            scale_factor: 1.0,
            grayscale_antialiasing: false,
            is_emoji: false,
            is_cjk: false,
        }
    }

    #[test]
    fn line_ink_covers_offsets_and_all_phases_and_rejects_reversed_glyphs() {
        let glyph = |index, x, y| crate::ShapedGlyph {
            id: GlyphId(10),
            position: point(px(x), px(0.)),
            render_offset: point(px(-3.), px(y)),
            font_size: px(14.),
            index,
            is_emoji: false,
            is_cjk: false,
        };
        let mut line = LineLayout {
            runs: vec![crate::ShapedRun {
                font_id: FontId(1),
                glyphs: vec![glyph(0, 0., -8.), glyph(1, 10., 7.)],
            }],
            ..Default::default()
        };
        let mut count = 0;
        let ink = WindowTextSystem::measure_ink(&line, 1., false, |p| {
            count += 1;
            let mut bounds = test_raster_bounds();
            bounds.origin.x = DevicePixels(-i32::from(p.subpixel_variant.x));
            bounds.origin.y = DevicePixels(-11);
            Some(bounds)
        }).unwrap();
        assert_eq!(count, crate::SUBPIXEL_VARIANTS_X * crate::SUBPIXEL_VARIANTS_Y);
        assert_eq!(ink.left, DevicePixels(1 - i32::from(crate::SUBPIXEL_VARIANTS_X)));
        assert_eq!(ink.top, DevicePixels(-11));
        assert_eq!(ink.max_height, DevicePixels(12));
        assert_eq!(ink.offset_x, px(-3.));
        assert_eq!((ink.offset_top, ink.offset_bottom), (px(-8.), px(7.)));
        assert!(WindowTextSystem::measure_ink(&line, 1., false, |_| None).is_none());
        line.runs[0].glyphs.reverse();
        assert!(WindowTextSystem::measure_ink(&line, 1., false, |_| Some(test_raster_bounds())).is_none());
    }

    #[test]
    fn raster_bounds_lru_records_hits_without_write_path() {
        let mut cache = RasterBoundsCache::default();
        let params = test_glyph_params(42);
        let bounds = test_raster_bounds();

        assert!(cache.get(&params).is_none());
        assert_eq!(cache.insert_if_absent(params.clone(), bounds), bounds);
        assert_eq!(cache.get(&params), Some(bounds));
        assert_eq!(cache.len(), 1);
        assert!(cache.take_hit_ratio_percent() > 0);
    }

    #[test]
    fn raster_bounds_lru_keeps_interleaved_hot_entries() {
        let mut cache = RasterBoundsCache::default();
        let bounds = test_raster_bounds();
        let hot_params = (0..32).map(test_glyph_params).collect::<Vec<_>>();

        for params in &hot_params {
            cache.insert_if_absent(params.clone(), bounds);
        }

        for glyph_id in 32..12_000 {
            cache.insert_if_absent(test_glyph_params(glyph_id), bounds);
            if glyph_id % 64 == 0 {
                for params in &hot_params {
                    assert_eq!(cache.get(params), Some(bounds));
                }
                cache.finish_frame();
            }
        }
        cache.evict_idle_entries();

        for params in &hot_params {
            assert_eq!(cache.get(params), Some(bounds));
        }
        assert!(
            cache.len() < 12_000,
            "one-shot scan entries should not remain fully resident"
        );
    }

    #[test]
    fn raster_bounds_retains_previous_frame_during_resize_misses() {
        let mut cache = RasterBoundsCache::default();
        let bounds = test_raster_bounds();
        for glyph_id in 0..65 {
            cache.insert_if_absent(test_glyph_params(glyph_id), bounds);
        }
        for _ in 0..10 {
            for glyph_id in 0..65 {
                assert_eq!(cache.get(&test_glyph_params(glyph_id)), Some(bounds));
            }
        }
        cache.finish_frame();
        for glyph_id in 65..321 {
            cache.insert_if_absent(test_glyph_params(glyph_id), bounds);
        }
        for glyph_id in 0..65 {
            assert_eq!(cache.get(&test_glyph_params(glyph_id)), Some(bounds));
        }
        cache.finish_frame();
        cache.finish_frame();
        for glyph_id in 321..577 {
            cache.insert_if_absent(test_glyph_params(glyph_id), bounds);
        }
        assert!(cache.get(&test_glyph_params(0)).is_none());
    }

    #[test]
    fn raster_bounds_memory_pressure_keeps_most_recent_entries() {
        let mut cache = RasterBoundsCache::default();
        let bounds = test_raster_bounds();

        for glyph_id in 0..256 {
            cache.insert_if_absent(test_glyph_params(glyph_id), bounds);
        }
        for glyph_id in 224..256 {
            for _ in 0..4 {
                assert_eq!(cache.get(&test_glyph_params(glyph_id)), Some(bounds));
            }
        }

        let before = cache.len();
        cache.trim_retained_capacity_for_level(GpuiMemoryTrimLevel::Moderate);
        assert!(cache.len() < before);
        for glyph_id in 224..256 {
            assert_eq!(cache.get(&test_glyph_params(glyph_id)), Some(bounds));
        }
    }

    #[test]
    fn raster_bounds_pressure_removes_exact_count_even_with_tied_epochs() {
        let mut cache = RasterBoundsCache::default();
        for glyph_id in 0..32 {
            cache.entries.insert(
                test_glyph_params(glyph_id),
                RasterBoundsEntry::new(test_raster_bounds(), u64::from(glyph_id / 8)),
            );
        }
        cache.evict_lru_to_len(13);
        assert_eq!(cache.len(), 13);
        for glyph_id in 24..32 {
            assert!(cache.entries.contains_key(&test_glyph_params(glyph_id)));
        }
        for glyph_id in 0..16 {
            assert!(!cache.entries.contains_key(&test_glyph_params(glyph_id)));
        }
        cache.evict_lru_to_len(0);
        assert_eq!(cache.len(), 0);
    }
}
