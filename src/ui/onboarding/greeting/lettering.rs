//! Filled, tapered SVG ink. A stroke is a closed ribbon: cubic curves along
//! one side, a straight tip, and matching cubics back along the other side.
//! Growing both sides by the same distance follows the pen through loops and
//! crossing strokes. Unwritten ink never enters the scene.
//! The growing outlines are rendered by GPUI's actual SVG rasterizer at physical
//! pixel resolution. Unlike the tessellated path pass, resvg covers fractional
//! edge pixels; the same SVG geometry remains sharp at every device scale.
use std::{
    fmt::Write as _,
    sync::{Arc, LazyLock},
};

use gpui::{
    App, Bounds, Corners, DevicePixels, Hsla, ImagePixelFormat, Pixels, RenderImage, Rgba,
    SvgRenderer, SvgSize, Window, px, size,
};
use kurbo::{BezPath, CubicBez, ParamCurve, PathEl, Point};
use xmltree::Element;

use crate::i18n::Locale;

const CN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/zh-cn.svg.zst"));
const TW: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/zh-tw.svg.zst"));
const EN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/en.svg.zst"));

pub(super) fn for_locale(locale: Locale) -> Option<&'static Lettering> {
    static SIMPLIFIED: LazyLock<Lettering> = LazyLock::new(|| Lettering::from_svg(CN));
    static TRADITIONAL: LazyLock<Lettering> = LazyLock::new(|| Lettering::from_svg(TW));
    static ENGLISH: LazyLock<Lettering> = LazyLock::new(|| Lettering::from_svg(EN));
    match locale {
        Locale::ZhCn => Some(&SIMPLIFIED),
        Locale::ZhTw => Some(&TRADITIONAL),
        Locale::EnUs => Some(&ENGLISH),
        Locale::JaJp | Locale::KoKr => None,
    }
}

struct RailPair {
    left: CubicBez,
    right: CubicBez,
    end: f64,
}

struct Stroke {
    rails: Vec<RailPair>,
    length: f64,
    svg_path: Box<str>,
}

pub(super) struct Lettering {
    width: f32,
    height: f32,
    strokes: Vec<Stroke>,
    travel: f64,
}

// The pen briefly lifts between marks. This is measured in the same units as
// the artwork, not in rendered pixels, so cadence is independent of UI scale.
const PEN_LIFT: f64 = 4.5;

fn reverse(c: CubicBez) -> CubicBez {
    CubicBez::new(c.p3, c.p2, c.p1, c.p0)
}

impl Stroke {
    fn from_svg(d: &str) -> Self {
        let path = BezPath::from_svg(d).expect("embedded handwriting SVG path");
        let (mut outward, mut inward) = (Vec::new(), Vec::new());
        let mut returning = false;
        let mut current = Point::ZERO;
        for element in path.elements() {
            match *element {
                PathEl::MoveTo(p) => current = p,
                PathEl::CurveTo(a, b, p) => {
                    let rail = CubicBez::new(current, a, b, p);
                    if returning {
                        inward.push(rail)
                    } else {
                        outward.push(rail)
                    }
                    current = p;
                }
                PathEl::LineTo(p) => {
                    assert!(!returning, "one tip per pen stroke");
                    returning = true;
                    current = p;
                }
                PathEl::ClosePath => {}
                PathEl::QuadTo(_, _) => panic!("handwriting SVG uses paired cubic rails"),
            }
        }
        assert!(!outward.is_empty() && outward.len() == inward.len());
        let mut length = 0.;
        let rails = outward
            .into_iter()
            .zip(inward.into_iter().rev())
            .map(|(left, back)| {
                let right = reverse(back);
                let start = left.p0.midpoint(right.p0);
                let middle = left.eval(0.5).midpoint(right.eval(0.5));
                let end = left.p3.midpoint(right.p3);
                length += start.distance(middle) + middle.distance(end);
                RailPair {
                    left,
                    right,
                    end: length,
                }
            })
            .collect();
        Self {
            rails,
            length,
            svg_path: d.into(),
        }
    }

