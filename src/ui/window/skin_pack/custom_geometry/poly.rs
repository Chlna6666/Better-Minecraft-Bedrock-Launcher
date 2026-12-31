use image::DynamicImage;
use serde_json::Value;

mod triangle;

use self::triangle::tessellate;
use super::super::color::shade_layer_edge_color;
use super::super::geometry::{FaceGrid, QuadEdgeMask, push_quad_with_edges};
use super::json::{array2, array3, index_triplet};
use super::math::normalize;
use super::uv::texture_grid_count;
use super::{
    BonePoses, CustomGeometryPartBuilder, TextureSpace, ensure_capacity, sample_uv_color,
    transform_geometry_point_for_bone, transform_normal_for_bone,
};

const MAX_POLYGONS: usize = 100_000;
const UV_EPSILON: f32 = 0.0001;
const POSITION_EPSILON: f32 = 0.0001;
const NORMAL_DOT_MIN: f32 = 0.995;

#[derive(Clone, Copy)]
struct PolyMeshVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

pub(super) fn push_poly_mesh(
    image: &DynamicImage,
    texture_space: TextureSpace,
    poses: BonePoses<'_>,
    bone_name: Option<&str>,
    poly_mesh: &Value,
    builder: &mut CustomGeometryPartBuilder,
) -> Result<(), String> {
    let Some(polys) = poly_mesh.get("polys") else {
        return Ok(());
    };
    let read3 = |key: &str| {
        poly_mesh
            .get(key)?
            .as_array()?
            .iter()
            .map(|value| array3(Some(value)))
            .collect::<Option<Vec<_>>>()
    };
    let Some(positions) = read3("positions") else {
        return Ok(());
    };
    let normals = if poly_mesh.get("normals").is_some() {
        let Some(normals) = read3("normals") else {
            return Ok(());
        };
        normals
    } else {
        Vec::new()
    };
    let Some(uvs) = poly_mesh["uvs"].as_array().and_then(|values| {
        values
            .iter()
            .map(|value| array2(Some(value)))
            .collect::<Option<Vec<_>>>()
    }) else {
        return Ok(());
    };
    let normalized_uvs = poly_mesh
        .get("normalized_uvs")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let stride = match polys.as_str() {
        Some("tri_list") => Some(3),
        Some("quad_list") => Some(4),
        _ => None,
    };
    let count = if let Some(stride) = stride {
        if positions.len() % stride != 0
            || positions.len() != uvs.len()
            || (!normals.is_empty() && positions.len() != normals.len())
        {
            return Ok(());
        }
        positions.len() / stride
    } else if let Some(polys) = polys.as_array() {
        polys.len()
    } else {
        return Ok(());
    };
    let polygon = |index: usize| -> Option<Vec<PolyMeshVertex>> {
        if index >= count {
            return None;
        }
        let refs = if let Some(stride) = stride {
            (index * stride..(index + 1) * stride)
                .map(|i| [i, i, i])
                .collect::<Vec<_>>()
        } else {
            let values = polys.as_array()?.get(index)?.as_array()?;
            if !(3..=4).contains(&values.len()) {
                return None;
            }
            values
                .iter()
                .map(index_triplet)
                .collect::<Option<Vec<_>>>()?
        };
        parse_polygon_vertices(&refs, &positions, &normals, &uvs, bone_name, poses)
    };
    let mut index = 0;
    while index < count {
        builder.polygon_count = builder.polygon_count.saturating_add(1);
        if builder.polygon_count > MAX_POLYGONS {
            return Err(t!("SkinPreview.error.geometry_too_many_faces").to_string());
        }

        let Some(polygon_vertices) = polygon(index) else {
            index += 1;
            continue;
        };
        if polygon_vertices.len() < 3 {
            index += 1;
            continue;
        }

        if let Some(quad) = quad_from_polygon(&polygon_vertices) {
            push_quad(image, texture_space, normalized_uvs, quad, builder)?;
            index += 1;
            continue;
        }

        if let Some(next_vertices) = polygon(index + 1)
            && let Some(quad) = quad_from_triangle_pair(&polygon_vertices, &next_vertices)
        {
            builder.polygon_count = builder.polygon_count.saturating_add(1);
            if builder.polygon_count > MAX_POLYGONS {
                return Err(t!("SkinPreview.error.geometry_too_many_faces").to_string());
            }
            push_quad(image, texture_space, normalized_uvs, quad, builder)?;
            index += 2;
            continue;
        }

        push_polygon(
            image,
            texture_space,
            normalized_uvs,
            &polygon_vertices,
            builder,
        )?;
        index += 1;
    }

    Ok(())
}

