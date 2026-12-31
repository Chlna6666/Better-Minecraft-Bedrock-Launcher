use super::*;

/// Packs the static GlobalParams WGSL ABI. The viewport is the physical
/// raster extent and target_origin is its top-left in stable content space.
/// Shared text shader ABI for normal frames and offscreen scroll writers.
pub(super) fn pack_text_raster_params(parameters: &RenderingParameters) -> [u8; TEXT_RASTER_UPLOAD_BYTES] {
    let mut bytes = [0; TEXT_RASTER_UPLOAD_BYTES];
    for (slot, value) in bytes[..16].chunks_exact_mut(4).zip(parameters.gamma_ratios) {
        slot.copy_from_slice(&value.to_ne_bytes());
    }
    bytes[16..20].copy_from_slice(&parameters.grayscale_enhanced_contrast.to_ne_bytes());
    bytes[20..24].copy_from_slice(&parameters.subpixel_enhanced_contrast.to_ne_bytes());
    bytes[24..28].copy_from_slice(&u32::from(parameters.is_bgr).to_ne_bytes());
    bytes
}

pub(super) fn pack_global_params(
    viewport: DrawableSize,
    premultiplied_alpha: bool,
    target_origin: [f32; 2],
) -> [u8; GLOBAL_UPLOAD_BYTES] {
    let mut params = [0; GLOBAL_UPLOAD_BYTES];
    params[0..4].copy_from_slice(&(viewport.width as f32).to_ne_bytes());
    params[4..8].copy_from_slice(&(viewport.height as f32).to_ne_bytes());
    params[8..12].copy_from_slice(&u32::from(premultiplied_alpha).to_ne_bytes());
    // 12..16: indexed animation flag; 16..24: frame-owned presentation clock.
    // Both are populated by their existing upload paths after static encoding.
    params[24..28].copy_from_slice(&target_origin[0].to_ne_bytes());
    params[28..32].copy_from_slice(&target_origin[1].to_ne_bytes());
    params
}

/// Reuse the frame's animation and presentation-clock ABI for a tile.
/// Only the projection and target alpha convention differ.
#[cfg(test)]
pub(super) fn pack_tile_globals(
    tile: gfx_core::RasterTile,
    frame_globals: &[u8],
) -> [u8; GLOBAL_UPLOAD_BYTES] {
    let mut params = pack_global_params(
        DrawableSize { width: tile.extent.width(), height: tile.extent.height() },
        true,
        [tile.origin.x as f32, tile.origin.y as f32],
    );
    params[12..24].copy_from_slice(&frame_globals[12..24]);
    params
}

#[cfg(test)]
pub(super) fn write_animation_binding(
    bytes: &mut Vec<u8>,
    animation_id: crate::SceneAnimationId,
    primitive_kind: AnimatedPrimitiveKind,
    primitive_index: u32,
) {
    let mut record = [0_u8; PACKED_ANIMATION_BINDING_BYTES];
    record[0..4].copy_from_slice(&animation_id.0.to_ne_bytes());
    record[4..8].copy_from_slice(&(primitive_kind as u32).to_ne_bytes());
    record[8..12].copy_from_slice(&primitive_index.to_ne_bytes());
    bytes.extend_from_slice(&record);
}

pub(super) fn write_animation_value(
    bytes: &mut Vec<u8>,
    animation_id: crate::SceneAnimationId,
    property: AnimationProperty,
    progress: f32,
    from: [f32; 4],
    to: [f32; 4],
) {
    let mut record = [0_u8; PACKED_ANIMATION_VALUE_BYTES];
    write_animation_value_at(&mut record, animation_id, property, progress, from, to);
    bytes.extend_from_slice(&record);
}

