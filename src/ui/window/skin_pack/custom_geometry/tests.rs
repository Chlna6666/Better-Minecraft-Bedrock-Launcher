use super::*;
use crate::ui::window::skin_pack::custom_geometry::{PREVIEW_FEET_Y, PREVIEW_HEAD_TOP_Y};
use image::{ImageBuffer, Rgba};
use serde_json::json;

#[test]
fn legacy_poly_mesh_quad_generates_textured_mesh() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255, 0, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "bones": [{
                "name": "body",
                "poly_mesh": {
                    "normalized_uvs": true,
                    "positions": [
                        [0.0, 16.0, 0.0],
                        [1.0, 16.0, 0.0],
                        [1.0, 17.0, 0.0],
                        [0.0, 17.0, 0.0]
                    ],
                    "normals": [[0.0, 0.0, 1.0]],
                    "uvs": [
                        [0.0, 0.0],
                        [0.5, 0.0],
                        [0.5, 0.5],
                        [0.0, 0.5]
                    ],
                    "polys": [
                        [[0, 0, 0], [1, 0, 1], [2, 0, 2], [3, 0, 3]]
                    ]
                }
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("custom geometry should produce mesh");

    assert!(mesh_vertex_count(&mesh) > 0);
    assert!(mesh_index_count(&mesh) > 0);
    assert!(
        mesh.parts
            .iter()
            .all(|part| part.vertices.iter().all(|vertex| vertex.color[3] <= 1.0))
    );
}

#[test]
fn adjacent_poly_mesh_triangles_render_as_texel_quads() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255, 0, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "bones": [{
                "name": "body",
                "poly_mesh": {
                    "normalized_uvs": true,
                    "positions": [
                        [0.0, 16.0, 0.0],
                        [2.0, 16.0, 0.0],
                        [0.0, 18.0, 0.0],
                        [2.0, 18.0, 0.0]
                    ],
                    "normals": [[0.0, 0.0, 1.0]],
                    "uvs": [
                        [0.0, 0.0],
                        [0.5, 0.0],
                        [0.0, 0.5],
                        [0.5, 0.5]
                    ],
                    "polys": [
                        [[0, 0, 0], [1, 0, 1], [2, 0, 2], [2, 0, 2]],
                        [[1, 0, 1], [3, 0, 3], [2, 0, 2], [2, 0, 2]]
                    ]
                }
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("custom geometry should produce mesh");

    assert_eq!(mesh_vertex_count(&mesh), 24);
    assert_eq!(mesh_index_count(&mesh), 24);
}

#[test]
fn normalized_poly_mesh_uvs_use_bottom_origin_v_axis() {
    let mut image = ImageBuffer::from_pixel(4, 4, Rgba([0, 0, 0, 0]));
    for x in 0..4 {
        image.put_pixel(x, 3, Rgba([255, 0, 0, 255]));
    }
    let image = DynamicImage::ImageRgba8(image);
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "bones": [{
                "name": "body",
                "poly_mesh": {
                    "normalized_uvs": true,
                    "positions": [
                        [0.0, 16.0, 0.0],
                        [1.0, 16.0, 0.0],
                        [1.0, 17.0, 0.0],
                        [0.0, 17.0, 0.0]
                    ],
                    "normals": [[0.0, 0.0, 1.0]],
                    "uvs": [
                        [0.0, 0.1],
                        [0.5, 0.1],
                        [0.5, 0.2],
                        [0.0, 0.2]
                    ],
                    "polys": [
                        [[0, 0, 0], [1, 0, 1], [2, 0, 2], [3, 0, 3]]
                    ]
                }
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("bottom-origin normalized UVs should sample nontransparent pixels");

    assert!(mesh_vertex_count(&mesh) > 0);
    assert!(mesh_index_count(&mesh) > 0);
    assert!(
        mesh.parts
            .iter()
            .all(|part| part.vertices.iter().all(|vertex| vertex.color[3] <= 1.0))
    );
}

#[test]
fn poly_mesh_samples_texture_inside_triangle() {
    let mut image = ImageBuffer::from_pixel(4, 4, Rgba([0, 0, 0, 0]));
    image.put_pixel(1, 2, Rgba([255, 0, 0, 255]));
    let image = DynamicImage::ImageRgba8(image);
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "bones": [{
                "name": "body",
                "poly_mesh": {
                    "normalized_uvs": true,
                    "positions": [
                        [0.0, 16.0, 0.0],
                        [4.0, 16.0, 0.0],
                        [0.0, 20.0, 0.0]
                    ],
                    "normals": [[0.0, 0.0, 1.0]],
                    "uvs": [
                        [0.0, 0.0],
                        [1.0, 0.0],
                        [0.0, 1.0]
                    ],
                    "polys": [
                        [[0, 0, 0], [1, 0, 1], [2, 0, 2]]
                    ]
                }
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("interior texture pixels should generate visible mesh");

    assert!(mesh_vertex_count(&mesh) > 0);
    assert!(mesh_index_count(&mesh) > 0);
}

#[test]
fn modern_cube_geometry_generates_textured_faces() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(64, 64, Rgba([0, 255, 0, 255])));
    let geometry = json!({
        "format_version": "1.12.0",
        "minecraft:geometry": [{
            "description": {
                "identifier": "geometry.test",
                "texture_width": 64,
                "texture_height": 64
            },
            "bones": [{
                "name": "body",
                "pivot": [0.0, 12.0, 0.0],
                "cubes": [{
                    "origin": [-4.0, 12.0, -2.0],
                    "size": [8.0, 12.0, 4.0],
                    "uv": [16.0, 16.0]
                }]
            }]
        }]
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom cube geometry should parse")
        .expect("custom cube geometry should produce mesh");

    assert!(mesh_vertex_count(&mesh) > 0);
    assert!(mesh_index_count(&mesh) > 0);
}

#[test]
fn zero_depth_cube_geometry_generates_plane_from_unshifted_uv() {
    let mut image = ImageBuffer::from_pixel(4, 4, Rgba([0, 0, 0, 0]));
    image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    let image = DynamicImage::ImageRgba8(image);
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "texturewidth": 4,
            "textureheight": 4,
            "bones": [{
                "name": "body",
                "cubes": [{
                    "origin": [0.0, 16.0, 0.0],
                    "size": [1.0, 1.0, 0.0],
                    "uv": [0.0, 0.0]
                }]
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom cube geometry should parse")
        .expect("zero-depth cube should produce a plane mesh");

    assert_eq!(mesh_vertex_count(&mesh), 12);
    assert_eq!(mesh_index_count(&mesh), 12);
}

#[test]
fn player_limb_geometry_uses_limb_animation_binding() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255, 0, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "bones": [{
                "name": "body",
                "pivot": [0.0, 24.0, 0.0]
            }, {
                "name": "leftArm",
                "parent": "body",
                "pivot": [5.0, 22.0, 0.0],
                "poly_mesh": {
                    "normalized_uvs": true,
                    "positions": [
                        [4.0, 16.0, 0.0],
                        [6.0, 16.0, 0.0],
                        [6.0, 18.0, 0.0],
                        [4.0, 18.0, 0.0]
                    ],
                    "normals": [[0.0, 0.0, 1.0]],
                    "uvs": [
                        [0.0, 0.0],
                        [0.5, 0.0],
                        [0.5, 0.5],
                        [0.0, 0.5]
                    ],
                    "polys": [
                        [[0, 0, 0], [1, 0, 1], [2, 0, 2], [3, 0, 3]]
                    ]
                }
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("custom geometry should produce mesh");

    let part = mesh
        .parts
        .iter()
        .find(|part| part.role == CustomGeometryBoneRole::LeftArm)
        .expect("left arm geometry should be grouped as a left arm");

    let space = ModelSpace::fit(GeometryBounds {
        min: [-6.0, 16.0, 0.0],
        max: [-4.0, 18.0, 0.0],
    });
    assert_point_near(part.pivot, space.point([5.0, 22.0, 0.0]));
    assert!(!part.vertices.is_empty());
    assert!(!part.indices.is_empty());
}

#[test]
fn authored_geometry_is_fitted_into_the_preview_player_box() {
    // A player-shaped model authored at the 32-unit Bedrock player height.
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(64, 64, Rgba([0, 255, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "texturewidth": 64,
            "textureheight": 64,
            "bones": [{
                "name": "body",
                "pivot": [0.0, 24.0, 0.0],
                "cubes": [{
                    "origin": [-4.0, 12.0, -2.0],
                    "size": [8.0, 12.0, 4.0],
                    "uv": [16.0, 16.0]
                }]
            }, {
                "name": "head",
                "parent": "body",
                "pivot": [0.0, 24.0, 0.0],
                "cubes": [{
                    "origin": [-4.0, 24.0, -4.0],
                    "size": [8.0, 8.0, 8.0],
                    "uv": [0.0, 0.0]
                }]
            }, {
                "name": "leftLeg",
                "parent": "body",
                "pivot": [2.0, 12.0, 0.0],
                "cubes": [{
                    "origin": [0.0, 0.0, -2.0],
                    "size": [4.0, 12.0, 4.0],
                    "uv": [0.0, 16.0]
                }]
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("custom geometry should produce mesh");
    let (min_y, max_y) = mesh_vertical_extent(&mesh);

    assert!(
        (min_y - PREVIEW_FEET_Y).abs() < 0.001,
        "authored feet should rest on the preview ground, got {min_y}",
    );
    assert!(
        (max_y - PREVIEW_HEAD_TOP_Y).abs() < 0.001,
        "authored head top should reach the preview head top, got {max_y}",
    );
}

#[test]
fn oversized_authored_geometry_stays_inside_the_preview_player_box() {
    // The 4D packs author models taller than the vanilla 32-unit player.
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(64, 64, Rgba([0, 255, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.test": {
            "texturewidth": 64,
            "textureheight": 64,
            "bones": [{
                "name": "head",
                "pivot": [0.0, 26.48, -0.24],
                "cubes": [{
                    "origin": [-6.0, 23.74, -5.0],
                    "size": [13.0, 13.0, 10.4],
                    "uv": [0.0, 0.0]
                }]
            }, {
                "name": "leftLeg",
                "parent": "head",
                "pivot": [1.76, 16.88, 0.0],
                "cubes": [{
                    "origin": [-0.83, 0.02, -3.27],
                    "size": [5.08, 17.72, 5.11],
                    "uv": [0.0, 16.0]
                }]
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .expect("custom geometry should parse")
        .expect("custom geometry should produce mesh");
    let (min_y, max_y) = mesh_vertical_extent(&mesh);

    assert!(
        (min_y - PREVIEW_FEET_Y).abs() < 0.001,
        "oversized authored feet should rest on the preview ground, got {min_y}",
    );
    assert!(
        (max_y - PREVIEW_HEAD_TOP_Y).abs() < 0.001,
        "oversized authored geometry should fit the preview head top, got {max_y}",
    );
}

fn mesh_vertical_extent(mesh: &CustomGeometryMesh) -> (f32, f32) {
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for part in &mesh.parts {
        for vertex in &part.vertices {
            min_y = min_y.min(vertex.position[1]);
            max_y = max_y.max(vertex.position[1]);
        }
    }
    (min_y, max_y)
}

fn vertex_axis_extents(mesh: &CustomGeometryMesh, axis: usize) -> (f32, f32) {
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for part in &mesh.parts {
        for vertex in &part.vertices {
            min = min.min(vertex.position[axis]);
            max = max.max(vertex.position[axis]);
        }
    }
    (min, max)
}

/// The wolf skin pack rotates its torso bone 90° around X so its unrotated slab
/// (origin [-5, 0, 8], size [8, 6, 7], pivot [-1, 0, 1]) lies along the body. Bedrock's
/// positive X rotation must pitch the slab toward -Z, not underground.
#[test]
fn bedrock_positive_x_rotation_keeps_the_wolf_torso_above_ground() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(64, 64, Rgba([0, 255, 0, 255])));
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.wolf": {
            "texturewidth": 64,
            "textureheight": 64,
            "bones": [{
                "name": "waist",
                "pivot": [0.0, 0.0, 0.0]
            }, {
                "name": "body",
                "parent": "waist",
                "pivot": [0.0, 10.0, 2.0],
                "cubes": [{
                    "origin": [-2.0, 4.0, 7.0],
                    "size": [2.0, 8.0, 2.0],
                    "uv": [9.0, 18.0]
                }]
            }, {
                "name": "bodyArmor",
                "parent": "body",
                "pivot": [-1.0, 0.0, 1.0],
                "rotation": [90.0, 0.0, 0.0],
                "cubes": [{
                    "origin": [-5.0, 0.0, 8.0],
                    "size": [8.0, 6.0, 7.0],
                    "uv": [21.0, 0.0]
                }]
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.wolf")
        .expect("wolf geometry should parse")
        .expect("wolf geometry should produce mesh");

    // With the corrected sign the rotated torso keeps its authored extents
    // (7 thick in Y, 16 deep in Z, mapped into the preview box). The broken sign
    // flipped the slab underground and stretched the preview to absorb it.
    let (min_y, max_y) = mesh_vertical_extent(&mesh);
    assert!(
        min_y >= PREVIEW_FEET_Y - 0.001 && max_y <= PREVIEW_HEAD_TOP_Y + 0.001,
        "wolf torso must stay inside the preview box, got y {min_y}..{max_y}",
    );
    // ModelSpace::fit scales every axis uniformly by the height ratio (authored height
    // 10 -> scale 2), so the authored z envelope -5..9 doubles to -10..18. The broken
    // sign instead rotated the slab underground and collapsed this envelope.
    let (min_z, max_z) = vertex_axis_extents(&mesh, 2);
    assert!(
        (min_z + 10.0).abs() < 0.001 && (max_z - 18.0).abs() < 0.001,
        "wolf parts must keep the uniform-scaled authored depth, got {min_z}..{max_z}",
    );
}

/// The horse tail hangs from a bone rotated -80.34° around X. With the broken sign the tail
/// swung above the head; with the corrected sign it hangs behind the body.
#[test]
fn bedrock_negative_x_rotation_hangs_the_horse_tail_behind_the_body() {
    let mut atlas = ImageBuffer::from_pixel(128, 128, Rgba([0, 255, 0, 255]));
    for y in 3..14 {
        for x in 24..44 {
            atlas.put_pixel(x, y, Rgba([255, 0, 0, 255]));
        }
    }
    let image = DynamicImage::ImageRgba8(atlas);
    let geometry = json!({
        "format_version": "1.8.0",
        "geometry.horse": {
            "texturewidth": 128,
            "textureheight": 128,
            "bones": [{
                "name": "body",
                "pivot": [0.0, 13.0, 9.0],
                "cubes": [{
                    "origin": [-5.0, 11.0, -10.0],
                    "size": [10.0, 10.0, 24.0],
                    "uv": [0.0, 34.0]
                }]
            }, {
                "name": "TailC",
                "parent": "body",
                "pivot": [0.0, 21.0, 14.0],
                "rotation": [-80.34, 0.0, 0.0],
                "cubes": [{
                    "origin": [-1.5, 21.5, 23.0],
                    "size": [3.0, 4.0, 7.0],
                    "uv": [24.0, 3.0]
                }]
            }]
        }
    });

    let mesh = build_from_value(&image, &geometry, "geometry.horse")
        .expect("horse geometry should parse")
        .expect("horse geometry should produce mesh");

    // Authored result: the tail spans y 5.3..12.9 behind the body (z 16..21).
    // The broken sign produced y 30..37.5 — above the body top (y 21), over the head.
    // TailC inherits the Body role. Select vertices by authored texture color,
    // not by a guessed role which can be empty and make the assertion vacuous.
    let tail: Vec<_> = mesh
        .parts
        .iter()
        .flat_map(|part| &part.vertices)
        .filter(|v| v.color[0] == 1.)
        .collect();
    assert!(!tail.is_empty(), "tail must be present in the mesh");
    let tail_max_y = tail
        .iter()
        .map(|v| v.position[1])
        .fold(f32::NEG_INFINITY, f32::max);
    let tail_min_z = tail
        .iter()
        .map(|v| v.position[2])
        .fold(f32::INFINITY, f32::min);
    let body_max_z = mesh
        .parts
        .iter()
        .flat_map(|part| &part.vertices)
        .filter(|v| v.color[1] == 1.)
        .map(|v| v.position[2])
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        tail_max_y <= 13.0,
        "horse tail must hang below the body top, got max_y {tail_max_y}",
    );
    assert!(
        tail_min_z > body_max_z,
        "tail tip must be behind the horse body"
    );
}

#[test]
fn zero_width_tail_uses_depth_offset_and_preserves_both_authored_faces() {
    let mut atlas = ImageBuffer::from_pixel(8, 8, Rgba([0, 0, 0, 0]));
    // The old code sampled these unrelated body pixels.
    for y in 0..2 {
        for x in 0..3 {
            atlas.put_pixel(x, y, Rgba([0, 0, 255, 255]));
        }
    }
    for y in 3..5 {
        for x in 0..3 {
            atlas.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            atlas.put_pixel(x + 3, y, Rgba([0, 255, 0, 255]));
        }
    }
    let image = DynamicImage::ImageRgba8(atlas);
    let model = json!({"geometry.tail":{"texturewidth":8,"textureheight":8,
        "bones":[{"name":"tail","cubes":[{"origin":[0,0,2],"size":[0,2,3],"uv":[0,0]}]}]}});
    let mesh = build_from_value(&image, &model, "geometry.tail")
        .unwrap()
        .unwrap();
    let part = &mesh.parts[0];
    assert!(!part.double_sided);
    assert_eq!(
        part.vertices.iter().filter(|v| v.color[0] == 1.).count(),
        36
    );
    assert_eq!(
        part.vertices.iter().filter(|v| v.color[1] == 1.).count(),
        36
    );
    assert!(!part.vertices.iter().any(|v| v.color[2] == 1.));
    // Both oppositely wound surfaces must survive without depth bias.
    let normal = |i: usize| {
        let [a, b, c] = [
            part.vertices[i].position,
            part.vertices[i + 1].position,
            part.vertices[i + 2].position,
        ];
        math::normal_from_corners([a, b, c, c])
    };
    assert!(normal(0)[0] > 0.99);
    assert!(normal(36)[0] < -0.99);
}

#[test]
fn zero_height_plane_preserves_top_and_bottom_box_offsets() {
    let mut atlas = ImageBuffer::from_pixel(10, 6, Rgba([0, 0, 0, 0]));
    for y in 0..3 {
        for x in 3..5 {
            atlas.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            atlas.put_pixel(x + 2, y, Rgba([0, 255, 0, 255]));
        }
    }
    let image = DynamicImage::ImageRgba8(atlas);
    let model = json!({"geometry.test":{"texturewidth":10,"textureheight":6,
        "bones":[{"name":"tail","cubes":[{"origin":[0,0,0],"size":[2,0,3],"uv":[0,0]}]}]}});
    let mesh = build_from_value(&image, &model, "geometry.test")
        .unwrap()
        .unwrap();
    assert_eq!(
        mesh.parts[0]
            .vertices
            .iter()
            .filter(|v| v.color[0] == 1.)
            .count(),
        36
    );
    assert_eq!(
        mesh.parts[0]
            .vertices
            .iter()
            .filter(|v| v.color[1] == 1.)
            .count(),
        36
    );
}

#[test]
fn box_uv_uses_floored_atlas_units_without_rounding_geometry() {
    let uv = uv::cube_uv_regions(&json!([10, 20]), [7.4, 5.5, 2.2]).unwrap();
    let north = uv.region(super::super::color::Face::Front, false).unwrap();
    let south = uv.region(super::super::color::Face::Back, false).unwrap();
    assert_eq!(
        [north.u, north.v, north.width, north.height],
        [12., 22., 7., 5.]
    );
    assert_eq!(
        [south.u, south.v, south.width, south.height],
        [21., 22., 7., 5.]
    );
}

#[test]
fn animated_child_joint_is_transformed_through_rotated_parent() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(16, 16, Rgba([255; 4])));
    let model = json!({"geometry.test":{"bones":[
        {"name":"body","pivot":[0,8,0],"rotation":[90,0,0],
         "cubes":[{"origin":[-2,2,-2],"size":[4,6,4],"uv":[0,0]}]},
        {"name":"leftArm","parent":"body","pivot":[0,10,-2],"rotation":[-90,0,0],
         "cubes":[{"origin":[0,4,-3],"size":[2,6,2],"uv":[0,0]}]},
        {"name":"leftSleeve","parent":"leftArm","pivot":[0,4,-3],
         "cubes":[{"origin":[0,4,-3],"size":[0,2,2],"uv":[0,0]}]}
    ]}});
    let bones = model["geometry.test"]["bones"].as_array().unwrap();
    let poses = bone_poses(bones);
    let space = ModelSpace::fit(model_bounds(bones, &poses));
    // Parent rotation -90° in preview space maps (0,10,-2) to (0,6,-2).
    let expected = space.point([0., 6., -2.]);
    let mesh = build_from_value(&image, &model, "geometry.test")
        .unwrap()
        .unwrap();
    let arms: Vec<_> = mesh
        .parts
        .iter()
        .filter(|part| part.role == CustomGeometryBoneRole::LeftArm)
        .collect();
    assert_eq!(arms.len(), 2);
    for part in arms {
        assert_point_near(part.pivot, expected);
    }
}

fn assert_point_near(actual: [f32; 3], expected: [f32; 3]) {
    for (axis, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
        assert!(
            (actual - expected).abs() < 0.001,
            "axis {axis} expected {expected}, got {actual}",
        );
    }
}

fn mesh_vertex_count(mesh: &CustomGeometryMesh) -> usize {
    mesh.parts.iter().map(|part| part.vertices.len()).sum()
}

fn mesh_index_count(mesh: &CustomGeometryMesh) -> usize {
    mesh.parts.iter().map(|part| part.indices.len()).sum()
}

#[test]
fn box_front_and_mirrored_sides_follow_bedrock_axes() {
    // A 2 × 2 × 2 cube: first north texel is red, both east texels green.
    let mut atlas = ImageBuffer::from_pixel(8, 4, Rgba([0, 0, 0, 0]));
    atlas.put_pixel(2, 2, Rgba([255, 0, 0, 255]));
    atlas.put_pixel(0, 2, Rgba([0, 255, 0, 255]));
    atlas.put_pixel(1, 2, Rgba([0, 255, 0, 255]));
    let image = DynamicImage::ImageRgba8(atlas);
    for (bone_mirror, override_mirror, mirrored) in [
        (false, None, false),
        (true, None, true),
        (true, Some(false), false),
        (false, Some(true), true),
    ] {
        let mut cube = json!({"origin":[-1,0,-1],"size":[2,2,2],"uv":[0,0]});
        if let Some(value) = override_mirror {
            cube["mirror"] = json!(value);
        }
        let model = json!({"geometry.test":{"texturewidth":8,"textureheight":4,
            "bones":[{"name":"body","mirror":bone_mirror,"cubes":[cube]}]}});
        let mesh = build_from_value(&image, &model, "geometry.test")
            .unwrap()
            .unwrap();
        let vertices = &mesh.parts[0].vertices;
        let red: Vec<_> = vertices.iter().filter(|v| v.color[0] == 1.).collect();
        let green: Vec<_> = vertices.iter().filter(|v| v.color[1] == 1.).collect();
        assert_eq!((red.len(), green.len()), (6, 12));
        // The fixed camera looks at -Z. At that angle screen-left is world +X.
        assert!(red.iter().all(|v| v.position[2] < 0.));
        let sign = if mirrored { -1. } else { 1. };
        assert!(red.iter().map(|v| v.position[0] * sign).sum::<f32>() > 0.);
        assert!(green.iter().all(|v| v.position[0] * sign > 0.));
    }
}

#[test]
fn hidden_bones_keep_child_transforms_but_do_not_render_or_expand_bounds() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(16, 16, Rgba([255; 4])));
    let model = json!({"geometry.test":{"bones":[
        {"name":"anchor","neverRender":true,"pivot":[0,0,0],"rotation":[0,0,90],
        "cubes":[{"origin":[0,100,0],"size":[2,2,2],"uv":[0,0]}]},
        {"name":"child","parent":"anchor","cubes":[{"origin":[0,0,0],"size":[6,2,2],"uv":[0,0]}]}
    ]}});
    let mut reference = model.clone();
    reference["geometry.test"]["bones"][0]
        .as_object_mut()
        .unwrap()
        .remove("cubes");
    let make = |m: &Value| {
        build_from_value(&image, m, "geometry.test")
            .unwrap()
            .unwrap()
    };
    let mesh = make(&model);
    let other = make(&reference);
    assert_eq!(mesh.parts[0].vertices, other.parts[0].vertices);
    let (y_min, y_max) = mesh_vertical_extent(&mesh);
    let (x_min, x_max) = vertex_axis_extents(&mesh, 0);
    assert!((y_max - y_min) > 2.9 * (x_max - x_min));
}

#[test]
fn named_north_face_uses_its_signed_uv_size_and_omits_unspecified_faces() {
    let mut atlas = ImageBuffer::from_pixel(2, 1, Rgba([0, 0, 255, 255]));
    atlas.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    let image = DynamicImage::ImageRgba8(atlas);
    let geometry = json!({"minecraft:geometry":[{"description":{"identifier":"geometry.face","texture_width":2,"texture_height":1},
       "bones":[{"name":"head","cubes":[{"origin":[-1,0,-1],"size":[2,2,2],
           "uv":{"north":{"uv":[2,0],"uv_size":[-2,1]}}}]}]}]});
    let mesh = build_from_value(&image, &geometry, "geometry.face")
        .unwrap()
        .unwrap();
    let vertices = &mesh.parts[0].vertices;
    assert_eq!(vertices.len(), 12);
    assert!(vertices.iter().all(|v| v.position[2] < 0.));
    assert!(
        vertices
            .iter()
            .filter(|v| v.color[0] == 1.)
            .map(|v| v.position[0])
            .sum::<f32>()
            < 0.
    );
}

#[test]
fn cube_rotation_defaults_to_its_own_center_not_the_parent_pivot() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(16, 16, Rgba([255; 4])));
    let mut geometry = json!({"geometry.offset":{"bones":[{"name":"head","pivot":[10,6,10],
        "cubes":[{"origin":[3,1,2],"size":[2,6,2],"uv":[0,0],"rotation":[90,0,0]}]}]}});
    let make = |g: &Value| {
        build_from_value(&image, g, "geometry.offset")
            .unwrap()
            .unwrap()
            .parts
            .remove(0)
            .vertices
    };
    let implicit = make(&geometry);
    geometry["geometry.offset"]["bones"][0]["cubes"][0]["pivot"] = json!([4, 4, 3]);
    assert_eq!(implicit, make(&geometry));
}

#[test]
fn declared_wing_rotation_adds_to_the_authored_pose_and_reaches_its_child_tip() {
    let atlas = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(16, 16, Rgba([99, 89, 70, 255])));
    let mut geometry = json!({"geometry.wing":{"bones":[
        {"name":"body","cubes":[{"origin":[-1,0,-1],"size":[2,8,2],"uv":[0,0]}]},
        {"name":"wing","parent":"body","pivot":[1,7,0],"rotation":[0,0,10]},
        {"name":"tip","parent":"wing","pivot":[3,7,0],
         "cubes":[{"origin":[2,7,0],"size":[6,1,2],"uv":[0,4]}]}
    ]}});
    let points = |g: &Value, pose| {
        build_with_pose(&atlas, g, "geometry.wing", pose)
            .unwrap()
            .unwrap()
            .parts
            .into_iter()
            .flat_map(|p| p.vertices)
            .collect::<Vec<_>>()
    };
    let rest = points(&geometry, None);
    let deltas = [("wing".to_owned(), [0., 0., 25.])].into_iter().collect();
    let sampled = points(&geometry, Some(&deltas));
    assert_ne!(sampled, rest);
    geometry["geometry.wing"]["bones"][1]["rotation"] = json!([0, 0, 35]);
    assert_eq!(sampled, points(&geometry, None));
}

#[test]
fn legacy_bind_rotation_affects_geometry_without_rotating_child_joints() {
    let model = json!({"geometry.test":{"bones":[
        {"name":"body","pivot":[0,13,2],"bind_pose_rotation":[90,0,0],
          "cubes":[{"origin":[-5,7,-5],"size":[10,16,8],"uv":[0,0]}]},
        {"name":"head","parent":"body","pivot":[0,12,-6],
          "cubes":[{"origin":[-4,8,-14],"size":[8,8,8],"uv":[0,0]}]}
    ]}});
    let bones = model["geometry.test"]["bones"].as_array().unwrap();
    let poses = bone_poses(bones);
    let poses = BonePoses {
        poses: &poses,
        space: ModelSpace::authored_units(),
    };
    // The vanilla pig uses a vertical authoring box but the bound torso is horizontal.
    let point = poses.space.point([5., 7., -5.]);
    assert_point_near(
        transform_geometry_point_for_bone(point, Some("body"), poses),
        [-5., 6., 8.],
    );
    let head = poses.space.point([-4., 8., -14.]);
    assert_point_near(
        transform_geometry_point_for_bone(head, Some("head"), poses),
        head,
    );
    assert_point_near(
        transform_point_for_bone([0., 12., -6.], Some("head"), poses),
        [0., 12., -6.],
    );
}

#[test]
fn legacy_inheritance_extends_bones_and_resets_inherited_geometry() {
    let model = json!({
      "geometry.base":{"texturewidth":16,"textureheight":16,"bones":[
        {"name":"body","pivot":[1,2,3],"cubes":[{"origin":[0,0,0],"size":[2,2,2],"uv":[0,0]}]},
        {"name":"head","parent":"body","cubes":[{"origin":[0,2,0],"size":[2,2,2],"uv":[0,0]}]}
      ]},
      "geometry.overlay:geometry.base":{"bones":[
        {"name":"body","cubes":[{"origin":[0,0,0],"size":[2,2,2],"inflate":0.5,"uv":[0,4]}]},
        {"name":"head","reset":true}
      ]},
      "geometry.child:geometry.overlay":{"bones":[{"name":"body","mirror":true}]}
    });
    let resolved = geometry_definition(&model, "geometry.child")
        .unwrap()
        .unwrap();
    assert_eq!(resolved["texturewidth"], 16);
    assert_eq!(resolved["bones"][0]["pivot"], json!([1, 2, 3]));
    assert_eq!(resolved["bones"][0]["cubes"].as_array().unwrap().len(), 2);
    assert_eq!(resolved["bones"][0]["mirror"], true);
    assert!(resolved["bones"][1].get("cubes").is_none());
    let cyclic = json!({"geometry.a:geometry.b":{},"geometry.b:geometry.a":{}});
    assert!(geometry_definition(&cyclic, "geometry.a").is_err());
}

#[test]
fn rotated_face_uv_samples_rectangle_with_correct_clockwise_order() {
    let model = json!({"north":{"uv":[0,0],"uv_size":[3,2],"uv_rotation":90}});
    let region = uv::cube_uv_regions(&model, [2., 3., 1.])
        .unwrap()
        .region(super::super::color::Face::Front, false)
        .unwrap();
    assert_eq!(region.grid_size(), [2., 3.]);
    assert_eq!(region.sample(0., 0.), [0., 2.]);
    assert_eq!(region.sample(1., 0.), [0., 0.]);
    assert_eq!(region.sample(0., 1.), [3., 2.]);
    let mut atlas = ImageBuffer::from_pixel(3, 2, Rgba([0, 0, 0, 0]));
    atlas.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    let image = DynamicImage::ImageRgba8(atlas);
    let geometry = json!({"geometry.test":{"texturewidth":3,"textureheight":2,
      "bones":[{"name":"wing","cubes":[{"origin":[-1,0,-1],"size":[2,3,1],"uv":model}]}]}});
    let mesh = build_from_value(&image, &geometry, "geometry.test")
        .unwrap()
        .unwrap();
    let vertices = &mesh.parts[0].vertices;
    assert_eq!(vertices.len(), 6);
    // Original top-left texel rotates to the face's upper-right.
    assert!(vertices.iter().map(|v| v.position[0]).sum::<f32>() < 0.);
    assert!(vertices.iter().all(|v| v.position[1] >= 4. - 0.001));
}

#[test]
fn implicit_poly_mesh_lists_match_indexed_geometry() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255; 4])));
    let mut model = json!({"geometry.test":{"bones":[{"name":"wing","poly_mesh":{
      "normalized_uvs":true,"positions":[[0,0,0],[2,0,0],[2,2,0],[0,2,0]],
      "normals":[[0,0,1],[0,0,1],[0,0,1],[0,0,1]],
      "uvs":[[0,0],[1,0],[1,1],[0,1]],"polys":"quad_list"
    }}]}});
    let implicit = build_from_value(&image, &model, "geometry.test")
        .unwrap()
        .unwrap();
    model["geometry.test"]["bones"][0]["poly_mesh"]["polys"] =
        json!([[[0, 0, 0], [1, 1, 1], [2, 2, 2], [3, 3, 3]]]);
    let indexed = build_from_value(&image, &model, "geometry.test")
        .unwrap()
        .unwrap();
    assert_eq!(implicit.parts[0].vertices, indexed.parts[0].vertices);
    model["geometry.test"]["bones"][0]["poly_mesh"]["positions"][1] = json!("bad");
    assert!(build_from_value(&image, &model, "geometry.test").is_err());
}

#[test]
fn folded_poly_wing_retains_its_authored_triangle_planes() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255; 4])));
    let model = json!({"geometry.test":{"bones":[{"name":"wing","poly_mesh":{
        "normalized_uvs":true,
        "positions":[[0,0,0],[2,0,0],[2,2,2],[0,2,0]],
        "normals":[[0,0,1]], "uvs":[[0,0],[1,0],[1,1],[0,1]],
        "polys":[[[0,0,0],[1,0,1],[2,0,2]],[[0,0,0],[2,0,2],[3,0,3]]]
    }}]}});
    let mesh = build_from_value(&image, &model, "geometry.test")
        .unwrap()
        .unwrap();
    let mut interior = false;
    for v in &mesh.parts[0].vertices {
        // ModelSpace fits this 2-unit high mesh with its maximum x4 scale.
        let x = (4. - v.position[0]) / 4.;
        let y = (v.position[1] + 4.) / 4.;
        let z = v.position[2] / 4.;
        assert!(
            (z - x.min(y)).abs() < 0.001,
            "folded geometry was bilinearly flattened"
        );
        interior |= x > 0.1 && x < 1.9 && y > 0.1 && y < 1.9;
    }
    assert!(interior);
}

#[test]
fn missing_custom_and_unresolved_texture_geometry_do_not_fall_back_to_human() {
    let image = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(4, 4, Rgba([255; 4])));
    let geometry =
        json!({"geometry.item":{"bones":[{"name":"item","texture_meshes":[{"texture":"item"}]}]}});
    assert!(build_from_value(&image, &geometry, "geometry.missing").is_err());
    assert!(build_from_value(&image, &geometry, "geometry.item").is_err());
    assert!(
        build_from_value(&image, &geometry, "geometry.humanoid.custom")
            .unwrap()
            .is_none()
    );
}
