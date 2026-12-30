use super::system::{FONT_RUNS_MIN_RETAINED_CAPACITY, MAX_WRAPPER_POOL_KEYS};
use super::*;
use crate::{
    Bounds, DevicePixels, GlyphRasterization, Pixels, PlatformTextSystem, Point, Result,
    SharedString, Size, px, size,
};
use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
};

#[derive(Default)]
struct RecordingTextSystem {
    requested_fonts: StdMutex<Vec<Font>>,
    available_families: StdMutex<Option<Vec<SharedString>>>,
    font_names: StdMutex<Vec<String>>,
    prepared_change: AtomicBool,
    font_generation: AtomicUsize,
    prewarmed_ids: StdMutex<Vec<FontId>>,
}

impl PlatformTextSystem for RecordingTextSystem {
    fn add_fonts(&self, _fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        Ok(())
    }

    fn add_font_paths(&self, _paths: Vec<PathBuf>) -> Result<()> {
        Ok(())
    }

    fn platform_font_family(&self) -> SharedString {
        ".SystemUIFont".into()
    }

    fn all_font_names(&self) -> Vec<String> {
        self.font_names.lock().unwrap().clone()
    }

    fn publish_prepared_system_fonts(&self) -> bool {
        if !self.prepared_change.swap(false, Ordering::Relaxed) {
            return false;
        }
        self.font_generation.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn prewarm_fonts(&self, ids: &[FontId]) {
        self.prewarmed_ids.lock().unwrap().extend_from_slice(ids);
    }

    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        self.requested_fonts
            .lock()
            .unwrap()
            .push(descriptor.clone());
        if let Some(available_families) = self.available_families.lock().unwrap().as_ref()
            && !available_families
                .iter()
                .any(|family| family.eq_ignore_ascii_case(&descriptor.family))
        {
            anyhow::bail!("font family '{}' is unavailable", descriptor.family);
        }
        Ok(FontId(1 + self.font_generation.load(Ordering::Relaxed)))
    }

    fn font_metrics(&self, _font_id: FontId) -> FontMetrics {
        FontMetrics {
            units_per_em: 1000,
            ascent: 1025.0,
            descent: -275.0,
            line_gap: 0.0,
            underline_position: -95.0,
            underline_thickness: 60.0,
            cap_height: 698.0,
            x_height: 516.0,
            bounding_box: Bounds {
                origin: Point {
                    x: -260.0,
                    y: -245.0,
                },
                size: Size {
                    width: 1501.0,
                    height: 1364.0,
                },
            },
        }
    }

    fn typographic_bounds(&self, _font_id: FontId, _glyph_id: GlyphId) -> Result<Bounds<f32>> {
        Ok(Bounds {
            origin: Point { x: 54.0, y: 0.0 },
            size: size(392.0, 528.0),
        })
    }

    fn advance(&self, _font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size(600.0 * glyph_id.0 as f32, 0.0))
    }

    fn glyph_for_char(&self, _font_id: FontId, ch: char) -> Option<GlyphId> {
        Some(GlyphId(ch.len_utf16() as u32))
    }

    fn glyph_raster_bounds(&self, _params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        Ok(Default::default())
    }

    fn rasterize_glyph(
        &self,
        _params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<GlyphRasterization> {
        Ok(GlyphRasterization::Bitmap {
            size: raster_bounds.size,
            bytes: Vec::new(),
        })
    }

    fn layout_line(&self, text: &str, font_size: Pixels, _runs: &[FontRun]) -> LineLayout {
        LineLayout {
            font_size,
            width: px(0.),
            ascent: px(0.),
            descent: px(0.),
            runs: Vec::new(),
            len: text.len(),
        }
    }
}

#[test]
fn font_enumeration_removes_blank_and_case_insensitive_duplicates() {
    let platform_text_system = Arc::new(RecordingTextSystem::default());
    *platform_text_system.font_names.lock().unwrap() = vec![
        " Noto Sans ".to_owned(),
        "noto sans".to_owned(),
        String::new(),
        "Arial".to_owned(),
    ];
    let text_system = TextSystem::new(platform_text_system);

    assert_eq!(
        text_system.all_font_names(),
        [".SystemUIFont", "Arial", "Noto Sans"]
    );
}

#[test]
fn font_name_snapshot_is_reused_and_invalidated_after_registration() -> anyhow::Result<()> {
    let platform_text_system = Arc::new(RecordingTextSystem::default());
    *platform_text_system.font_names.lock().unwrap() = vec!["Test Sans".to_owned()];
    let text_system = TextSystem::new(platform_text_system.clone());

    let first = text_system.font_names();
    *platform_text_system.font_names.lock().unwrap() = vec!["Other Sans".to_owned()];
    let cached = text_system.font_names();
    assert!(Arc::ptr_eq(&first, &cached));

    text_system.add_fonts(Vec::new())?;
    let refreshed = text_system.font_names();
    assert!(!Arc::ptr_eq(&first, &refreshed));
    assert!(refreshed.iter().any(|name| name == "Other Sans"));
    Ok(())
}