pub(super) fn write_animation_value_at(
    record: &mut [u8],
    animation_id: crate::SceneAnimationId,
    property: AnimationProperty,
    progress: f32,
    from: [f32; 4],
    to: [f32; 4],
) {
    debug_assert_eq!(record.len(), PACKED_ANIMATION_VALUE_BYTES);
    record.fill(0);
    record[0..4].copy_from_slice(&animation_id.0.to_ne_bytes());
    record[4..8].copy_from_slice(&(property as u32).to_ne_bytes());
    let progress = if progress.is_finite() { progress } else { 0.0 };
    record[8..12].copy_from_slice(&progress.to_ne_bytes());

    let mut offset = 16;
    for value in from.into_iter().chain(to) {
        record[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        offset += 4;
    }
    // The final 16 bytes are ABI padding and remain zeroed.
}

/// Packs a normalized Gaussian kernel as four sample pairs plus the center tap.
///
/// The old shader recomputed eight exponentials, four paired offsets, and normalization for every
/// fragment. These values depend only on the blur radius, so compute them once per pass on the CPU.
#[cfg(test)]
pub(super) fn write_backdrop_blur_pass(bytes: &mut Vec<u8>, radius: f32) {
    write_animated_blur_pass(bytes, radius, 0);
}

pub(super) fn write_animated_blur_pass(
    bytes: &mut Vec<u8>,
    radius: f32,
    animation_slot_plus_one: u32,
) {
    let radius = if radius.is_finite() {
        radius.max(1.0 / 4096.0)
    } else {
        1.0 / 4096.0
    };
    // CSS blur() measures the Gaussian standard deviation, not the kernel support.
    let sigma = radius;
    let support = 3.0 * sigma;
    if support > 8.0 {
        // The wide path needs continuous texel coverage on HiDPI surfaces. A
        // sparse 17-tap comb samples an isolated glyph several times rather
        // than integrating it. Precompute geometric weights once per pass.
        // Keep the central lobe dense while bounding the two-axis filter
        // cost. Retain unit spacing in the tail until it reaches its budget.
        let dense_count = support.floor().min(40.0);
        let tail_span = support.floor() - dense_count;
        let tail_count = tail_span.min(12.0);
        let tail_step = tail_span / tail_count.max(1.0);
        let tail_start = dense_count + 0.5 + tail_step * 0.5;
        let relative_tail_start = tail_start / sigma;
        let relative_tail_step = tail_step / sigma;
        let q = (-0.5 * sigma.recip().powi(2)).exp();
        let tail_ratio_step = (-relative_tail_step.powi(2)).exp();
        let tail_weight = tail_step * (-0.5 * relative_tail_start.powi(2)).exp();
        let tail_ratio =
            (-relative_tail_step * (relative_tail_start + 0.5 * relative_tail_step)).exp();
        for lane in [
            q, tail_ratio_step, dense_count, tail_count,
            tail_step, tail_start, tail_weight, tail_ratio, 1.0, 0.0,
        ] {
            write_f32_vec(bytes, lane);
        }
        write_u32_vec(bytes, animation_slot_plus_one);
        write_u32_vec(bytes, 0);
        return;
    }
    let gaussian = |distance: f32| {
        if distance > support {
            0.0
        } else {
            (-(distance * distance) / (2.0 * sigma * sigma).max(1e-8)).exp()
        }
    };

    let center_weight = gaussian(0.0);
    let mut offsets = [0.0_f32; 4];
    let mut pair_weights = [0.0_f32; 4];
    let mut weight_sum = center_weight;
    for pair in 0..4 {
        let tap0 = (pair * 2 + 1) as f32;
        let tap1 = (pair * 2 + 2) as f32;
        let weight0 = gaussian(tap0);
        let weight1 = gaussian(tap1);
        let pair_weight = weight0 + weight1;
        offsets[pair] = if pair_weight > 1e-8 {
            (tap0 * weight0 + tap1 * weight1) / pair_weight
        } else {
            tap0
        };
        pair_weights[pair] = pair_weight;
        weight_sum += pair_weight * 2.0;
    }

    let normalization = weight_sum.max(1e-8).recip();
    for offset in offsets {
        write_f32_vec(bytes, offset);
    }
    for weight in pair_weights {
        write_f32_vec(bytes, weight * normalization);
    }
    write_f32_vec(bytes, center_weight * normalization);
    write_f32_vec(bytes, 1.0);
    // center_and_pad.z is an ABI-stable padding lane for animation_slot + 1.
    write_u32_vec(bytes, animation_slot_plus_one);
    write_u32_vec(bytes, 0);
}

pub(super) fn write_backdrop_blur(
    bytes: &mut Vec<u8>,
    blur: &crate::PaintBackdropBlur,
    target_size: DrawableSize,
) {
    write_u32_vec(bytes, blur.order);
    write_u32_vec(bytes, u32::from(blur.downsample));
    write_u32_vec(bytes, u32::from(blur.levels.clamp(1, 6)));
    write_u32_vec(bytes, u32::from(blur.recompute_overlap));
    write_bounds_scaled(bytes, &blur.bounds);
    write_content_mask(bytes, &blur.content_mask);
    write_corners(bytes, &blur.corner_radii);
    write_hsla(
        bytes,
        blur.tint.unwrap_or_else(crate::Hsla::transparent_black),
    );
    write_f32_vec(bytes, blur.radius.0);
    write_f32_vec(bytes, blur.saturation);
    write_f32_vec(bytes, target_size.width as f32);
    write_f32_vec(bytes, target_size.height as f32);
    write_f32_vec(bytes, blur.opacity);
    // Shared compositor kind: 0 keeps the auxiliary 16-byte slot interpreted as HSLA tint.
    write_u32_vec(bytes, 0);
    for value in blur.lens {
        write_f32_vec(bytes, value);
    }
}

/// Packs an element blur into the shared blur primitive layout.
///
/// Element blur uses the same Gaussian and composite pipelines as backdrop blur, but its source
/// is the isolated content range rendered between the matching upload markers. The 16-byte tint
/// slot is unused for element blur, so reuse the shared record and store the source sampling bounds
/// there. The compositor kind distinguishes these layouts; element records disable the lens.
pub(super) fn write_paint_blur(
    bytes: &mut Vec<u8>,
    blur: &crate::PaintBlur,
    target_size: DrawableSize,
) {
    write_paint_blur_fields(
        bytes,
        blur.order,
        blur.bounds,
        blur.content_mask,
        blur.radius,
        blur.opacity,
        target_size,
    );
}

/// Encode a compositor/filter record without constructing a synthetic Scene.
/// Shader ABI is identical for real element filters and GPU-owned root color.
pub(super) fn write_paint_blur_fields(
    bytes: &mut Vec<u8>,
    order: crate::DrawOrder,
    bounds: crate::Bounds<crate::ScaledPixels>,
    content_mask: crate::ContentMask<crate::ScaledPixels>,
    radius: crate::ScaledPixels,
    opacity: f32,
    target_size: DrawableSize,
) {
    write_u32_vec(bytes, order);
    write_u32_vec(bytes, 1);
    write_u32_vec(bytes, 1);
    // Zero-radius compositor outputs are independent GPU targets: merging
    // them would clear one layer while another still samples its contents.
    write_u32_vec(bytes, u32::from(radius.0 <= 0.0));
    write_bounds_scaled(bytes, &bounds);
    write_content_mask(bytes, &content_mask);
    write_corners(bytes, &Default::default());
    write_bounds_scaled(bytes, &bounds);
    write_f32_vec(bytes, radius.0);
    write_f32_vec(bytes, 1.0);
    write_f32_vec(bytes, target_size.width as f32);
    write_f32_vec(bytes, target_size.height as f32);
    write_f32_vec(bytes, opacity);
    write_u32_vec(bytes, 1);
    bytes.extend_from_slice(&[0; 16]);
}

#[inline]
fn write_animation_slot_placeholder(bytes: &mut Vec<u8>) {
    // Scene batching has already consumed draw order. Nova's ordinary primitive shaders use this
    // first u32 exclusively as animation_slot, so emit the zero sentinel directly instead of
    // writing order and clearing every packed record in a second promotion pass.
    write_u32_vec(bytes, 0);
}

#[rustversion::attr(since(1.101), optimize(speed))]
pub(super) fn write_quad(bytes: &mut Vec<u8>, quad: &Quad) {
    write_animation_slot_placeholder(bytes);
    write_u32_vec(bytes, quad.border_style as u32);
    write_bounds_scaled(bytes, &quad.bounds);
    write_content_mask(bytes, &quad.content_mask);
    write_background(bytes, &quad.background);
    write_rgba(bytes, quad.border_color);
    write_corners(bytes, &quad.corner_radii);
    write_edges(bytes, &quad.border_widths);
}

pub(super) fn write_shadow(bytes: &mut Vec<u8>, shadow: &Shadow) {
    write_animation_slot_placeholder(bytes);
    write_f32_vec(bytes, shadow.blur_radius.0);
    write_bounds_scaled(bytes, &shadow.bounds);
    write_corners(bytes, &shadow.corner_radii);
    write_content_mask(bytes, &shadow.content_mask);
    write_rgba(bytes, shadow.color);
}

pub(super) fn write_path_rasterization_vertices(
    bytes: &mut Vec<u8>,
    vertices: &[crate::PathVertex_ScaledPixels],
    paint: &[u8],
) {
    debug_assert_eq!(paint.len() + 48, PACKED_PATH_RASTERIZATION_TRIANGLE_BYTES);
    let (triangles, remainder) = vertices.as_chunks::<3>();
    debug_assert!(remainder.is_empty(), "path geometry contains whole triangles");
    bytes.reserve(vertices.len() * PACKED_PATH_RASTERIZATION_VERTEX_BYTES);
    for triangle in triangles {
        let positions = triangle.each_ref().map(|vertex| {
            [
                vertex.xy_position.x.0,
                vertex.xy_position.y.0,
                vertex.st_position.x,
                vertex.st_position.y,
            ]
            .map(f32::to_ne_bytes)
        });
        bytes.extend_from_slice(positions.as_flattened().as_flattened());
        bytes.extend_from_slice(paint);
    }
}

pub(super) fn write_path_rasterization_paint(
    bytes: &mut Vec<u8>,
    background: &crate::Background,
    content_mask: &crate::ContentMask<crate::ScaledPixels>,
) {
    write_background(bytes, background);
    write_content_mask(bytes, content_mask);
}

pub(super) fn write_path_sprite(bytes: &mut Vec<u8>, bounds: &Bounds<crate::ScaledPixels>) {
    write_bounds_scaled(bytes, bounds);
}

#[rustversion::attr(since(1.101), optimize(speed))]
pub(super) fn write_monochrome_sprite(bytes: &mut Vec<u8>, sprite: &MonochromeSprite) {
    write_animation_slot_placeholder(bytes);
    write_u32_vec(bytes, sprite.pad);
    write_bounds_scaled(bytes, &sprite.bounds);
    write_content_mask(bytes, &sprite.content_mask);
    write_rgba(bytes, sprite.color);
    write_atlas_tile(bytes, &sprite.tile);
    write_transformation(bytes, &sprite.transformation);
}

#[rustversion::attr(since(1.101), optimize(speed))]
pub(super) fn write_polychrome_sprite(bytes: &mut Vec<u8>, sprite: &PolychromeSprite) {
    write_animation_slot_placeholder(bytes);
    write_u32_vec(bytes, sprite.sampling);
    write_u32_vec(bytes, u32::from(sprite.grayscale));
    write_f32_vec(bytes, sprite.opacity);
    write_bounds_scaled(bytes, &sprite.bounds);
    write_content_mask(bytes, &sprite.content_mask);
    write_corners(bytes, &sprite.corner_radii);
    write_atlas_tile(bytes, &sprite.tile);
    write_transformation(bytes, &sprite.transformation);
}

pub(super) fn write_underline(bytes: &mut Vec<u8>, underline: &Underline) {
    write_u32_vec(bytes, underline.order);
    write_u32_vec(bytes, underline.pad);
    write_bounds_scaled(bytes, &underline.bounds);
    write_content_mask(bytes, &underline.content_mask);
    write_rgba(bytes, underline.color);
    write_f32_vec(bytes, underline.thickness.0);
    write_u32_vec(bytes, underline.wavy);
}

pub(super) fn write_background(bytes: &mut Vec<u8>, background: &crate::Background) {
    let [a, b] = background.colors;
    bytes.extend_from_slice(
        [
            background.tag as u32,
            background.color_space as u32,
            background.solid.r.to_bits(),
            background.solid.g.to_bits(),
            background.solid.b.to_bits(),
            background.solid.a.to_bits(),
            background.gradient_angle_or_pattern_height.to_bits(),
            a.color.r.to_bits(),
            a.color.g.to_bits(),
            a.color.b.to_bits(),
            a.color.a.to_bits(),
            a.percentage.to_bits(),
            b.color.r.to_bits(),
            b.color.g.to_bits(),
            b.color.b.to_bits(),
            b.color.a.to_bits(),
            b.percentage.to_bits(),
            0,
        ]
        .map(u32::to_ne_bytes)
        .as_flattened(),
    );
}

pub(super) fn write_bounds_scaled(bytes: &mut Vec<u8>, bounds: &Bounds<crate::ScaledPixels>) {
    write_float4(bytes, [
        bounds.origin.x.0, bounds.origin.y.0, bounds.size.width.0, bounds.size.height.0,
    ]);
}

#[cfg(test)]
pub(super) fn write_bounds_device(bytes: &mut Vec<u8>, bounds: &Bounds<DevicePixels>) {
    write_i32_vec(bytes, bounds.origin.x.0);
    write_i32_vec(bytes, bounds.origin.y.0);
    write_i32_vec(bytes, bounds.size.width.0);
    write_i32_vec(bytes, bounds.size.height.0);
}

pub(super) fn write_corners(bytes: &mut Vec<u8>, corners: &crate::Corners<crate::ScaledPixels>) {
    write_float4(bytes, [
        corners.top_left.0, corners.top_right.0, corners.bottom_right.0, corners.bottom_left.0,
    ]);
}

pub(super) fn write_content_mask(
    bytes: &mut Vec<u8>,
    content_mask: &crate::ContentMask<crate::ScaledPixels>,
) {
    let a = &content_mask.bounds;
    let b = &content_mask.corner_bounds;
    let r = &content_mask.corner_radii;
    bytes.extend_from_slice(
        [
            a.origin.x.0,
            a.origin.y.0,
            a.size.width.0,
            a.size.height.0,
            b.origin.x.0,
            b.origin.y.0,
            b.size.width.0,
            b.size.height.0,
            r.top_left.0,
            r.top_right.0,
            r.bottom_right.0,
            r.bottom_left.0,
        ]
        .map(f32::to_ne_bytes)
        .as_flattened(),
    );
}

pub(super) fn write_edges(bytes: &mut Vec<u8>, edges: &crate::Edges<crate::ScaledPixels>) {
    write_float4(bytes, [edges.top.0, edges.right.0, edges.bottom.0, edges.left.0]);
}

pub(super) fn write_rgba(bytes: &mut Vec<u8>, color: crate::Rgba) {
    write_float4(bytes, [color.r, color.g, color.b, color.a]);
}

#[inline]
fn write_float4(bytes: &mut Vec<u8>, values: [f32; 4]) {
    bytes.extend_from_slice(values.map(f32::to_ne_bytes).as_flattened());
}

pub(super) fn write_hsla(bytes: &mut Vec<u8>, color: crate::Hsla) {
    write_f32_vec(bytes, color.h);
    write_f32_vec(bytes, color.s);
    write_f32_vec(bytes, color.l);
    write_f32_vec(bytes, color.a);
}

pub(super) fn write_atlas_tile(bytes: &mut Vec<u8>, tile: &AtlasTile) {
    // Device coordinates retain their signed bit representation in the
    // fixed-width native-endian shader record.
    bytes.extend_from_slice(
        [
            tile.texture_id.index,
            tile.texture_id.kind as u32,
            tile.tile_id.0,
            tile.padding,
            tile.bounds.origin.x.0 as u32,
            tile.bounds.origin.y.0 as u32,
            tile.bounds.size.width.0 as u32,
            tile.bounds.size.height.0 as u32,
        ]
        .map(u32::to_ne_bytes)
        .as_flattened(),
    );
}

pub(super) fn write_transformation(bytes: &mut Vec<u8>, transform: &crate::TransformationMatrix) {
    let [[a, b], [c, d]] = transform.rotation_scale;
    let [x, y] = transform.translation;
    bytes.extend_from_slice([a, b, c, d, x, y].map(f32::to_ne_bytes).as_flattened());
}

pub(super) fn write_u32_vec(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_ne_bytes());
}

