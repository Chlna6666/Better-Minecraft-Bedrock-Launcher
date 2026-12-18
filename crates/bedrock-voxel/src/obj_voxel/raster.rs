use std::collections::HashMap;

use super::{ObjTriangle, ObjVoxelOptions, closest, cross, dot, subtract};
use crate::block_image::{ColorMemo, LabPalette, linear_srgb, srgb_linear};
use crate::obj_texture::{SourceTexture, TextureAlphaKind, sample};

/// Quantize only the triangle's orientation, not per-voxel RGB. This
/// amortizes construction across all triangles and bounds palette memory,
/// while retaining the exact weighted error for each cached orientation.
const NORMAL_PALETTE_STEPS: usize = 32;

pub(super) struct NormalPalettes {
    all: Vec<LabPalette>,
    opaque: Vec<LabPalette>,
}

impl NormalPalettes {
    pub(super) fn new(
        top: &[[f32; 3]],
        side: &[[f32; 3]],
        allowed_all: &[bool],
        allowed_opaque: &[bool],
    ) -> Self {
        let build = |allowed: &[bool]| {
            (0..=NORMAL_PALETTE_STEPS)
                .map(|bucket| {
                    let top_weight = bucket as f32 / NORMAL_PALETTE_STEPS as f32;
                    LabPalette::new_weighted(top, side, allowed, top_weight)
                })
                .collect::<Vec<_>>()
        };
        Self {
            all: build(allowed_all),
            opaque: build(allowed_opaque),
        }
    }

    fn nearest(
        &self,
        rgb: [u8; 3],
        bucket: usize,
        translucent: bool,
        memo: &mut ColorMemo,
    ) -> usize {
        let palette = if translucent {
            &self.all[bucket]
        } else {
            &self.opaque[bucket]
        };
        memo.nearest(rgb, bucket * 2 + usize::from(translucent), palette)
    }
}

fn normal_palette_bucket(normal: [f32; 3]) -> usize {
    let length_sq = dot(normal, normal);
    if length_sq <= f32::EPSILON {
        return 0;
    }
    let top_weight = (normal[1].abs() / length_sq.sqrt()).clamp(0.0, 1.0);
    (top_weight * NORMAL_PALETTE_STEPS as f32).round() as usize
}

/// Deterministic in-cell offsets for texture multisampling.
const TEXTURE_SAMPLE_OFFSETS: [[f32; 3]; 4] = [
    [-0.3, -0.3, -0.3],
    [0.3, -0.3, 0.3],
    [-0.3, 0.3, 0.3],
    [0.3, 0.3, -0.3],
];

// Preserve real transmission; cutout coverage must never select glass
// simply because a bilinear sample lands between a solid and empty texel.
const OPAQUE_ALPHA_CUTOFF: f32 = 250.0 / 255.0;
const CUTOUT_ALPHA_CUTOFF: u8 = 128;

fn uses_translucent_palette(
    alpha: f32,
    material_opacity: f32,
    alpha_kind: TextureAlphaKind,
) -> bool {
    material_opacity < OPAQUE_ALPHA_CUTOFF
        || (alpha_kind == TextureAlphaKind::Translucent && alpha < OPAQUE_ALPHA_CUTOFF)
}

fn straight_texture_color(
    premultiplied_rgb_sum: [f32; 3],
    alpha_sum: f32,
    sample_count: usize,
) -> [u8; 4] {
    // Normalize RGB by visible alpha, not by the total number of samples:
    // transparent pixels may contain black padding unrelated to the texture color.
    let visible_weight = (alpha_sum / 255.0).max(f32::EPSILON);
    [
        (premultiplied_rgb_sum[0] / visible_weight)
            .clamp(0.0, 255.0)
            .round() as u8,
        (premultiplied_rgb_sum[1] / visible_weight)
            .clamp(0.0, 255.0)
            .round() as u8,
        (premultiplied_rgb_sum[2] / visible_weight)
            .clamp(0.0, 255.0)
            .round() as u8,
        (alpha_sum / sample_count as f32).clamp(0.0, 255.0).round() as u8,
    ]
}

/// The closest eligible surface's palette index and distance from the cell center.
pub(super) struct SurfaceSample {
    /// Index into the caller's approved block palette.
    pub(super) candidate: usize,
    /// Squared distance in voxel coordinates, used to resolve overlapping surfaces.
    pub(super) distance: f32,
}