#[test]
fn resolved_font_descriptor_is_available_by_id() -> anyhow::Result<()> {
    let text_system = TextSystem::new(Arc::new(RecordingTextSystem::default()));
    let descriptor = font("Test Sans").bold().italic();

    let font_id = text_system.font_id(&descriptor)?;

    assert_eq!(text_system.font_for_id(font_id), Some(descriptor));
    Ok(())
}

#[test]
fn try_resolve_font_preserves_style_across_fallbacks() -> anyhow::Result<()> {
    let platform_text_system = Arc::new(RecordingTextSystem::default());
    *platform_text_system.available_families.lock().unwrap() = Some(vec!["App Fallback".into()]);
    let text_system = TextSystem::new(platform_text_system.clone());
    text_system.set_fallback_font_families(vec!["App Fallback".into()]);
    let mut requested_font = font("Missing Primary").bold().italic();
    requested_font.fallbacks = Some(FontFallbacks::from_fonts(vec![
        "Missing Run Fallback".to_owned(),
    ]));

    assert_eq!(text_system.try_resolve_font(&requested_font)?, FontId(1));
    let requested_fonts = platform_text_system.requested_fonts.lock().unwrap();
    let resolved_font = requested_fonts
        .last()
        .ok_or_else(|| anyhow::anyhow!("no fallback font was requested"))?;
    assert_eq!(resolved_font.family, SharedString::from("App Fallback"));
    assert_eq!(resolved_font.weight, FontWeight::BOLD);
    assert_eq!(resolved_font.style, FontStyle::Italic);
    assert_eq!(resolved_font.features, requested_font.features);
    assert!(resolved_font.fallbacks.is_none());
    Ok(())
}

#[test]
fn configured_fallbacks_are_ordered_before_platform_defaults() {
    let text_system = TextSystem::new(Arc::new(RecordingTextSystem::default()));

    text_system.set_fallback_font_families(vec![
        "Custom Sans".into(),
        "custom sans".into(),
        "Noto Sans".into(),
    ]);

    let families = text_system.fallback_font_families();
    assert_eq!(families[0], SharedString::from("Custom Sans"));
    assert_eq!(families[1], SharedString::from("Noto Sans"));
    assert_eq!(
        families
            .iter()
            .filter(|family| family.eq_ignore_ascii_case("Noto Sans"))
            .count(),
        1
    );
}

#[test]
fn system_ui_font_uses_configured_default_family_and_clears_cache() {
    let platform_text_system = Arc::new(RecordingTextSystem::default());
    let text_system = TextSystem::new(platform_text_system.clone());
    let system_font = font(".SystemUIFont");

    assert_eq!(text_system.font_id(&system_font).unwrap(), FontId(1));
    text_system.set_system_font_family("Test Sans A".into());
    assert_eq!(text_system.font_id(&system_font).unwrap(), FontId(1));
    text_system.set_system_font_family("Test Sans B".into());
    assert_eq!(text_system.font_id(&system_font).unwrap(), FontId(1));

    let requested_families = platform_text_system
        .requested_fonts
        .lock()
        .unwrap()
        .iter()
        .map(|font| font.family.clone())
        .collect::<Vec<_>>();

    let expected_families: Vec<SharedString> = vec![
        ".SystemUIFont".into(),
        "Test Sans A".into(),
        "Test Sans B".into(),
    ];
    assert_eq!(requested_families, expected_families);
}

#[test]
fn startup_font_preload_only_resolves_normal_weight() {
    let platform_text_system = Arc::new(RecordingTextSystem::default());
    let text_system = TextSystem::new(platform_text_system.clone());

    text_system.preload_font_family("Test Sans".into()).unwrap();

    let requested_fonts = platform_text_system.requested_fonts.lock().unwrap();
    assert_eq!(requested_fonts.len(), 1);
    assert_eq!(requested_fonts[0].family, SharedString::from("Test Sans"));
    assert_eq!(requested_fonts[0].weight, FontWeight::NORMAL);
}

