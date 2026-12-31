use image::DynamicImage;
use serde_json::Value;

use super::super::color::{Face, shade_layer_edge_color};
use super::super::geometry::{
    CuboidSize, FaceGrid, QuadEdgeMask, face_pixel_corners, push_quad_with_edges,
};
use super::json::array3;
use super::math::{add3, normal_from_corners, rotate_point_around};
use super::uv::{GeometryTextureRegion, cube_uv_regions, texture_grid_count};
use super::{
    BonePoses, CustomGeometryPartBuilder, TextureSpace, ensure_capacity, sample_uv_color,
    transform_geometry_point_for_bone,
};

const MAX_TEXELS: usize = 240_000;

pub(super) fn is_plane(cube: &Value) -> bool {
    array3(cube.get("size")).is_some_and(|size| zero_dimension_count(size) == 1)
}

pub(super) fn push_cube(
    image: &DynamicImage,
    texture_space: TextureSpace,
    poses: BonePoses<'_>,
    bone_name: Option<&str>,
    bone: &Value,
    cube: &Value,
    builder: &mut CustomGeometryPartBuilder,
) -> Result<(), String> {
    let Some(origin) = array3(cube.get("origin")) else {
        return Ok(());
    };
    let Some(size) = array3(cube.get("size")) else {
        return Ok(());
    };
    if zero_dimension_count(size) >= 2 {
        return Ok(());
    }
    let Some(uv) = cube.get("uv") else {
        return Ok(());
    };
    let Some(regions) = cube_uv_regions(uv, size) else {
        return Ok(());
    };

    let cuboid_size = CuboidSize {
        width: poses.space.length(size[0].abs()),
        height: poses.space.length(size[1].abs()),
        depth: poses.space.length(size[2].abs()),
    };
    let center = poses.space.point([
        origin[0] + size[0] * 0.5,
        origin[1] + size[1] * 0.5,
        origin[2] + size[2] * 0.5,
    ]);
    let pivot = cube
        .get("pivot")
        .and_then(|value| array3(Some(value)))
        .map(|pivot| poses.space.point(pivot))
        .unwrap_or(center);
    let cube_rotation = array3(cube.get("rotation")).unwrap_or([0.0, 0.0, 0.0]);
    let inflate = poses.space.length(inflate(bone, cube));
    let mirror = cube
        .get("mirror")
        .or_else(|| bone.get("mirror"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let faces = faces(size);
    let start = builder.vertices.len();
    let mut visible_faces = 0;
    for face in faces {
        let Some(region) = regions.region(*face, mirror) else {
            continue;
        };
        let face_start = builder.vertices.len();
        push_cube_face(
            image,
            texture_space,
            cuboid_size,
            *face,
            region,
            inflate,
            |point| {
                // Shared vanilla face helpers lay out a +Z-facing avatar. Pack models
                // face -Z: turn the local cube, not its bone pivot or the camera.
                let point = add3(center, [-point[0], point[1], -point[2]]);
                let point = rotate_point_around(point, pivot, cube_rotation);
                transform_geometry_point_for_bone(point, bone_name, poses)
            },
            builder,
        )?;
        if builder.vertices.len() > face_start {
            visible_faces += 1;
        }
    }

    if faces.len() == 2 && visible_faces == 1 {
        // Legacy skin packs often paint only one side of a zero-thickness
        // plane (e.g. tails and gills). Preserve the double-sided appearance
        // of that one surface. If both faces have authored texels, keep them
        // independent rather than painting both onto the same depth layer.
        let end = builder.vertices.len();
        let count = end - start;
        ensure_capacity(&builder.vertices, &builder.indices, count, count)?;
        for triangle in (start..end).step_by(3) {
            let base = builder.vertices.len() as u32;
            let a = builder.vertices[triangle];
            let b = builder.vertices[triangle + 1];
            let c = builder.vertices[triangle + 2];
            builder.vertices.extend([a, c, b]);
            builder.indices.extend([base, base + 1, base + 2]);
        }
    }

    Ok(())
}

pub(super) fn inflate(bone: &Value, cube: &Value) -> f32 {
    cube.get("inflate")
        .or_else(|| bone.get("inflate"))
        .and_then(Value::as_f64)
        .unwrap_or_default() as f32
}

fn push_cube_face(
    image: &DynamicImage,
    texture_space: TextureSpace,
    size: CuboidSize,
    face: Face,
    region: GeometryTextureRegion,
    inflate: f32,
    transform: impl Fn([f32; 3]) -> [f32; 3],
    builder: &mut CustomGeometryPartBuilder,
) -> Result<(), String> {
    let [uv_width, uv_height] = region.grid_size();
    let grid = FaceGrid {
        width: texture_grid_count(uv_width, texture_space.preview_scale),
        height: texture_grid_count(uv_height, texture_space.preview_scale),
    };
    let texel_count = (grid.width as usize).saturating_mul(grid.height as usize);
    builder.cube_texel_count = builder.cube_texel_count.saturating_add(texel_count);
    if builder.cube_texel_count > MAX_TEXELS {
        return Err("自定义皮肤 geometry.json cube 贴图面过多".to_string());
    }

    for pixel_y in 0..grid.height {
        for pixel_x in 0..grid.width {
            let uv = region.sample(
                (pixel_x as f32 + 0.5) / grid.width as f32,
                (pixel_y as f32 + 0.5) / grid.height as f32,
            );
            let color = sample_uv_color(image, texture_space, uv, false);
            if color[3] == 0.0 {
                continue;
            }

            let corners =
                face_pixel_corners(size, face, grid, pixel_x, pixel_y, inflate).map(&transform);
            let normal = normal_from_corners(corners);
            ensure_capacity(&builder.vertices, &builder.indices, 6, 6)?;
            push_quad_with_edges(
                &mut builder.vertices,
                &mut builder.indices,
                corners,
                shade_layer_edge_color(color, normal),
                QuadEdgeMask::NONE,
            );
        }
    }

    Ok(())
}

fn faces(size: [f32; 3]) -> &'static [Face] {
    match zero_dimension_axis(size) {
        Some(0) => &[Face::Right, Face::Left],
        Some(1) => &[Face::Top, Face::Bottom],
        Some(2) => &[Face::Front, Face::Back],
        _ => &[
            Face::Top,
            Face::Bottom,
            Face::Right,
            Face::Front,
            Face::Left,
            Face::Back,
        ],
    }
}

fn zero_dimension_count(size: [f32; 3]) -> usize {
    size.iter()
        .filter(|value| value.abs() <= f32::EPSILON)
        .count()
}

fn zero_dimension_axis(size: [f32; 3]) -> Option<usize> {
    (zero_dimension_count(size) == 1)
        .then(|| size.iter().position(|value| value.abs() <= f32::EPSILON))
        .flatten()
}
