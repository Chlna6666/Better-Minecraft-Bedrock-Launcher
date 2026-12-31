use image::{DynamicImage, GenericImageView as _};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

mod animation;
mod cube;
mod json;
mod math;
mod poly;
mod uv;

pub(super) use animation::CustomGeometryBoneRole;
#[cfg(test)]
pub(super) use math::{PREVIEW_FEET_Y, PREVIEW_HEAD_TOP_Y};

use self::animation::{CustomGeometryBoneBinding, CustomGeometryBoneDescriptor, build_bindings};
use self::cube::push_cube;
use self::json::{array3, first_number};
use self::math::{
    GeometryBounds, ModelSpace, clamp_image_index, normalize, rotate_point_around, rotate_vector,
};
use self::poly::push_poly_mesh;
use super::color::sample_image_color;
use super::geometry::SkinVertex;

const MAX_PREVIEW_TEXTURE_SCALE: u32 = 2;
const MAX_VERTICES: usize = 1_000_000;
const MAX_INDICES: usize = 1_500_000;

pub(super) struct CustomGeometryMesh {
    pub(super) parts: Vec<CustomGeometryPartMesh>,
}

pub(super) struct CustomGeometryPartMesh {
    pub(super) role: CustomGeometryBoneRole,
    pub(super) pivot: [f32; 3],
    pub(super) double_sided: bool,
    pub(super) vertices: Vec<SkinVertex>,
    pub(super) indices: Vec<u32>,
}

#[derive(Clone)]
struct BonePose {
    parent: Option<String>,
    pivot: [f32; 3],
    rotation: [f32; 3],
    bind_pose_rotation: [f32; 3],
}

/// Authored bone poses plus the map from authored units into the preview player skeleton.
///
/// Every authored point is mapped through [`ModelSpace`] before any bone rotation is applied, and
/// every pivot is mapped the same way, so pivots and geometry keep a shared origin.
#[derive(Clone, Copy)]
struct BonePoses<'a> {
    poses: &'a HashMap<String, BonePose>,
    space: ModelSpace,
}

#[derive(Clone, Copy)]
struct TextureSpace {
    width: f32,
    height: f32,
    preview_scale: u32,
}

struct CustomGeometryBuilder {
    parts: Vec<CustomGeometryPartBuilder>,
}

struct CustomGeometryPartBuilder {
    role: CustomGeometryBoneRole,
    pivot: [f32; 3],
    double_sided: bool,
    vertices: Vec<SkinVertex>,
    indices: Vec<u32>,
    polygon_count: usize,
    cube_texel_count: usize,
}

impl CustomGeometryBuilder {
    fn new() -> Self {
        Self { parts: Vec::new() }
    }

    fn part_mut(
        &mut self,
        binding: CustomGeometryBoneBinding,
        double_sided: bool,
    ) -> Result<&mut CustomGeometryPartBuilder, String> {
        if let Some(index) = self
            .parts
            .iter()
            .position(|part| part.role == binding.role && part.double_sided == double_sided)
        {
            return Ok(&mut self.parts[index]);
        }

        self.parts.push(CustomGeometryPartBuilder {
            role: binding.role,
            pivot: binding.pivot,
            double_sided,
            vertices: Vec::new(),
            indices: Vec::new(),
            polygon_count: 0,
            cube_texel_count: 0,
        });
        self.parts
            .last_mut()
            .ok_or_else(|| t!("SkinPreview.error.geometry_group_failed").to_string())
    }

    fn into_mesh(self) -> Option<CustomGeometryMesh> {
        let parts = self
            .parts
            .into_iter()
            .filter(|part| !part.indices.is_empty())
            .map(|part| CustomGeometryPartMesh {
                role: part.role,
                pivot: part.pivot,
                double_sided: part.double_sided,
                vertices: part.vertices,
                indices: part.indices,
            })
            .collect::<Vec<_>>();

        (!parts.is_empty()).then_some(CustomGeometryMesh { parts })
    }
}

#[cfg(all(test, windows))]
pub(super) fn build_mesh(
    image: &DynamicImage,
    geometry_path: &Path,
    identifier: &str,
    initial_pose: Option<&crate::core::minecraft::skin_packs::pose::Rotations>,
) -> Result<Option<CustomGeometryMesh>, String> {
    let raw = read_geometry_source(geometry_path)?;
    build_mesh_from_source(image, &raw, identifier, initial_pose)
}

