//! Linux COLRv1 paint-graph rendering through the system Cairo FreeType backend.
//!
//! Cairo owns paint traversal, gradients, clipping and compositing. GPUI owns shaping,
//! glyph placement and its existing atlas/cache. The optional native backend is loaded
//! only for a real COLRv1 base glyph; other font formats continue through Swash.
#![expect(unsafe_code, reason = "Cairo and FreeType have a stable native C ABI")]

use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider, color::ColorGlyphFormat};
use cosmic_text::{CacheKey, CacheKeyFlags, Font};
use libloading::Library;
use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::{CString, c_double, c_int, c_long, c_ulong, c_void},
    ptr::{NonNull, null_mut},
    sync::{Arc, OnceLock},
};
use swash::scale::{
    Source,
    image::{Content, Image},
};
use swash::zeno::Placement;

const MAX_FACES: usize = 4;
const MAX_GLYPH_DIMENSION: i32 = 4096;
const CAIRO_STATUS_SUCCESS: c_int = 0;
const CAIRO_FORMAT_ARGB32: c_int = 0;
const CAIRO_COLOR_MODE_COLOR: c_int = 2;
const CAIRO_ANTIALIAS_GRAY: c_int = 2;
const CAIRO_HINT_STYLE_NONE: c_int = 1;
const CAIRO_HINT_METRICS_OFF: c_int = 1;

type Pointer = *mut c_void;
type Destroy = unsafe extern "C" fn(Pointer);

#[repr(C)]
struct Matrix {
    xx: c_double,
    yx: c_double,
    xy: c_double,
    yy: c_double,
    x0: c_double,
    y0: c_double,
}

#[repr(C)]
struct Glyph {
    index: c_ulong,
    x: c_double,
    y: c_double,
}

#[repr(C)]
#[derive(Default)]
struct TextExtents {
    x_bearing: c_double,
    y_bearing: c_double,
    width: c_double,
    height: c_double,
    x_advance: c_double,
    y_advance: c_double,
}

#[repr(C)]
struct UserDataKey {
    unused: c_int,
}

static FACE_DATA_KEY: UserDataKey = UserDataKey { unused: 0 };

// Load the versioned system sonames rather than requiring development headers,
// linker files or a new renderer on Linux hosts that do not install Cairo.
struct Api {
    _cairo: Library,
    _freetype: Library,
    ft_init: unsafe extern "C" fn(*mut Pointer) -> c_int,
    ft_new_memory_face:
        unsafe extern "C" fn(Pointer, *const u8, c_long, c_long, *mut Pointer) -> c_int,
    ft_done_face: unsafe extern "C" fn(Pointer) -> c_int,
    ft_done_library: unsafe extern "C" fn(Pointer) -> c_int,
    font_face_create: unsafe extern "C" fn(Pointer, c_int) -> Pointer,
    font_face_status: unsafe extern "C" fn(Pointer) -> c_int,
    font_face_destroy: Destroy,
    font_face_set_user_data:
        unsafe extern "C" fn(Pointer, *const UserDataKey, Pointer, Option<Destroy>) -> c_int,
    options_create: unsafe extern "C" fn() -> Pointer,
    options_destroy: Destroy,
    options_status: unsafe extern "C" fn(Pointer) -> c_int,
    options_set_color_mode: unsafe extern "C" fn(Pointer, c_int),
    options_set_antialias: unsafe extern "C" fn(Pointer, c_int),
    options_set_hint_style: unsafe extern "C" fn(Pointer, c_int),
    options_set_hint_metrics: unsafe extern "C" fn(Pointer, c_int),
    options_set_variations: unsafe extern "C" fn(Pointer, *const std::ffi::c_char),
    scaled_font_create:
        unsafe extern "C" fn(Pointer, *const Matrix, *const Matrix, Pointer) -> Pointer,
    scaled_font_status: unsafe extern "C" fn(Pointer) -> c_int,
    scaled_font_destroy: Destroy,
    glyph_extents: unsafe extern "C" fn(Pointer, *const Glyph, c_int, *mut TextExtents),
    surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> Pointer,
    surface_status: unsafe extern "C" fn(Pointer) -> c_int,
    surface_destroy: Destroy,
    surface_flush: unsafe extern "C" fn(Pointer),
    surface_data: unsafe extern "C" fn(Pointer) -> *mut u8,
    surface_stride: unsafe extern "C" fn(Pointer) -> c_int,
    context_create: unsafe extern "C" fn(Pointer) -> Pointer,
    context_status: unsafe extern "C" fn(Pointer) -> c_int,
    context_destroy: Destroy,
    set_scaled_font: unsafe extern "C" fn(Pointer, Pointer),
    set_source_rgba: unsafe extern "C" fn(Pointer, c_double, c_double, c_double, c_double),
    show_glyphs: unsafe extern "C" fn(Pointer, *const Glyph, c_int),
}