pub(super) fn rasterize_triangle(
    triangle: &ObjTriangle,
    minimum: [f32; 3],
    scale: f32,
    dimensions: [usize; 3],
    surface: &mut HashMap<usize, SurfaceSample>,
    normal_palettes: &NormalPalettes,
    memo: &mut ColorMemo,
    diffuse: [u8; 3],
    opacity: f32,
    texture: Option<&SourceTexture>,
    alpha_kind: TextureAlphaKind,
    options: ObjVoxelOptions,
) {
    if texture.is_none() && opacity * 255.0 < f32::from(options.alpha_threshold) {
        return;
    }
    let vertices = triangle
        .vertices
        .map(|vertex| [0, 1, 2].map(|axis| (vertex.position[axis] - minimum[axis]) * scale));
    let normal = cross(
        subtract(vertices[1], vertices[0]),
        subtract(vertices[2], vertices[0]),
    );
    // Smoothly account for angled source surfaces instead of switching the
    // entire candidate palette at a single normal-axis threshold.
    let normal_bucket = normal_palette_bucket(normal);
    let plain_block = if texture.is_none() && opacity * 255.0 >= f32::from(options.alpha_threshold)
    {
        Some(normal_palettes.nearest(
            diffuse,
            normal_bucket,
            uses_translucent_palette(opacity, opacity, TextureAlphaKind::Opaque),
            memo,
        ))
    } else {
        None
    };
    let bounds = [0, 1, 2].map(|axis| {
        let low = vertices
            .iter()
            .map(|vertex| vertex[axis])
            .fold(f32::INFINITY, f32::min);
        let high = vertices
            .iter()
            .map(|vertex| vertex[axis])
            .fold(f32::NEG_INFINITY, f32::max);
        (
            (low.floor() as i32 - 1).max(0) as usize,
            (high.ceil() as usize).min(dimensions[axis] - 1),
        )
    });
    visit_plane_band(vertices, bounds, |[x, y, z]| {
        if triangle_intersects_cell(vertices, [x as f32, y as f32, z as f32]) {
            let index = (z * dimensions[1] + y) * dimensions[0] + x;
            let (_, distance) =
                closest::sample(vertices, [x as f32 + 0.5, y as f32 + 0.5, z as f32 + 0.5]);
            if surface
                .get(&index)
                .is_some_and(|sample| distance > sample.distance)
            {
                return;
            }
            let block = if let Some(texture) = texture {
                // Resolve four in-cell texture samples. Weight RGB by coverage
                // so the transparent padding in hair/clothing masks cannot
                // introduce dark fringe colors or falsely select glass.
                let mut color_sum = [0.0f32; 3];
                let mut alpha_sum = 0.0f32;
                for offset in TEXTURE_SAMPLE_OFFSETS {
                    let point = [
                        x as f32 + 0.5 + offset[0],
                        y as f32 + 0.5 + offset[1],
                        z as f32 + 0.5 + offset[2],
                    ];
                    let (sample_weights, _) = closest::sample(vertices, point);
                    let uv = sample_uv(triangle, sample_weights);
                    let color = sample(texture, uv);
                    let sample_alpha = f32::from(color[3]) / 255.0;
                    for channel in 0..3 {
                        color_sum[channel] += f32::from(color[channel]) * sample_alpha;
                    }
                    alpha_sum += f32::from(color[3]);
                }
                let pixel =
                    straight_texture_color(color_sum, alpha_sum, TEXTURE_SAMPLE_OFFSETS.len());
                let alpha = f32::from(pixel[3]) / 255.0 * opacity;
                let threshold = if alpha_kind == TextureAlphaKind::Cutout {
                    options.alpha_threshold.max(CUTOUT_ALPHA_CUTOFF)
                } else {
                    options.alpha_threshold
                };
                if alpha * 255.0 < f32::from(threshold) {
                    return;
                }
                // Alpha only selects translucency. Keep the straight
                // texture color: compositing a white backdrop here
                // washed out every semi-transparent texel and made the
                // converted model far paler than its source.
                // Match the actual source color. Periodic ordered
                // dithering shifts neighbouring voxels by up to 16
                // RGB code points, producing artificial checkerboard
                // and horizontal stippling on smooth pale textures.
                let rgb = [0, 1, 2].map(|channel| {
                    linear_srgb(srgb_linear(pixel[channel]) * srgb_linear(diffuse[channel]))
                });
                normal_palettes.nearest(
                    rgb,
                    normal_bucket,
                    uses_translucent_palette(alpha, opacity, alpha_kind),
                    memo,
                )
            } else {
                let Some(block) = plain_block else {
                    return;
                };
                block
            };
            if surface.get(&index).is_some_and(|sample| {
                distance.total_cmp(&sample.distance).is_eq() && block >= sample.candidate
            }) {
                return;
            }
            surface.insert(
                index,
                SurfaceSample {
                    candidate: block,
                    distance,
                },
            );
        }
    });
}