pub(super) fn read_geometry_source(geometry_path: &Path) -> Result<String, String> {
    fs::read_to_string(geometry_path).map_err(|error| {
        t!(
            "SkinPreview.error.geometry_read_failed",
            error = error.to_string()
        )
        .to_string()
    })
}

pub(super) fn build_mesh_from_source(
    image: &DynamicImage,
    raw: &str,
    identifier: &str,
    initial_pose: Option<&crate::core::minecraft::skin_packs::pose::Rotations>,
) -> Result<Option<CustomGeometryMesh>, String> {
    let root = crate::core::minecraft::skin_packs::parse_geometry(raw).map_err(|error| {
        t!(
            "SkinPreview.error.geometry_parse_failed",
            error = error.to_string()
        )
        .to_string()
    })?;
    build_with_pose(image, &root, identifier, initial_pose)
}

pub(super) fn is_stock_geometry(identifier: &str) -> bool {
    identifier.eq_ignore_ascii_case("geometry.humanoid.custom")
        || identifier.eq_ignore_ascii_case("geometry.humanoid.customSlim")
}

#[cfg(test)]
fn build_from_value(
    image: &DynamicImage,
    root: &Value,
    identifier: &str,
) -> Result<Option<CustomGeometryMesh>, String> {
    build_with_pose(image, root, identifier, None)
}

fn build_with_pose(
    image: &DynamicImage,
    root: &Value,
    identifier: &str,
    initial_pose: Option<&crate::core::minecraft::skin_packs::pose::Rotations>,
) -> Result<Option<CustomGeometryMesh>, String> {
    let Some(geometry) = geometry_definition(root, identifier)? else {
        return if is_stock_geometry(identifier) {
            Ok(None)
        } else {
            Err(t!("SkinPreview.error.geometry_missing", name = identifier).to_string())
        };
    };
    let Some(bones) = geometry.get("bones").and_then(Value::as_array) else {
        return Err(t!("SkinPreview.error.geometry_missing", name = identifier).to_string());
    };
    // A texture-mesh requires an entity's named texture bindings, and
    // material_instance may address distinct images. The skin atlas alone
    // cannot faithfully reconstruct them; never silently omit that geometry.
    for bone in bones {
        if bone
            .get("texture_meshes")
            .and_then(Value::as_array)
            .is_some_and(|v| !v.is_empty())
        {
            return Err(t!(
                "SkinPreview.error.geometry_unsupported",
                feature = "texture_meshes"
            )
            .to_string());
        }
        if bone
            .get("cubes")
            .and_then(Value::as_array)
            .is_some_and(|cubes| {
                cubes.iter().any(|cube| {
                    cube.get("uv")
                        .and_then(Value::as_object)
                        .is_some_and(|faces| {
                            faces.values().any(|face| {
                                face.get("material_instance")
                                    .and_then(Value::as_str)
                                    .is_some_and(|name| !name.is_empty())
                            })
                        })
                })
            })
        {
            return Err(t!(
                "SkinPreview.error.geometry_unsupported",
                feature = "material_instance"
            )
            .to_string());
        }
    }

    let mut bone_poses = bone_poses(bones);
    if let Some(rotations) = initial_pose {
        // Bedrock accumulates independent per-axis channel offsets on the bind
        // pose before composing the hierarchical transforms.
        for (name, delta) in rotations {
            if let Some(bone) = bone_poses.get_mut(name) {
                bone.rotation = math::add3(bone.rotation, *delta);
            }
        }
    }
    let space = ModelSpace::fit(model_bounds(bones, &bone_poses));
    let poses = BonePoses {
        poses: &bone_poses,
        space,
    };
    let bone_bindings = build_bindings(bone_animation_descriptors(poses));
    let texture_space = texture_space(&geometry, image);
    let mut builder = CustomGeometryBuilder::new();

    for bone in bones {
        if bone.get("neverRender").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let bone_name = bone.get("name").and_then(Value::as_str);
        let bone_binding = bone_name
            .and_then(|name| bone_bindings.get(name).copied())
            .unwrap_or_else(CustomGeometryBoneBinding::static_bone);

        if let Some(poly_mesh) = bone.get("poly_mesh") {
            push_poly_mesh(
                image,
                texture_space,
                poses,
                bone_name,
                poly_mesh,
                builder.part_mut(bone_binding, true)?,
            )?;
        }

        if let Some(cubes) = bone.get("cubes").and_then(Value::as_array) {
            for cube in cubes {
                push_cube(
                    image,
                    texture_space,
                    poses,
                    bone_name,
                    bone,
                    cube,
                    // Coincident opposite faces of a plane must be culled
                    // independently, unlike open/poly meshes and solid cubes.
                    builder.part_mut(bone_binding, !cube::is_plane(cube))?,
                )?;
            }
        }
    }

    builder.into_mesh().map(Some).ok_or_else(|| {
        t!(
            "SkinPreview.error.geometry_empty",
            width = image.width(),
            height = image.height()
        )
        .to_string()
    })
}