fn parse_polygon_vertices(
    vertex_refs: &[[usize; 3]],
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    bone_name: Option<&str>,
    poses: BonePoses<'_>,
) -> Option<Vec<PolyMeshVertex>> {
    let mut polygon_vertices = Vec::with_capacity(vertex_refs.len());
    for &[position_index, normal_index, uv_index] in vertex_refs {
        let position = positions.get(position_index).copied()?;
        let uv = uvs.get(uv_index).copied()?;

        let position =
            transform_geometry_point_for_bone(poses.space.point(position), bone_name, poses);
        let normal = if normals.is_empty() {
            [0., 1., 0.]
        } else {
            transform_normal_for_bone(*normals.get(normal_index)?, bone_name, poses)
        };
        polygon_vertices.push(PolyMeshVertex {
            position,
            normal,
            uv,
        });
    }

    let polygon_vertices = deduplicate_vertices(polygon_vertices);
    (!polygon_vertices.is_empty()).then_some(polygon_vertices)
}

fn deduplicate_vertices(mut polygon_vertices: Vec<PolyMeshVertex>) -> Vec<PolyMeshVertex> {
    polygon_vertices.dedup_by(|current, previous| vertices_match(current, previous));
    if polygon_vertices
        .first()
        .zip(polygon_vertices.last())
        .is_some_and(|(first, last)| vertices_match(first, last))
    {
        polygon_vertices.pop();
    }
    polygon_vertices
}

fn push_polygon(
    image: &DynamicImage,
    texture_space: TextureSpace,
    normalized_uvs: bool,
    polygon_vertices: &[PolyMeshVertex],
    builder: &mut CustomGeometryPartBuilder,
) -> Result<(), String> {
    for index in 1..polygon_vertices.len().saturating_sub(1) {
        tessellate(
            image,
            texture_space,
            normalized_uvs,
            [
                polygon_vertices[0],
                polygon_vertices[index],
                polygon_vertices[index + 1],
            ],
            builder,
        )?;
    }

    Ok(())
}