/// Conservative broad phase. Large diagonal triangles should visit surface work,
/// not every voxel in their 3D AABB. The original f32 SAT remains authoritative.
/// Scaled coordinates are <= 385. The extra 1024 in projection units bounds
/// accumulated f32 error in the legacy centered vertices, cross and dot; on
/// tiny/near-degenerate triangles this simply admits the entire AABB.
fn visit_plane_band(
    vertices: [[f32; 3]; 3],
    bounds: [(usize, usize); 3],
    mut visit: impl FnMut([usize; 3]),
) {
    let n = array_normal(vertices);
    let sweep = (0..3)
        .max_by(|&a, &b| n[a].abs().total_cmp(&n[b].abs()))
        .unwrap_or(0);
    let [i, j] = [(sweep + 1) % 3, (sweep + 2) % 3];
    let half = 0.5 * n.iter().map(|v| v.abs()).sum::<f64>();
    let plane = (0..3)
        .map(|a| f64::from(vertices[0][a]) * n[a])
        .sum::<f64>();
    // Keep small raster boxes on the simple path (no division in a microtriangle).
    let narrow = n[sweep].abs() > 1e-6 && bounds[sweep].1.saturating_sub(bounds[sweep].0) >= 8;
    let mut cell = [0; 3];
    for b in bounds[j].0..=bounds[j].1 {
        cell[j] = b;
        for a in bounds[i].0..=bounds[i].1 {
            cell[i] = a;
            let (mut low, mut high) = bounds[sweep];
            if narrow {
                let center =
                    (plane - (a as f64 + 0.5) * n[i] - (b as f64 + 0.5) * n[j]) / n[sweep] - 0.5;
                let pad = (half * 1.000_1 + 1024.) / n[sweep].abs();
                low = low.max((center - pad).floor().max(0.) as usize);
                let upper = center + pad;
                if upper < 0. {
                    continue;
                }
                high = high.min(upper.ceil() as usize);
            }
            for c in low..=high {
                cell[sweep] = c;
                visit(cell);
            }
        }
    }
}