impl Api {
    fn load() -> Option<Self> {
        // SAFETY: Each symbol below has the signature specified in the stable Cairo /
        // FreeType headers. The two Library values are retained for the process lifetime.
        unsafe {
            let cairo = Library::new("libcairo.so.2").ok()?;
            let ft = Library::new("libfreetype.so.6").ok()?;
            let version = cairo
                .get::<unsafe extern "C" fn() -> c_int>(b"cairo_version\0")
                .ok()?;
            if version() < 11800 {
                return None;
            }
            macro_rules! symbol {
                ($lib:ident, $name:literal) => {
                    *$lib.get(concat!($name, "\0").as_bytes()).ok()?
                };
            }
            Some(Self {
                ft_init: symbol!(ft, "FT_Init_FreeType"),
                ft_new_memory_face: symbol!(ft, "FT_New_Memory_Face"),
                ft_done_face: symbol!(ft, "FT_Done_Face"),
                ft_done_library: symbol!(ft, "FT_Done_FreeType"),
                font_face_create: symbol!(cairo, "cairo_ft_font_face_create_for_ft_face"),
                font_face_status: symbol!(cairo, "cairo_font_face_status"),
                font_face_destroy: symbol!(cairo, "cairo_font_face_destroy"),
                font_face_set_user_data: symbol!(cairo, "cairo_font_face_set_user_data"),
                options_create: symbol!(cairo, "cairo_font_options_create"),
                options_destroy: symbol!(cairo, "cairo_font_options_destroy"),
                options_status: symbol!(cairo, "cairo_font_options_status"),
                options_set_color_mode: symbol!(cairo, "cairo_font_options_set_color_mode"),
                options_set_antialias: symbol!(cairo, "cairo_font_options_set_antialias"),
                options_set_hint_style: symbol!(cairo, "cairo_font_options_set_hint_style"),
                options_set_hint_metrics: symbol!(cairo, "cairo_font_options_set_hint_metrics"),
                options_set_variations: symbol!(cairo, "cairo_font_options_set_variations"),
                scaled_font_create: symbol!(cairo, "cairo_scaled_font_create"),
                scaled_font_status: symbol!(cairo, "cairo_scaled_font_status"),
                scaled_font_destroy: symbol!(cairo, "cairo_scaled_font_destroy"),
                glyph_extents: symbol!(cairo, "cairo_scaled_font_glyph_extents"),
                surface_create: symbol!(cairo, "cairo_image_surface_create"),
                surface_status: symbol!(cairo, "cairo_surface_status"),
                surface_destroy: symbol!(cairo, "cairo_surface_destroy"),
                surface_flush: symbol!(cairo, "cairo_surface_flush"),
                surface_data: symbol!(cairo, "cairo_image_surface_get_data"),
                surface_stride: symbol!(cairo, "cairo_image_surface_get_stride"),
                context_create: symbol!(cairo, "cairo_create"),
                context_status: symbol!(cairo, "cairo_status"),
                context_destroy: symbol!(cairo, "cairo_destroy"),
                set_scaled_font: symbol!(cairo, "cairo_set_scaled_font"),
                set_source_rgba: symbol!(cairo, "cairo_set_source_rgba"),
                show_glyphs: symbol!(cairo, "cairo_show_glyphs"),
                _cairo: cairo,
                _freetype: ft,
            })
        }
    }
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        let result = Api::load();
        if result.is_none() {
            log::debug!("COLRv1 rasterizer unavailable; retaining Swash glyph fallback");
        }
        result
    })
    .as_ref()
}

struct Handle {
    ptr: NonNull<c_void>,
    destroy: Destroy,
}