#[test]
fn deferred_font_prewarm_resolves_saved_descriptors_after_invalidation() -> anyhow::Result<()> {
    let platform = Arc::new(RecordingTextSystem::default());
    let text = TextSystem::new(platform.clone());
    let normal = font(".SystemUIFont");
    let styled = font("Test Sans").bold().italic();
    *platform.available_families.lock().unwrap() = Some(vec![normal.family.clone(), styled.family.clone()]);
    assert_eq!(text.font_id(&normal)?, FontId(1));
    assert_eq!(text.font_id(&styled)?, FontId(1));
    assert!(text.font_id(&font("Missing Family")).is_err());

    // An unchanged publication must not evict anything or schedule prewarm work.
    assert!(text.publish_prepared_system_fonts().is_none());
    assert!(text.font_for_id(FontId(1)).is_some());

    platform.prepared_change.store(true, Ordering::Relaxed);
    let descriptors = text.publish_prepared_system_fonts().unwrap();
    assert_eq!(descriptors.len(), 2);
    assert!(descriptors.contains(&normal));
    assert!(descriptors.contains(&styled));
    assert!(text.font_for_id(FontId(1)).is_none());
    platform.requested_fonts.lock().unwrap().clear();

    // No intervening UI frame, and the new catalog uses a different native ID.
    // Prewarming resolves both saved descriptors and deduplicates the native ID.
    text.prewarm_fonts(&descriptors);
    assert_eq!(*platform.prewarmed_ids.lock().unwrap(), vec![FontId(2)]);
    let requested = platform.requested_fonts.lock().unwrap();
    assert_eq!(requested.len(), 2);
    assert!(requested.contains(&normal));
    assert!(requested.contains(&styled));
    drop(requested);
    // Native prewarm leaves application cache ownership and fallback policy alone.
    assert!(text.font_for_id(FontId(2)).is_none());
    assert_eq!(text.font_id(&styled)?, FontId(2));
    assert_eq!(text.font_for_id(FontId(2)), Some(styled));
    Ok(())
}

#[test]
fn platform_font_decision_is_logged_once() {
    let text_system = TextSystem::new(Arc::new(RecordingTextSystem::default()));

    assert!(!*text_system.font_decision_logged.read());
    text_system.log_platform_default_font_once();
    assert!(*text_system.font_decision_logged.read());
    text_system.log_platform_default_font_once();
    assert!(*text_system.font_decision_logged.read());
}

#[test]
fn application_font_decision_marks_log_state() {
    let text_system = TextSystem::new(Arc::new(RecordingTextSystem::default()));

    text_system.log_application_default_font(&"Test Sans".into());

    assert!(*text_system.font_decision_logged.read());
    assert_eq!(text_system.platform_font_family(), ".SystemUIFont");
}

#[test]
fn wrapper_pool_is_bounded() {
    let text_system = Arc::new(TextSystem::new(Arc::new(RecordingTextSystem::default())));

    for index in 0..MAX_WRAPPER_POOL_KEYS + 16 {
        let _wrapper = text_system.line_wrapper(font(".SystemUIFont"), px(index as f32 + 1.0));
    }

    assert!(text_system.wrapper_pool_len() <= MAX_WRAPPER_POOL_KEYS);
}

#[test]
fn window_font_runs_buffer_trims_oversized_allocations() {
    let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(
        RecordingTextSystem::default(),
    ))));
    let mut font_runs = Vec::with_capacity(FONT_RUNS_MIN_RETAINED_CAPACITY * 8);
    font_runs.push(FontRun {
        len: 1,
        font_id: FontId(1),
    });

    text_system.recycle_font_runs_buffer(font_runs);

    assert!(text_system.font_runs_buffer_capacity() <= FONT_RUNS_MIN_RETAINED_CAPACITY);
    text_system.trim_retained_capacity_for_level(crate::GpuiMemoryTrimLevel::Aggressive);
    assert_eq!(text_system.font_runs_buffer_capacity(), 0);
}

#[test]
fn registering_fonts_invalidates_cached_fallback_resolution() -> anyhow::Result<()> {
    let platform = Arc::new(RecordingTextSystem::default());
    *platform.available_families.lock().unwrap() = Some(vec!["Fallback".into()]);
    let text_system = TextSystem::new(platform.clone());
    text_system.set_fallback_font_families(vec!["Fallback".into()]);
    let requested = font("Requested").bold().italic();
    let fallback_id = text_system.try_resolve_font(&requested)?;
    assert_eq!(
        text_system.font_for_id(fallback_id).unwrap().family,
        "Fallback"
    );
    let calls = platform.requested_fonts.lock().unwrap().len();
    assert_eq!(text_system.try_resolve_font(&requested)?, fallback_id);
    assert_eq!(platform.requested_fonts.lock().unwrap().len(), calls);

    *platform.available_families.lock().unwrap() =
        Some(vec!["Requested".into(), "Fallback".into()]);
    text_system.add_fonts(Vec::new())?;
    let resolved_id = text_system.try_resolve_font(&requested)?;
    assert_eq!(text_system.font_for_id(resolved_id), Some(requested));
    Ok(())
}

#[test]
fn changing_fallback_families_invalidates_resolved_font_cache() -> anyhow::Result<()> {
    let platform = Arc::new(RecordingTextSystem::default());
    *platform.available_families.lock().unwrap() = Some(vec!["First".into(), "Second".into()]);
    let text_system = TextSystem::new(platform);
    let requested = font("Missing");
    for family in ["First", "Second"] {
        text_system.set_fallback_font_families(vec![family.into()]);
        let id = text_system.try_resolve_font(&requested)?;
        assert_eq!(text_system.font_for_id(id).unwrap().family.as_ref(), family);
    }
    Ok(())
}