fn geometry_definition<'a>(
    root: &'a Value,
    identifier: &str,
) -> Result<Option<Cow<'a, Value>>, String> {
    if let Some((key, geometry)) = legacy_definition(root, identifier) {
        if !key.contains(':') {
            return Ok(Some(Cow::Borrowed(geometry)));
        }
        return resolve_legacy(root, key, &mut HashSet::new()).map(|v| Some(Cow::Owned(v)));
    }
    Ok(root
        .get("minecraft:geometry")
        .and_then(Value::as_array)
        .and_then(|geometries| {
            geometries.iter().find(|geometry| {
                geometry
                    .get("description")
                    .and_then(|description| description.get("identifier"))
                    .and_then(Value::as_str)
                    .is_some_and(|value| value == identifier)
            })
        })
        .map(Cow::Borrowed))
}

fn legacy_definition<'a>(root: &'a Value, identifier: &str) -> Option<(&'a str, &'a Value)> {
    root.as_object().and_then(|root| {
        root.get_key_value(identifier)
            .or_else(|| {
                root.iter().find(|(key, _)| {
                    key.split_once(':')
                        .is_some_and(|(name, _)| name == identifier)
                })
            })
            .map(|(key, value)| (key.as_str(), value))
    })
}

/// Legacy models can extend a sibling model, including its named bones.
/// The base sheep supplies the legs and head; the derived definition appends
/// wool cubes, while armor definitions can reset inherited geometry.
fn resolve_legacy(
    root: &Value,
    key: &str,
    visiting: &mut HashSet<String>,
) -> Result<Value, String> {
    let missing = |name: &str| t!("SkinPreview.error.geometry_missing", name = name).to_string();
    if visiting.len() >= 32 || !visiting.insert(key.to_owned()) {
        return Err(t!(
            "SkinPreview.error.geometry_unsupported",
            feature = "geometry inheritance cycle"
        )
        .to_string());
    }
    let definition = root.get(key).ok_or_else(|| missing(key))?;
    let Some((_, parent)) = key.split_once(':') else {
        return Ok(definition.clone());
    };
    let (parent_key, _) = legacy_definition(root, parent).ok_or_else(|| missing(parent))?;
    let mut base = resolve_legacy(root, parent_key, visiting)?;
    let base_obj = base.as_object_mut().ok_or_else(|| missing(parent))?;
    let derived = definition.as_object().ok_or_else(|| missing(key))?;
    for (field, value) in derived {
        if field != "bones" {
            base_obj.insert(field.clone(), value.clone());
        }
    }
    if let Some(derived_bones) = derived.get("bones").and_then(Value::as_array) {
        let base_bones = base_obj
            .entry("bones")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| missing(parent))?;
        for bone in derived_bones {
            let name = bone.get("name").and_then(Value::as_str);
            let Some(existing) = base_bones
                .iter_mut()
                .find(|b| name.is_some() && b.get("name").and_then(Value::as_str) == name)
            else {
                base_bones.push(bone.clone());
                continue;
            };
            let Some(existing) = existing.as_object_mut() else {
                continue;
            };
            if bone.get("reset").and_then(Value::as_bool) == Some(true) {
                for field in ["cubes", "poly_mesh", "texture_meshes"] {
                    existing.remove(field);
                }
            }
            if let Some(fields) = bone.as_object() {
                for (field, value) in fields {
                    if field == "cubes"
                        && let Some(added) = value.as_array()
                        && let Some(previous) =
                            existing.get_mut(field).and_then(Value::as_array_mut)
                    {
                        previous.extend(added.iter().cloned());
                    } else {
                        existing.insert(field.clone(), value.clone());
                    }
                }
            }
        }
    }
    Ok(base)
}