impl Handle {
    fn new(ptr: Pointer, destroy: Destroy) -> Option<Self> {
        Some(Self {
            ptr: NonNull::new(ptr)?,
            destroy,
        })
    }

    fn ptr(&self) -> Pointer {
        self.ptr.as_ptr()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Each successful constructor gives this handle one owned reference.
        unsafe { (self.destroy)(self.ptr()) }
    }
}

struct NativeFace {
    api: &'static Api,
    library: Pointer,
    face: Pointer,
    // FT_New_Memory_Face does not retain or copy the bytes. Cairo can keep the
    // FT_Face alive even after our scaled font reference has been destroyed.
    _font: Arc<Font>,
}

impl Drop for NativeFace {
    fn drop(&mut self) {
        // SAFETY: Cairo has released its final face reference. The face's
        // independent FreeType library and borrowed bytes still belong to us.
        unsafe {
            (self.api.ft_done_face)(self.face);
            (self.api.ft_done_library)(self.library);
        }
    }
}

unsafe extern "C" fn release_face_data(data: Pointer) {
    // SAFETY: Only our successful font-face user-data registration transfers
    // ownership of this exact Box to Cairo's final-reference callback.
    drop(unsafe { Box::from_raw(data.cast::<NativeFace>()) });
}

fn face_index(font: &Font) -> Option<usize> {
    let face = font.as_swash();
    swash::FontDataRef::new(face.data)?
        .fonts()
        .position(|candidate| candidate.offset == face.offset)
}

pub(super) fn has_colrv1(font: &Font) -> bool {
    font.as_swash()
        .table(swash::Tag::from_be_bytes(*b"COLR"))
        .is_some_and(|table| table.get(..2) == Some(&[0, 1]))
}

pub(super) fn has_paint(font: &Font, glyph: u16) -> bool {
    if !has_colrv1(font) {
        return false;
    }
    let Some(index) = face_index(font).and_then(|index| u32::try_from(index).ok()) else {
        return false;
    };
    FontRef::from_index(font.data(), index)
        .ok()
        .and_then(|face| {
            face.color_glyphs()
                .get_with_format(GlyphId::new(u32::from(glyph)), ColorGlyphFormat::ColrV1)
        })
        .is_some()
}

fn create_face(api: &'static Api, font: &Arc<Font>) -> Option<Handle> {
    let index = c_long::try_from(face_index(font)?).ok()?;
    let length = c_long::try_from(font.data().len()).ok()?;
    // SAFETY: Independent FT_Library per face, valid in-memory font bytes.
    // The Arc in NativeFace keeps them valid until Cairo drops its final reference.
    unsafe {
        let mut library = null_mut();
        if (api.ft_init)(&mut library) != 0 || library.is_null() {
            return None;
        }
        let mut face = null_mut();
        if (api.ft_new_memory_face)(library, font.data().as_ptr(), length, index, &mut face) != 0
            || face.is_null()
        {
            (api.ft_done_library)(library);
            return None;
        }
        let data = Box::new(NativeFace {
            api,
            library,
            face,
            _font: font.clone(),
        });
        let cairo_face = Handle::new((api.font_face_create)(face, 0), api.font_face_destroy)?;
        if (api.font_face_status)(cairo_face.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }
        let raw = Box::into_raw(data);
        if (api.font_face_set_user_data)(
            cairo_face.ptr(),
            &FACE_DATA_KEY,
            raw.cast(),
            Some(release_face_data),
        ) != CAIRO_STATUS_SUCCESS
        {
            drop(cairo_face);
            drop(Box::from_raw(raw));
            return None;
        }
        Some(cairo_face)
    }
}