    /// Emit the precise cubic ribbon visible at this pen position. Completed
    /// gestures retain the original SVG path data, not a reconstructed mesh.
    fn append_visible_path(&self, distance: f64, svg: &mut String) {
        if distance <= 0. {
            return;
        }
        svg.push_str(r#"<path fill="white" fill-rule="nonzero" d=""#);
        if distance >= self.length {
            svg.push_str(&self.svg_path);
        } else {
            let i = self
                .rails
                .partition_point(|r| r.end < distance)
                .min(self.rails.len() - 1);
            let prev = if i == 0 { 0. } else { self.rails[i - 1].end };
            let tip = &self.rails[i];
            let t = ((distance - prev) / (tip.end - prev).max(f64::EPSILON)).clamp(0., 1.);
            let (left, right) = if t >= 1. {
                (tip.left, tip.right)
            } else {
                (tip.left.subsegment(0. ..t), tip.right.subsegment(0. ..t))
            };
            let mut pen = BezPath::new();
            let emit = |pen: &mut BezPath, c: CubicBez| pen.curve_to(c.p1, c.p2, c.p3);
            pen.move_to(self.rails[0].left.p0);
            for rail in &self.rails[..i] {
                emit(&mut pen, rail.left);
            }
            emit(&mut pen, left);
            pen.line_to(right.p3);
            emit(&mut pen, reverse(right));
            for rail in self.rails[..i].iter().rev() {
                emit(&mut pen, reverse(rail.right));
            }
            pen.close_path();
            svg.push_str(&pen.to_svg());
        }
        svg.push_str(r#""/>"#);
    }
}

impl Lettering {
    fn from_svg(packed: &[u8]) -> Self {
        let svg = zstd::stream::decode_all(packed).expect("decompress handwriting SVG");
        let root = Element::parse(svg.as_slice()).expect("embedded handwriting SVG");
        let view: Vec<f32> = root.attributes["viewBox"]
            .split_ascii_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        assert!(view.len() == 4 && view[0] == 0. && view[1] == 0. && view[2] > 0. && view[3] > 0.);
        let strokes: Vec<_> = root
            .children
            .iter()
            .filter_map(|node| node.as_element())
            .filter(|el| el.name == "path")
            .map(|el| Stroke::from_svg(&el.attributes["d"]))
            .collect();
        assert!(!strokes.is_empty());
        let travel =
            strokes.iter().map(|s| s.length).sum::<f64>() + PEN_LIFT * (strokes.len() - 1) as f64;
        Self {
            width: view[2],
            height: view[3],
            strokes,
            travel,
        }
    }

    pub(super) fn aspect_ratio(&self) -> f32 {
        self.width / self.height
    }

    fn visible_svg(&self, progress: f32) -> String {
        let mut svg = String::new();
        let _ = write!(
            svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">"#,
            self.width, self.height, self.width, self.height,
        );
        if progress >= 1. {
            for stroke in &self.strokes {
                stroke.append_visible_path(stroke.length, &mut svg);
            }
        } else {
            let mut remaining = self.travel * f64::from(progress.clamp(0., 1.));
            for stroke in &self.strokes {
                if remaining <= 0. {
                    break;
                }
                stroke.append_visible_path(remaining.min(stroke.length), &mut svg);
                remaining -= stroke.length + PEN_LIFT;
            }
        }
        svg.push_str("</svg>");
        svg
    }

    fn rasterize(&self, renderer: &SvgRenderer, key: RasterKey) -> gpui::Result<Arc<RenderImage>> {
        let progress = f32::from_bits(key.progress);
        let svg = self.visible_svg(progress);
        let pixmap = renderer.render_pixmap(
            svg.as_bytes(),
            SvgSize::Size(size(
                DevicePixels(key.width as i32),
                DevicePixels(key.height as i32),
            )),
        )?;
        // resvg supplies premultiplied alpha coverage; GPUI RenderImage consumes
        // straight alpha. Recolor the mask while preserving every fractional edge
        // sample. This avoids dark halos on light ink and vice versa.
        let [r, g, b, opacity] = key.color.to_be_bytes();
        let mut pixels = Vec::with_capacity(pixmap.data().len());
        for pixel in pixmap.pixels() {
            let alpha = ((u16::from(pixel.alpha()) * u16::from(opacity) + 127) / 255) as u8;
            pixels.extend_from_slice(&[r, g, b, alpha]);
        }
        Ok(Arc::new(RenderImage::from_raw_pixels(
            pixmap.width(),
            pixmap.height(),
            ImagePixelFormat::Rgba8,
            pixels,
        )?))
    }

    pub(super) fn paint(
        &'static self,
        bounds: Bounds<Pixels>,
        progress: f32,
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        if progress <= 0. || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return;
        }

        let scale = window.scale_factor();
        // Match the destination image sprite's physical pixel rounding. SVG is
        // generated at that resolution, not stretched from a fixed bitmap.
        let (width, height) = raster_dimensions(bounds, scale);
        let key = RasterKey {
            artwork: self as *const Self as usize,
            width,
            height,
            progress: progress.clamp(0., 1.).to_bits(),
            color: u32::from(Rgba::from(color)),
        };

        // One current image per mounted ink element. No progress-indexed SVG
        // atlas/cache: GPUI's existing image residency pruning retires tiles
        // once their UI/presentation generations are no longer live.
        window.with_global_id("welcome-svg-raster".into(), |id, window| {
            window.with_element_state::<Option<RasterFrame>, _>(id, |previous, window| {
                let frame = match previous.flatten() {
                    Some(frame) if frame.key == key => Some(frame),
                    _ => match self.rasterize(&cx.svg_renderer(), key) {
                        Ok(image) => Some(RasterFrame { key, image }),
                        Err(error) => {
                            tracing::warn!("welcome SVG rasterization failed: {error}");
                            None
                        }
                    },
                };
                if let Some(frame) = &frame {
                    if let Err(error) = window.paint_image(
                        bounds,
                        Corners::all(px(0.)),
                        frame.image.clone(),
                        0,
                        false,
                    ) {
                        tracing::warn!("welcome SVG paint failed: {error}");
                    }
                }
                ((), frame)
            })
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RasterKey {
    artwork: usize,
    width: u32,
    height: u32,
    progress: u32,
    color: u32,
}

struct RasterFrame {
    key: RasterKey,
    image: Arc<RenderImage>,
}

fn raster_dimensions(bounds: Bounds<Pixels>, scale: f32) -> (u32, u32) {
    (
        (f32::from(bounds.size.width) * scale).ceil().max(1.) as u32,
        (f32::from(bounds.size.height) * scale).ceil().max(1.) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_svg_ribbons_are_complete_and_ordered() {
        for (source, count) in [(CN, 7), (TW, 7), (EN, 1)] {
            let lettering = Lettering::from_svg(source);
            assert_eq!(lettering.strokes.len(), count);
            for stroke in &lettering.strokes {
                assert!(stroke.rails.windows(2).all(|r| r[1].end > r[0].end));
                assert!(stroke.length.is_finite() && stroke.length > 0.);
            }
            let consumed: f64 = lettering.strokes.iter().map(|s| s.length).sum();
            assert!((lettering.travel - consumed - PEN_LIFT * (count - 1) as f64).abs() < 1e-8);
        }
    }
    fn raster_key(lettering: &Lettering, scale: f32, progress: f32) -> RasterKey {
        let height = 60. * 1.27;
        let width = height * lettering.aspect_ratio();
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), size(px(width), px(height)));
        let (width, height) = raster_dimensions(bounds, scale);
        RasterKey {
            artwork: 0,
            width,
            height,
            progress: progress.to_bits(),
            color: 0x191a1eff,
        }
    }

    #[test]
    fn visible_svg_preserves_original_outlines_and_antialiases_at_physical_dpi() {
        let renderer = SvgRenderer::new(Arc::new(()));
        for (source, original) in [
            (CN, include_str!("../../../../assets/artwork/welcome/zh-cn.svg")),
            (TW, include_str!("../../../../assets/artwork/welcome/zh-tw.svg")),
            (EN, include_str!("../../../../assets/artwork/welcome/en.svg")),
        ] {
            let artwork = Lettering::from_svg(source);
            let original = Element::parse(original.as_bytes()).unwrap();
            let complete = Element::parse(artwork.visible_svg(1.).as_bytes()).unwrap();
            let paths = |root: &Element| {
                root.children
                    .iter()
                    .filter_map(|node| node.as_element())
                    .filter(|el| el.name == "path")
                    .map(|el| el.attributes["d"].clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(paths(&complete), paths(&original));
            let empty = Element::parse(artwork.visible_svg(0.).as_bytes()).unwrap();
            assert!(paths(&empty).is_empty());
            for scale in [1., 1.25, 1.5, 2.] {
                let mut previous_coverage = 0_u64;
                for progress in [0., 0.25, 0.5, 0.75, 1.] {
                    let key = raster_key(&artwork, scale, progress);
                    let image = artwork.rasterize(&renderer, key).unwrap();
                    let pixels = image.as_bytes(0).unwrap();
                    let mut coverage = 0_u64;
                    let mut partial = 0_usize;
                    for rgba in pixels.chunks_exact(4) {
                        assert_eq!(rgba[..3], [25, 26, 30]); // straight-alpha, no halo
                        coverage += u64::from(rgba[3]);
                        partial += usize::from(rgba[3] > 0 && rgba[3] < 255);
                    }
                    if progress == 0. {
                        assert_eq!(coverage, 0);
                    } else {
                        assert!(coverage > previous_coverage);
                        assert!(partial > 0, "SVG edges must contain intermediate coverage");
                    }
                    previous_coverage = coverage;
                }
            }
        }
    }

    #[test]
    #[ignore = "manual CPU rasterization cost benchmark"]
    fn measure_svg_rasterization_cost() {
        let renderer = SvgRenderer::new(Arc::new(()));
        for (name, source) in [("Chinese", CN), ("English", EN)] {
            let artwork = Lettering::from_svg(source);
            for scale in [1., 1.25, 1.5, 2.] {
                let mut micros = Vec::new();
                for sample in 1..=120 {
                    let key = raster_key(&artwork, scale, sample as f32 / 120.);
                    let start = std::time::Instant::now();
                    let image = artwork.rasterize(&renderer, key).unwrap();
                    std::hint::black_box(image);
                    micros.push(start.elapsed().as_micros());
                }
                micros.sort_unstable();
                println!(
                    "{name} DPI={scale} p50={}us p95={}us p99={}us",
                    micros[60], micros[113], micros[118],
                );
            }
        }
    }
}