#[cfg(test)]
fn write_i32_vec(bytes: &mut Vec<u8>, value: i32) {
    bytes.extend_from_slice(&value.to_ne_bytes());
}

pub(super) fn write_f32_vec(bytes: &mut Vec<u8>, value: f32) {
    bytes.extend_from_slice(&value.to_ne_bytes());
}

#[cfg(test)]
mod compositor_record_tests {
    use super::*;

    #[test]
    fn field_encoder_matches_element_blur_shader_abi() {
        let size = DrawableSize {
            width: 1280,
            height: 720,
        };
        let bounds = crate::bounds(
            crate::point(crate::ScaledPixels(12.0), crate::ScaledPixels(24.0)),
            crate::size(crate::ScaledPixels(300.0), crate::ScaledPixels(180.0)),
        );
        for radius in [0.0, 4.5] {
            let blur = crate::PaintBlur {
                order: 21,
                animation_id: None,
                layer_id: None,
                bounds,
                content_mask: crate::ContentMask::new(bounds),
                radius: crate::ScaledPixels(radius),
                opacity: 0.75,
                content: std::sync::Arc::new(crate::Scene::default()),
            };
            let mut element = Vec::new();
            write_paint_blur(&mut element, &blur, size);
            let mut direct = Vec::new();
            write_paint_blur_fields(
                &mut direct,
                blur.order,
                blur.bounds,
                blur.content_mask,
                blur.radius,
                blur.opacity,
                size,
            );
            assert_eq!(direct.len(), PACKED_BACKDROP_BLUR_BYTES);
            assert_eq!(direct, element);
        }
    }
}