// Do not share mutable native font handles across raster workers. A bounded
// thread-local LRU avoids parsing a new FT face for every cold atlas glyph.
// Cairo owns any scaled-font cache references that survive local eviction.
thread_local! {
    static FACES: RefCell<VecDeque<(swash::CacheKey, Handle)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn render(font: &Arc<Font>, key: CacheKey) -> Option<Image> {
    let api = api()?;
    let cache_key = font.as_swash().key;
    FACES.with(|faces| {
        let mut faces = faces.try_borrow_mut().ok()?;
        let entry = if let Some(index) = faces
            .iter()
            .position(|(candidate, _)| *candidate == cache_key)
        {
            faces.remove(index)?
        } else {
            (cache_key, create_face(api, font)?)
        };
        faces.push_back(entry);
        if faces.len() > MAX_FACES {
            faces.pop_front();
        }
        let face = &faces.back()?.1;
        render_face(api, font, face, key)
    })
}

fn render_face(api: &Api, font: &Font, face: &Handle, key: CacheKey) -> Option<Image> {
    let size = f64::from(f32::from_bits(key.font_size_bits));
    if !size.is_finite() || size <= 0.0 || size > f64::from(MAX_GLYPH_DIMENSION) {
        return None;
    }

    let skew = if key.flags.contains(CacheKeyFlags::FAKE_ITALIC) {
        -size * 14.0f64.to_radians().tan()
    } else {
        0.0
    };
    let font_matrix = Matrix {
        xx: size,
        yx: 0.0,
        xy: skew,
        yy: size,
        x0: 0.0,
        y0: 0.0,
    };
    let identity = Matrix {
        xx: 1.0,
        yx: 0.0,
        xy: 0.0,
        yy: 1.0,
        x0: 0.0,
        y0: 0.0,
    };

    // SAFETY: All opaque objects below are alive and owned by RAII handles,
    // buffers/arrays passed to Cairo have their declared lengths, and only the
    // flushed image surface's initialized bytes are read before it is destroyed.
    unsafe {
        let options = Handle::new((api.options_create)(), api.options_destroy)?;
        (api.options_set_color_mode)(options.ptr(), CAIRO_COLOR_MODE_COLOR);
        (api.options_set_antialias)(options.ptr(), CAIRO_ANTIALIAS_GRAY);
        (api.options_set_hint_metrics)(options.ptr(), CAIRO_HINT_METRICS_OFF);
        if key.flags.contains(CacheKeyFlags::DISABLE_HINTING) {
            (api.options_set_hint_style)(options.ptr(), CAIRO_HINT_STYLE_NONE);
        }
        if let Some(axis) = font
            .as_swash()
            .variations()
            .find_by_tag(swash::Tag::from_be_bytes(*b"wght"))
        {
            let weight = f32::from(key.font_weight.0).clamp(axis.min_value(), axis.max_value());
            let variations = CString::new(format!("wght={weight}")).ok()?;
            (api.options_set_variations)(options.ptr(), variations.as_ptr());
        }
        if (api.options_status)(options.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }

        let scaled = Handle::new(
            (api.scaled_font_create)(face.ptr(), &font_matrix, &identity, options.ptr()),
            api.scaled_font_destroy,
        )?;
        if (api.scaled_font_status)(scaled.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }
        let mut glyph = Glyph {
            index: c_ulong::from(key.glyph_id),
            x: 0.0,
            y: 0.0,
        };
        let mut extents = TextExtents::default();
        (api.glyph_extents)(scaled.ptr(), &glyph, 1, &mut extents);
        let (mut x, mut y) = (
            f64::from(key.x_bin.as_float()),
            -f64::from(key.y_bin.as_float()),
        );
        if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
            x = x.round();
            y = y.round();
        }
        let (left, top, width, height) = pixel_bounds(&extents, x, y)?;
        let surface = Handle::new(
            (api.surface_create)(CAIRO_FORMAT_ARGB32, width, height),
            api.surface_destroy,
        )?;
        if (api.surface_status)(surface.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }
        let context = Handle::new((api.context_create)(surface.ptr()), api.context_destroy)?;
        (api.set_scaled_font)(context.ptr(), scaled.ptr());
        // Same default foreground as Swash's color raster. Font palette colors
        // and alpha are evaluated by Cairo, not replaced by this foreground.
        (api.set_source_rgba)(context.ptr(), 0.0, 0.0, 0.0, 1.0);
        glyph.x = x - f64::from(left);
        glyph.y = y - f64::from(top);
        (api.show_glyphs)(context.ptr(), &glyph, 1);
        if (api.context_status)(context.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }
        (api.surface_flush)(surface.ptr());
        if (api.surface_status)(surface.ptr()) != CAIRO_STATUS_SUCCESS {
            return None;
        }
        let stride = usize::try_from((api.surface_stride)(surface.ptr())).ok()?;
        let width = usize::try_from(width).ok()?;
        let height = usize::try_from(height).ok()?;
        if stride < width.checked_mul(4)? {
            return None;
        }
        let data = NonNull::new((api.surface_data)(surface.ptr()))?;
        let bytes = std::slice::from_raw_parts(data.as_ptr(), stride.checked_mul(height)?);
        extract_image(bytes, stride, width, height, left, top)
    }
}