/// Unions the bounds of every poly-mesh vertex and every cube corner after applying the same
/// bone and cube rotations the mesh builder uses.
///
/// Bone pivots are excluded: a pivot can sit outside the visible geometry, and fitting to pivots
/// would move the model away from the preview skeleton. Rotating here keeps the fit consistent
/// with the built mesh; without it a 90° torso slab rotates outside a box sized from its
/// unrotated corners.
fn model_bounds(bones: &[Value], poses: &HashMap<String, BonePose>) -> GeometryBounds {
    let mut bounds: Option<GeometryBounds> = None;
    // Bounds are measured in authored units; the fit transform is applied afterwards.
    let space = ModelSpace::authored_units();
    let poses_for_rotation = BonePoses { poses, space };

    for bone in bones {
        if bone.get("neverRender").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let bone_name = bone.get("name").and_then(Value::as_str);
        let include_rotated = |point: [f32; 3], bounds: &mut Option<GeometryBounds>| {
            let point = transform_geometry_point_for_bone(point, bone_name, poses_for_rotation);
            include_point(bounds, point);
        };

        if let Some(poly_mesh) = bone.get("poly_mesh") {
            for position in json::point3_array(poly_mesh.get("positions")) {
                include_rotated(space.point(position), &mut bounds);
            }
        }

        let Some(cubes) = bone.get("cubes").and_then(Value::as_array) else {
            continue;
        };
        for cube in cubes {
            let (Some(origin), Some(size)) = (array3(cube.get("origin")), array3(cube.get("size")))
            else {
                continue;
            };
            let center = space.point([
                origin[0] + size[0] * 0.5,
                origin[1] + size[1] * 0.5,
                origin[2] + size[2] * 0.5,
            ]);
            let pivot = cube
                .get("pivot")
                .and_then(|value| array3(Some(value)))
                .map(|pivot| space.point(pivot))
                .unwrap_or(center);
            let rotation = array3(cube.get("rotation")).unwrap_or([0.0, 0.0, 0.0]);
            let inflate = cube::inflate(bone, cube);
            for corner in 0..8 {
                let point = [
                    origin[0]
                        + if corner & 1 == 0 {
                            -inflate
                        } else {
                            size[0] + inflate
                        },
                    origin[1]
                        + if corner & 2 == 0 {
                            -inflate
                        } else {
                            size[1] + inflate
                        },
                    origin[2]
                        + if corner & 4 == 0 {
                            -inflate
                        } else {
                            size[2] + inflate
                        },
                ];
                let point = space.point(point);
                let point = rotate_point_around(point, pivot, rotation);
                include_rotated(point, &mut bounds);
            }
        }
    }

    bounds.unwrap_or_else(|| GeometryBounds::from_point([0.0, 0.0, 0.0]))
}

fn include_point(bounds: &mut Option<GeometryBounds>, point: [f32; 3]) {
    match bounds {
        Some(bounds) => bounds.include(point),
        None => *bounds = Some(GeometryBounds::from_point(point)),
    }
}

fn bone_poses(bones: &[Value]) -> HashMap<String, BonePose> {
    bones
        .iter()
        .filter_map(|bone| {
            let name = bone.get("name")?.as_str()?.to_string();
            let parent = bone
                .get("parent")
                .and_then(Value::as_str)
                .filter(|parent| !parent.trim().is_empty())
                .map(ToString::to_string);
            let pivot = array3(bone.get("pivot")).unwrap_or([0.0, 0.0, 0.0]);
            let rotation = array3(bone.get("rotation")).unwrap_or([0.0, 0.0, 0.0]);
            let bind_pose_rotation = array3(bone.get("bind_pose_rotation")).unwrap_or([0.0; 3]);

            Some((
                name,
                BonePose {
                    parent,
                    pivot,
                    rotation,
                    bind_pose_rotation,
                },
            ))
        })
        .collect()
}

fn bone_animation_descriptors(poses: BonePoses<'_>) -> Vec<CustomGeometryBoneDescriptor> {
    poses
        .poses
        .iter()
        .map(|(name, pose)| CustomGeometryBoneDescriptor {
            name: name.clone(),
            parent: pose.parent.clone(),
            // Mesh vertices already include the ancestor's rest rotations.
            // A gait attachment has to use that same transformed joint;
            // otherwise e.g. a leg under a pitched animal body detaches.
            pivot: transform_point_for_bone(pose.pivot, Some(name), poses),
        })
        .collect()
}