fn array_normal([a, b, c]: [[f32; 3]; 3]) -> [f64; 3] {
    let edge = |v: [f32; 3]| std::array::from_fn::<_, 3, _>(|i| f64::from(v[i]) - f64::from(a[i]));
    let [a, b] = [edge(b), edge(c)];
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sample_uv(triangle: &ObjTriangle, weights: [f32; 3]) -> [f32; 2] {
    let uvs = triangle
        .vertices
        .map(|vertex| vertex.uv.unwrap_or([0.0; 2]));
    [0, 1].map(|axis| {
        (0..3)
            .map(|index| uvs[index][axis] * weights[index])
            .sum::<f32>()
    })
}

fn triangle_intersects_cell(vertices: [[f32; 3]; 3], cell: [f32; 3]) -> bool {
    let centered = vertices.map(|vertex| [0, 1, 2].map(|axis| vertex[axis] - cell[axis] - 0.5));
    let edges = [
        subtract(centered[1], centered[0]),
        subtract(centered[2], centered[1]),
        subtract(centered[0], centered[2]),
    ];
    let normal = cross(edges[0], edges[1]);
    let axes = [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        normal,
        [0.0, edges[0][2], -edges[0][1]],
        [-edges[0][2], 0.0, edges[0][0]],
        [edges[0][1], -edges[0][0], 0.0],
        [0.0, edges[1][2], -edges[1][1]],
        [-edges[1][2], 0.0, edges[1][0]],
        [edges[1][1], -edges[1][0], 0.0],
        [0.0, edges[2][2], -edges[2][1]],
        [-edges[2][2], 0.0, edges[2][0]],
        [edges[2][1], -edges[2][0], 0.0],
    ];
    axes.into_iter().all(|axis| {
        if dot(axis, axis) <= 1e-12 {
            return true;
        }
        let projected = centered.map(|vertex| dot(vertex, axis));
        let radius = 0.5 * axis.iter().map(|component| component.abs()).sum::<f32>();
        let tolerance = 1e-5 * radius.max(1.0);
        projected.iter().copied().fold(f32::INFINITY, f32::min) <= radius + tolerance
            && projected.iter().copied().fold(f32::NEG_INFINITY, f32::max) >= -radius - tolerance
    })
}

#[cfg(test)]
mod raster_alpha_tests {
    use super::{
        CUTOUT_ALPHA_CUTOFF, ColorMemo, NormalPalettes, normal_palette_bucket,
        straight_texture_color, uses_translucent_palette,
    };
    use crate::block_image::oklab;
    use crate::obj_texture::TextureAlphaKind;

    #[test]
    fn plane_band_preserves_all_original_sat_hits() {
        use super::{triangle_intersects_cell, visit_plane_band};
        let side = 58;
        let n = side as f32;
        let mut seed = 42_u32;
        let mut coord = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 * n / (1_u32 << 24) as f32
        };
        let bounds = [(0, side - 1); 3];
        let index = |[x, y, z]: [usize; 3]| x + (y + z * side) * side;
        for triangle in [
            [[0., 0., 0.], [n - 1., n - 1., 0.], [n - 2., 0.01, n - 1.]],
            [
                [0., 0., 0.],
                [n - 1., n - 1., n - 1.],
                [n - 2., n - 2., n - 2. + 0.0002],
            ],
            [[0., 8., 0.], [n - 1., 8., 0.], [0.42, 8., n - 1.]],
        ]
        .into_iter()
        .chain((0..10).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| coord()))))
        {
            let mut reachable = vec![false; side.pow(3)];
            visit_plane_band(triangle, bounds, |p| reachable[index(p)] = true);
            for z in 0..side {
                for y in 0..side {
                    for x in 0..side {
                        if triangle_intersects_cell(triangle, [x as f32, y as f32, z as f32]) {
                            assert!(
                                reachable[index([x, y, z])],
                                "triangle {triangle:?}, cell {x},{y},{z}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn angled_surfaces_interpolate_palette_selection_and_preserve_culling() {
        // The candidates exchange their top and side colors. The selected
        // block should change gradually with slope, rather than at the
        // old 'Y is largest normal component' boundary.
        let white = oklab([255, 255, 255]);
        let dark = oklab([15, 15, 15]);
        let top = [white, dark];
        let side = [dark, white];
        let palettes = NormalPalettes::new(&top, &side, &[true, true], &[true, false]);
        let side_bucket = normal_palette_bucket([1.0, 0.0, 0.0]);
        let top_bucket = normal_palette_bucket([0.0, 1.0, 0.0]);
        let shallow_bucket = normal_palette_bucket([1.0, 0.35, 0.0]);
        let steep_bucket = normal_palette_bucket([0.35, 1.0, 0.0]);
        assert_eq!(side_bucket, 0);
        assert_eq!(top_bucket, 32);
        assert_eq!(
            palettes.nearest(
                [255, 255, 255],
                side_bucket,
                true,
                &mut ColorMemo::default()
            ),
            1
        );
        assert_eq!(
            palettes.nearest([255, 255, 255], top_bucket, true, &mut ColorMemo::default()),
            0
        );
        assert_eq!(
            palettes.nearest(
                [255, 255, 255],
                shallow_bucket,
                true,
                &mut ColorMemo::default()
            ),
            1
        );
        assert_eq!(
            palettes.nearest(
                [255, 255, 255],
                steep_bucket,
                true,
                &mut ColorMemo::default()
            ),
            0
        );
        assert_eq!(
            palettes.nearest(
                [255, 255, 255],
                side_bucket,
                false,
                &mut ColorMemo::default()
            ),
            0
        );
        assert_eq!(normal_palette_bucket([0.0, -1.0, 0.0]), top_bucket);
    }

    #[test]
    fn transparent_padding_does_not_darken_opaque_texture_colors() {
        // Three opaque white texels and one transparent black texel are
        // still white; the fourth texel only reduces coverage.
        let pixel = straight_texture_color([765.0; 3], 765.0, 4);
        assert_eq!(pixel, [255, 255, 255, 191]);
    }

    #[test]
    fn alpha_mask_coverage_is_not_translucent_glass() {
        assert_eq!(CUTOUT_ALPHA_CUTOFF, 128);
        assert!(!uses_translucent_palette(0.5, 1.0, TextureAlphaKind::Cutout));
        assert!(!uses_translucent_palette(0.5, 1.0, TextureAlphaKind::Opaque));
        assert!(uses_translucent_palette(0.5, 1.0, TextureAlphaKind::Translucent));
        assert!(uses_translucent_palette(1.0, 0.5, TextureAlphaKind::Cutout));
    }
}