fn pixel_bounds(extents: &TextExtents, x: f64, y: f64) -> Option<(i32, i32, i32, i32)> {
    if extents.width <= 0.0 || extents.height <= 0.0 {
        return None;
    }
    // Cairo uses top-down baselines. Round outward and retain 2 antialias
    // pixels on each side; the final alpha bounds are cropped after painting.
    let left = (extents.x_bearing + x).floor() - 2.0;
    let top = (extents.y_bearing + y).floor() - 2.0;
    let right = (extents.x_bearing + extents.width + x).ceil() + 2.0;
    let bottom = (extents.y_bearing + extents.height + y).ceil() + 2.0;
    if [left, top, right, bottom]
        .iter()
        .any(|v| !v.is_finite() || v.abs() > f64::from(i32::MAX - MAX_GLYPH_DIMENSION))
    {
        return None;
    }
    let width = (right - left) as i32;
    let height = (bottom - top) as i32;
    if !(1..=MAX_GLYPH_DIMENSION).contains(&width) || !(1..=MAX_GLYPH_DIMENSION).contains(&height) {
        return None;
    }
    Some((left as i32, top as i32, width, height))
}

fn straight_rgba(bytes: &[u8]) -> [u8; 4] {
    let [a, r, g, b] = u32::from_ne_bytes(bytes.try_into().expect("ARGB32 pixel")).to_be_bytes();
    if a == 0 {
        return [0; 4];
    }
    // Nova's normal polychrome atlas holds straight alpha; the sprite shader
    // premultiplies it once. Cairo's native-endian ARGB32 is premultiplied.
    let straight = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
    [straight(r), straight(g), straight(b), a]
}