fn texture_space(geometry: &Value, image: &DynamicImage) -> TextureSpace {
    let (image_width, image_height) = image.dimensions();
    let description = geometry.get("description");
    let width = first_number(
        &[
            description.and_then(|value| value.get("texture_width")),
            geometry.get("texture_width"),
            geometry.get("texturewidth"),
        ],
        image_width as f32,
    )
    .max(1.0);
    let height = first_number(
        &[
            description.and_then(|value| value.get("texture_height")),
            geometry.get("texture_height"),
            geometry.get("textureheight"),
        ],
        image_height as f32,
    )
    .max(1.0);
    let preview_scale = ((image_width as f32 / width).round() as u32)
        .max(1)
        .min(MAX_PREVIEW_TEXTURE_SCALE);

    TextureSpace {
        width,
        height,
        preview_scale,
    }
}

fn sample_uv_color(
    image: &DynamicImage,
    texture_space: TextureSpace,
    uv: [f32; 2],
    normalized: bool,
) -> [f32; 4] {
    let (image_width, image_height) = image.dimensions();
    let image_x = if normalized {
        uv[0] * image_width as f32
    } else {
        uv[0] / texture_space.width * image_width as f32
    };
    let image_y = if normalized {
        (1.0 - uv[1]) * image_height as f32
    } else {
        uv[1] / texture_space.height * image_height as f32
    };

    sample_image_color(
        image,
        clamp_image_index(image_x, image_width),
        clamp_image_index(image_y, image_height),
    )
}

fn ensure_capacity(
    vertices: &[SkinVertex],
    indices: &[u32],
    add_vertices: usize,
    add_indices: usize,
) -> Result<(), String> {
    if vertices.len().saturating_add(add_vertices) > MAX_VERTICES
        || indices.len().saturating_add(add_indices) > MAX_INDICES
    {
        return Err(t!("SkinPreview.error.geometry_too_large").to_string());
    }
    Ok(())
}

fn transform_point_for_bone(
    point: [f32; 3],
    bone_name: Option<&str>,
    poses: BonePoses<'_>,
) -> [f32; 3] {
    transform_point_for_bone_unmapped(poses.space.point(point), bone_name, poses)
}

/// The legacy bind pose orients only the mesh attached to the bone, not
/// its children. Vanilla quadrupeds use this field to lie their torso flat
/// while head and leg pivots are already authored in their standing positions.
fn transform_geometry_point_for_bone(
    point: [f32; 3],
    bone_name: Option<&str>,
    poses: BonePoses<'_>,
) -> [f32; 3] {
    let point = bone_name
        .and_then(|name| poses.poses.get(name))
        .map_or(point, |pose| {
            rotate_point_around(
                point,
                poses.space.point(pose.pivot),
                pose.bind_pose_rotation,
            )
        });
    transform_point_for_bone_unmapped(point, bone_name, poses)
}

/// Applies bone rotations to a point that is already in preview model space.
///
/// Cube faces build their corners in preview space from an already-mapped center and pivot, then
/// call this to share the authored bone chain behavior with poly meshes.
fn transform_point_for_bone_unmapped(
    point: [f32; 3],
    bone_name: Option<&str>,
    poses: BonePoses<'_>,
) -> [f32; 3] {
    let Some(bone_name) = bone_name else {
        return point;
    };
    let mut point = point;
    let mut current = Some(bone_name);
    let mut visited = HashSet::new();

    while let Some(name) = current {
        if !visited.insert(name.to_string()) {
            break;
        }
        let Some(pose) = poses.poses.get(name) else {
            break;
        };
        point = rotate_point_around(point, poses.space.point(pose.pivot), pose.rotation);
        current = pose.parent.as_deref();
    }

    point
}

fn transform_normal_for_bone(
    normal: [f32; 3],
    bone_name: Option<&str>,
    poses: BonePoses<'_>,
) -> [f32; 3] {
    let normal = [-normal[0], normal[1], normal[2]];
    let Some(bone_name) = bone_name else {
        return normalize(normal);
    };
    let mut normal = poses.poses.get(bone_name).map_or(normal, |pose| {
        rotate_vector(normal, pose.bind_pose_rotation)
    });
    let mut current = Some(bone_name);
    let mut visited = HashSet::new();

    while let Some(name) = current {
        if !visited.insert(name.to_string()) {
            break;
        }
        let Some(pose) = poses.poses.get(name) else {
            break;
        };
        normal = rotate_vector(normal, pose.rotation);
        current = pose.parent.as_deref();
    }

    normalize(normal)
}

#[cfg(test)]
mod tests;