fn push_quad(
    image: &DynamicImage,
    texture_space: TextureSpace,
    normalized_uvs: bool,
    quad: [PolyMeshVertex; 4],
    builder: &mut CustomGeometryPartBuilder,
) -> Result<(), String> {
    let Some((uv_min, uv_max)) = uv_bounds(&quad) else {
        return Ok(());
    };
    let grid = quad_grid(texture_space, normalized_uvs, uv_min, uv_max);
    let normal = average_normal(&quad);

    for pixel_y in 0..grid.height {
        for pixel_x in 0..grid.width {
            let u0 = pixel_x as f32 / grid.width as f32;
            let u1 = (pixel_x + 1) as f32 / grid.width as f32;
            let v0 = pixel_y as f32 / grid.height as f32;
            let v1 = (pixel_y + 1) as f32 / grid.height as f32;
            let uv = [
                interpolate_scalar(uv_min[0], uv_max[0], (u0 + u1) * 0.5),
                interpolate_scalar(uv_min[1], uv_max[1], (v0 + v1) * 0.5),
            ];
            let color = sample_uv_color(image, texture_space, uv, normalized_uvs);
            if color[3] == 0.0 {
                continue;
            }

            let corners = [
                interpolate_quad_position(quad, u0, v0),
                interpolate_quad_position(quad, u1, v0),
                interpolate_quad_position(quad, u1, v1),
                interpolate_quad_position(quad, u0, v1),
            ];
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

fn quad_grid(
    texture_space: TextureSpace,
    normalized_uvs: bool,
    uv_min: [f32; 2],
    uv_max: [f32; 2],
) -> FaceGrid {
    let uv_width = (uv_max[0] - uv_min[0]).abs();
    let uv_height = (uv_max[1] - uv_min[1]).abs();
    let texture_width = if normalized_uvs {
        uv_width * texture_space.width
    } else {
        uv_width
    };
    let texture_height = if normalized_uvs {
        uv_height * texture_space.height
    } else {
        uv_height
    };

    FaceGrid {
        width: texture_grid_count(texture_width, texture_space.preview_scale),
        height: texture_grid_count(texture_height, texture_space.preview_scale),
    }
}

fn interpolate_quad_position(quad: [PolyMeshVertex; 4], u: f32, v: f32) -> [f32; 3] {
    let top = interpolate3(quad[0].position, quad[1].position, u);
    let bottom = interpolate3(quad[3].position, quad[2].position, u);
    interpolate3(top, bottom, v)
}

fn interpolate3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        interpolate_scalar(a[0], b[0], t),
        interpolate_scalar(a[1], b[1], t),
        interpolate_scalar(a[2], b[2], t),
    ]
}

fn interpolate_scalar(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn average_normal(vertices: &[PolyMeshVertex; 4]) -> [f32; 3] {
    normalize([
        vertices.iter().map(|vertex| vertex.normal[0]).sum::<f32>() / 4.0,
        vertices.iter().map(|vertex| vertex.normal[1]).sum::<f32>() / 4.0,
        vertices.iter().map(|vertex| vertex.normal[2]).sum::<f32>() / 4.0,
    ])
}

fn quad_from_polygon(vertices: &[PolyMeshVertex]) -> Option<[PolyMeshVertex; 4]> {
    let unique_vertices = unique_vertices(vertices);
    quad_from_unique_vertices(&unique_vertices)
}

fn quad_from_triangle_pair(
    first: &[PolyMeshVertex],
    second: &[PolyMeshVertex],
) -> Option<[PolyMeshVertex; 4]> {
    if first.len() != 3 || second.len() != 3 {
        return None;
    }

    // Adjacent triangles can only replace one texture rectangle if their
    // common edge is the UV diagonal, not a shared boundary or overlapping
    // triangles. Retain the authored triangles otherwise.
    let shared: Vec<_> = first
        .iter()
        .filter(|a| second.iter().any(|b| vertices_match(a, b)))
        .collect();
    if shared.len() != 2
        || (shared[0].uv[0] - shared[1].uv[0]).abs() <= UV_EPSILON
        || (shared[0].uv[1] - shared[1].uv[1]).abs() <= UV_EPSILON
    {
        return None;
    }
    let mut vertices = Vec::with_capacity(6);
    vertices.extend_from_slice(first);
    vertices.extend_from_slice(second);
    let unique_vertices = unique_vertices(&vertices);
    quad_from_unique_vertices(&unique_vertices)
}

fn quad_from_unique_vertices(vertices: &[PolyMeshVertex]) -> Option<[PolyMeshVertex; 4]> {
    if vertices.len() != 4 || !normals_are_compatible(vertices) {
        return None;
    }

    let (uv_min, uv_max) = uv_bounds(vertices)?;
    let quad = [
        vertex_for_uv(vertices, [uv_min[0], uv_min[1]])?,
        vertex_for_uv(vertices, [uv_max[0], uv_min[1]])?,
        vertex_for_uv(vertices, [uv_max[0], uv_max[1]])?,
        vertex_for_uv(vertices, [uv_min[0], uv_max[1]])?,
    ];
    // A rectangular UV region does not prove the corresponding geometry
    // is affine. Bilinear interpolation would bend a trapezoid or a folded
    // wing away from its authored triangle surface. The fast quad path is
    // valid only when opposite corner sums match.
    if (0..3).any(|axis| {
        (quad[0].position[axis] + quad[2].position[axis]
            - quad[1].position[axis]
            - quad[3].position[axis])
            .abs()
            > POSITION_EPSILON
    }) {
        return None;
    }
    Some(quad)
}

fn unique_vertices(vertices: &[PolyMeshVertex]) -> Vec<PolyMeshVertex> {
    let mut unique_vertices = Vec::with_capacity(vertices.len());
    for vertex in vertices {
        if !unique_vertices
            .iter()
            .any(|candidate| vertices_match(candidate, vertex))
        {
            unique_vertices.push(*vertex);
        }
    }
    unique_vertices
}

fn vertex_for_uv(vertices: &[PolyMeshVertex], uv: [f32; 2]) -> Option<PolyMeshVertex> {
    vertices
        .iter()
        .find(|vertex| vec2_close(vertex.uv, uv, UV_EPSILON))
        .copied()
}

fn uv_bounds(vertices: &[PolyMeshVertex]) -> Option<([f32; 2], [f32; 2])> {
    let first = vertices.first()?;
    if !first.uv[0].is_finite() || !first.uv[1].is_finite() {
        return None;
    }

    let mut uv_min = first.uv;
    let mut uv_max = first.uv;
    for vertex in vertices.iter().skip(1) {
        if !vertex.uv[0].is_finite() || !vertex.uv[1].is_finite() {
            return None;
        }
        uv_min[0] = uv_min[0].min(vertex.uv[0]);
        uv_min[1] = uv_min[1].min(vertex.uv[1]);
        uv_max[0] = uv_max[0].max(vertex.uv[0]);
        uv_max[1] = uv_max[1].max(vertex.uv[1]);
    }

    if uv_max[0] - uv_min[0] <= UV_EPSILON || uv_max[1] - uv_min[1] <= UV_EPSILON {
        return None;
    }
    Some((uv_min, uv_max))
}

fn normals_are_compatible(vertices: &[PolyMeshVertex]) -> bool {
    let Some(first) = vertices.first() else {
        return false;
    };
    let normal = normalize(first.normal);
    vertices
        .iter()
        .all(|vertex| dot3(normal, normalize(vertex.normal)) >= NORMAL_DOT_MIN)
}

fn vertices_match(first: &PolyMeshVertex, second: &PolyMeshVertex) -> bool {
    vec3_close(first.position, second.position, POSITION_EPSILON)
        && vec2_close(first.uv, second.uv, UV_EPSILON)
}

fn vec2_close(first: [f32; 2], second: [f32; 2], epsilon: f32) -> bool {
    (first[0] - second[0]).abs() <= epsilon && (first[1] - second[1]).abs() <= epsilon
}

fn vec3_close(first: [f32; 3], second: [f32; 3], epsilon: f32) -> bool {
    (first[0] - second[0]).abs() <= epsilon
        && (first[1] - second[1]).abs() <= epsilon
        && (first[2] - second[2]).abs() <= epsilon
}

fn dot3(first: [f32; 3], second: [f32; 3]) -> f32 {
    first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
}