fn extract_image(
    bytes: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    left: i32,
    top: i32,
) -> Option<Image> {
    if width == 0
        || height == 0
        || stride < width.checked_mul(4)?
        || bytes.len() < stride.checked_mul(height)?
    {
        return None;
    }
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0, 0);
    for (y, row) in bytes.chunks_exact(stride).take(height).enumerate() {
        for (x, pixel) in row[..width * 4].chunks_exact(4).enumerate() {
            if u32::from_ne_bytes(pixel.try_into().ok()?) >> 24 != 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    let mut data = Vec::with_capacity((max_x - min_x) * (max_y - min_y) * 4);
    for y in min_y..max_y {
        for pixel in bytes[y * stride + min_x * 4..y * stride + max_x * 4].chunks_exact(4) {
            data.extend_from_slice(&straight_rgba(pixel));
        }
    }
    Some(Image {
        source: Source::ColorOutline(0),
        content: Content::Color,
        placement: Placement {
            left: left.checked_add(i32::try_from(min_x).ok()?)?,
            top: top.checked_add(i32::try_from(min_y).ok()?)?.checked_neg()?,
            width: u32::try_from(max_x - min_x).ok()?,
            height: u32::try_from(max_y - min_y).ok()?,
        },
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cairo_argb32_is_converted_to_straight_rgba_once() {
        let argb = 0x80402010u32.to_ne_bytes();
        assert_eq!(straight_rgba(&argb), [128, 64, 32, 128]);
        assert_eq!(straight_rgba(&0x00000000u32.to_ne_bytes()), [0; 4]);
        assert_eq!(
            straight_rgba(&0xff123456u32.to_ne_bytes()),
            [0x12, 0x34, 0x56, 255]
        );
    }

    #[test]
    fn extracts_tight_glyph_bounds_with_native_stride_and_baseline() {
        let mut data = vec![0; 48];
        data[16 + 4..16 + 8].copy_from_slice(&0xff112233u32.to_ne_bytes());
        data[32 + 8..32 + 12].copy_from_slice(&0x80402010u32.to_ne_bytes());
        let image = extract_image(&data, 16, 3, 3, -4, -20).unwrap();
        assert_eq!((image.placement.left, image.placement.top), (-3, 19));
        assert_eq!((image.placement.width, image.placement.height), (2, 2));
        assert_eq!(&image.data[..4], &[0x11, 0x22, 0x33, 255]);
        assert_eq!(&image.data[12..16], &[128, 64, 32, 128]);
    }

    #[test]
    fn installed_colrv1_emoji_rasterizes_color_zwj_and_multiple_scales() {
        use super::super::CosmicTextSystem;
        use crate::{
            FontRun, GlyphRasterization, PlatformTextSystem, Point, RenderGlyphParams, font, px,
        };

        if api().is_none() {
            return; // Optional native dependency is not installed on every Linux runner.
        }
        let text_system = Arc::new(CosmicTextSystem::new());
        text_system.prepare_system_fonts();
        text_system.publish_prepared_system_fonts();
        let Ok(font_id) = text_system.font_id(&font("Noto Color Emoji")) else {
            return;
        };
        if !text_system.state.read().loaded_font(font_id).has_colrv1 {
            return; // Other distros may ship a bitmap rather than a COLRv1 emoji font.
        }

        let raster = |system: &CosmicTextSystem, params: &RenderGlyphParams| {
            let bounds = system.glyph_raster_bounds(params).unwrap();
            assert!(bounds.size.width.0 > 0 && bounds.size.height.0 > 0);
            let GlyphRasterization::Bitmap { size, bytes } =
                system.rasterize_glyph(params, bounds).unwrap()
            else {
                panic!("expected color bitmap")
            };
            assert_eq!(bytes.len(), (size.width.0 * size.height.0 * 4) as usize);
            assert!(bytes.chunks_exact(4).any(|pixel| pixel[3] > 0));
            (bounds, bytes)
        };

        let mut cases = Vec::new();
        for text in ["😊", "👩🏽‍💻", "🏳️‍🌈", "🇨🇳", "👨‍👩‍👧‍👦"]
        {
            let layout = text_system.layout_line(
                text,
                px(24.),
                &[FontRun {
                    len: text.len(),
                    font_id,
                }],
            );
            let mut glyphs = layout
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(move |g| (run.font_id, g)));
            let (font_id, glyph) = glyphs.next().expect("emoji shaped");
            assert!(
                glyphs.next().is_none(),
                "ZWJ/flag cluster was split: {text}"
            );
            assert!(glyph.is_emoji && glyph.id.native_id() != 0);
            let mut previous_width = 0;
            for scale_factor in [1.0, 1.5, 2.0] {
                let params = RenderGlyphParams {
                    font_id,
                    glyph_id: glyph.id,
                    font_size: glyph.font_size,
                    subpixel_variant: Point::default(),
                    scale_factor,
                    grayscale_antialiasing: true,
                    is_emoji: true,
                    is_cjk: false,
                };
                let (bounds, bytes) = raster(&text_system, &params);
                assert!(bounds.size.width.0 > previous_width);
                previous_width = bounds.size.width.0;
                assert!(
                    bytes
                        .chunks_exact(4)
                        .any(|pixel| (1..255).contains(&pixel[3]))
                );
                // Generic family silhouettes may intentionally be monochrome.
                if text == "😊" {
                    assert!(
                        bytes
                            .chunks_exact(4)
                            .any(|p| p[3] > 0 && (p[0] != p[1] || p[1] != p[2]))
                    );
                }
                cases.push((params, (bounds, bytes)));
            }
        }

        // Render on separate workers after the first pass consumed the pending
        // rasters. The native face cache is thread-local and pixel output stable.
        std::thread::scope(|scope| {
            for cases in cases.chunks(4) {
                let system = &text_system;
                let raster = &raster;
                scope.spawn(move || {
                    for (params, expected) in cases {
                        assert_eq!(&raster(system, params), expected);
                    }
                });
            }
        });
    }

    #[test]
    fn invalid_or_excessive_extents_fail_before_surface_allocation() {
        let mut extents = TextExtents {
            width: 16.,
            height: 16.,
            ..Default::default()
        };
        assert!(pixel_bounds(&extents, 0., 0.).is_some());
        extents.width = f64::INFINITY;
        assert!(pixel_bounds(&extents, 0., 0.).is_none());
        extents.width = 5000.;
        assert!(pixel_bounds(&extents, 0., 0.).is_none());
    }
}
