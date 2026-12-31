use gpui_3d::{
    Aabb, AlphaMode, Camera, Keyframe, Material, Mesh, Node, OrbitCamera, Projection,
    ProjectionRegion, Quat, RotationTrack, Scene, SceneView, ShadingModel, TextureAsset,
    TextureSampling, Transform, TransformTrack, TriangleEdgeMask, Vec2, Vec3, Vertex,
};
use image::{DynamicImage, GenericImageView as _};
use indexmap::IndexMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use super::color::{Face, shade_cuboid_face};
#[cfg(all(test, windows))]
use super::custom_geometry::build_mesh;
use super::custom_geometry::{
    CustomGeometryBoneRole, CustomGeometryMesh, CustomGeometryPartMesh, build_mesh_from_source,
    read_geometry_source,
};
use super::geometry::{
    ColorRun, CuboidSize, FaceGrid, SKIN_MIN_SIZE, SkinVertex, face_rect_corners, face_region,
    skin_preview_faces,
};
use super::uv::{CuboidUv, TextureRegion, arm_uv, body_uv, head_uv, leg_uv};
use crate::core::minecraft::capes::{mannequin_texture, read_mannequin};
#[cfg(all(test, windows))]
use crate::core::minecraft::skin_pack_preview::open_skin_texture;
use crate::core::minecraft::skin_pack_preview::{decode_skin_texture, read_skin_texture};
use std::time::Duration;

const SKIN_OVERLAY_INFLATE: f32 = 0.24;
const LEG_WIDTH: f32 = 4.0;
const LIMB_DEPTH: f32 = 4.0;
const WALK_KEYFRAMES: u32 = 128;
const SKIN_PREVIEW_SCALE: f32 = 0.057;
const PREVIEW_CAMERA_DISTANCE: f32 = 3.0;
const WALK_PERIOD: Duration = Duration::from_nanos(1_208_304_867);
const VANILLA_PREVIEW_FRONT_YAW: f32 = 0.0;
const CUSTOM_GEOMETRY_PREVIEW_FRONT_YAW: f32 = std::f32::consts::PI;
/// Atlas size assumed by the vanilla skin UV layout.
const SKIN_ATLAS_UNITS: f32 = 64.0;
const SKIN_LAYER_ALPHA_CUTOFF: f32 = 0.04;
/// The cape hangs from the body top (y = 8) one unit behind the torso back plane.
const CAPE_PIVOT_Y: f32 = 8.0;
const CAPE_PIVOT_Z: f32 = -3.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SkinLayerMode {
    Flat,
    Extruded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CapePreviewMode {
    Cape,
    ElytraFolded,
    ElytraSpread,
}

impl SkinLayerMode {
    pub(super) const fn is_extruded(self) -> bool {
        matches!(self, Self::Extruded)
    }
}

#[derive(Clone)]
pub(super) struct SkinPreviewGeometrySource {
    pub(super) path: String,
    pub(super) identifier: String,
    pub(super) initial_pose: Option<crate::core::minecraft::skin_packs::pose::Rotations>,
}

/// Immutable preview resources: a retained scene view plus the skin atlas it samples.
#[derive(Clone)]
pub(super) struct SkinPreviewMeshes {
    scene_view: Arc<SceneView>,
    walk_scene_view: Arc<SceneView>,
    run_scene_view: Arc<SceneView>,
    _textures: Vec<Arc<TextureAsset>>,
    walk_period: Duration,
    walk_track_count: usize,
    front_yaw: f32,
    authored_rig: bool,
    bounds: Option<Aabb>,
}

impl SkinPreviewMeshes {
    pub(super) const fn uses_authored_rig(&self) -> bool {
        self.authored_rig
    }

    pub(super) const fn has_walk_animation(&self) -> bool {
        self.walk_track_count != 0
    }

    fn walk_clip_time(&self, elapsed: Duration) -> Duration {
        if self.walk_track_count == 0 || self.walk_period.is_zero() {
            return Duration::ZERO;
        }
        let period_nanos = self.walk_period.as_nanos();
        let phase_nanos = elapsed.as_nanos() % period_nanos;
        Duration::from_nanos(
            u64::try_from(phase_nanos)
                .expect("skin preview walk period is shorter than u64 nanoseconds"),
        )
    }
}

#[derive(Clone)]
struct SkinPreviewPartMesh {
    part: SkinPreviewPart,
    base_mesh: Arc<Mesh>,
    layer_mesh: Option<Arc<Mesh>>,
}

#[derive(Clone, Copy)]
pub(super) enum SkinPreviewPart {
    Head,
    Body,
    RightArm {
        width: f32,
    },
    LeftArm {
        width: f32,
    },
    RightLeg,
    LeftLeg,
    CustomGeometryBone {
        role: CustomGeometryBoneRole,
        pivot: [f32; 3],
    },
}

pub(super) fn skin_player_mesh(
    texture_path: &Path,
    slim_arms: bool,
    layer_mode: SkinLayerMode,
    geometry_source: Option<SkinPreviewGeometrySource>,
    cape_texture_path: Option<&Path>,
    cape_elytra_texture_path: Option<&Path>,
    cape_mode: CapePreviewMode,
) -> Result<Arc<SkinPreviewMeshes>, String> {
    // The cache is entered only by background preview requests, not rendering
    // frames. Exact input bytes are hashed once, and decoded/parsed only on a
    // miss. Old revisions remain alive only while owners retain their Arc.
    const CACHE_CAPACITY: usize = 32;
    static CACHE: OnceLock<Mutex<IndexMap<String, Arc<SkinPreviewMeshes>>>> = OnceLock::new();

    let read_optional = |path: Option<&Path>| -> Result<Option<Vec<u8>>, String> {
        path.map(|path| read_skin_texture(path).map_err(|error| format!("{error:#}")))
            .transpose()
    };
    let content_key = |bytes: Option<&[u8]>| bytes.map(xxhash_rust::xxh3::xxh3_128);
    let mannequin = cape_texture_path.and_then(|_| read_mannequin(texture_path));
    let texture_bytes = if cape_texture_path.is_some() {
        None
    } else {
        read_optional(Some(texture_path))?
    };
    let cape_bytes = read_optional(cape_texture_path)?;
    let elytra_bytes = read_optional(cape_elytra_texture_path)?;
    let geometry_raw = geometry_source
        .as_ref()
        .map(|source| read_geometry_source(Path::new(&source.path)))
        .transpose()?;
    let geometry_cache_key = geometry_source
        .as_ref()
        .zip(geometry_raw.as_deref())
        .map_or_else(
            || "geometry=none".to_string(),
            |(geometry, raw)| {
                format!(
                    "geometry={:?}|id={:?}|pose={:?}|content={:032x}",
                    geometry.path,
                    geometry.identifier,
                    geometry.initial_pose,
                    xxhash_rust::xxh3::xxh3_128(raw.as_bytes())
                )
            },
        );
    let dummy_key = content_key(mannequin.as_ref().map(|(_, bytes)| bytes.as_slice()));
    let texture_key = content_key(texture_bytes.as_deref());
    let cape_key = content_key(cape_bytes.as_deref());
    let elytra_key = content_key(elytra_bytes.as_deref());
    let cache_key = format!(
        "{texture_path:?}|texture={texture_key:?}|slim={slim_arms}|layer={layer_mode:?}|{geometry_cache_key}|dummy={dummy_key:?}|cape={cape_texture_path:?}:{cape_key:?}|elytra={cape_elytra_texture_path:?}:{elytra_key:?}|cape_mode={cape_mode:?}",
    );
    let cache = CACHE.get_or_init(|| Mutex::new(IndexMap::new()));
    if let Ok(mut cache) = cache.lock()
        && let Some(meshes) = cache.shift_remove(&cache_key)
    {
        let result = meshes.clone();
        cache.insert(cache_key, meshes);
        return Ok(result);
    }

    let decode_optional =
        |path: Option<&Path>, bytes: Option<&[u8]>| -> Result<Option<Arc<TextureAsset>>, String> {
            path.zip(bytes)
                .map(|(path, bytes)| {
                    let image =
                        decode_skin_texture(path, bytes).map_err(|error| format!("{error:#}"))?;
                    skin_texture_asset(&image)
                })
                .transpose()
        };
    let image = if cape_texture_path.is_some() {
        mannequin_texture(mannequin.as_ref().map(|(_, bytes)| bytes.as_slice()))
    } else {
        decode_skin_texture(
            texture_path,
            texture_bytes
                .as_deref()
                .expect("ordinary skin bytes were read"),
        )
        .map_err(|error| format!("{error:#}"))?
    };
    let texture = skin_texture_asset(&image)?;
    let cape_texture = decode_optional(cape_texture_path, cape_bytes.as_deref())?;
    let cape_elytra_texture = decode_optional(cape_elytra_texture_path, elytra_bytes.as_deref())?;
    let meshes = if let Some((geometry_source, raw)) =
        geometry_source.as_ref().zip(geometry_raw.as_deref())
        && let Some(custom_mesh) = build_mesh_from_source(
            &image,
            raw,
            &geometry_source.identifier,
            geometry_source.initial_pose.as_ref(),
        )? {
        Arc::new(build_meshes(image, texture, custom_mesh)?)
    } else {
        Arc::new(build_skin_player_meshes(
            texture,
            slim_arms,
            layer_mode,
            cape_texture,
            cape_elytra_texture,
            cape_mode,
        )?)
    };
    if let Ok(mut cache) = cache.lock() {
        // Another worker may have built the same request while this one was
        // decoding. Prefer its retained value rather than duplicating resources.
        if let Some(existing) = cache.shift_remove(&cache_key) {
            let result = existing.clone();
            cache.insert(cache_key, existing);
            return Ok(result);
        }
        cache.insert(cache_key, meshes.clone());
        while cache.len() > CACHE_CAPACITY {
            cache.shift_remove_index(0);
        }
    }
    Ok(meshes)
}

/// Samples the preview scene at one camera pose.
#[cfg(test)]
pub(super) fn skin_preview_scene_view(
    meshes: &SkinPreviewMeshes,
    view_yaw: f32,
    view_pitch: f32,
    view_zoom: f32,
    walk_time: Duration,
) -> Result<Arc<SceneView>, String> {
    skin_preview_motion_scene_view(meshes, view_yaw, view_pitch, view_zoom, walk_time, false)
}

pub(super) fn skin_preview_motion_scene_view(
    meshes: &SkinPreviewMeshes,
    view_yaw: f32,
    view_pitch: f32,
    view_zoom: f32,
    gait_time: Duration,
    running: bool,
) -> Result<Arc<SceneView>, String> {
    let scale = SKIN_PREVIEW_SCALE;
    let scene_transform = Transform {
        scale: Vec3::new(scale, scale, scale),
        ..Transform::IDENTITY
    }
    .matrix();
    let zoom = view_zoom.max(0.01);
    let camera = match meshes.bounds {
        Some(bounds) => skin_preview_orbit_camera(
            bounds.transformed(scene_transform),
            view_yaw + meshes.front_yaw,
            view_pitch,
            zoom,
        )?,
        None => Camera::orthographic(
            Vec3::new(0.0, 0.0, PREVIEW_CAMERA_DISTANCE),
            Vec3::ZERO,
            Vec3::Y,
            2.0 / zoom,
            0.1,
            100.0,
        ),
    };
    let base_view = if gait_time.is_zero() {
        &meshes.scene_view
    } else if running {
        &meshes.run_scene_view
    } else {
        &meshes.walk_scene_view
    };
    let scene_view = base_view
        .with_camera(camera)
        .with_scene_transform(scene_transform)
        .map_err(|error| error.to_string())?
        .with_animation_time(meshes.walk_clip_time(gait_time));
    Ok(Arc::new(scene_view))
}

/// Builds a rotation-invariant orthographic orbit camera for skin previews.
///
/// Re-fitting an AABB after every yaw/pitch change changes the orthographic height because the
/// projected AABB extents depend on camera direction. That turns a vertical orbit drag into an
/// unintended zoom. A bounding sphere has the same projected radius at every orbit angle, so the
/// view scale stays constant while still leaving enough room for any orientation.
fn skin_preview_orbit_camera(
    bounds: Aabb,
    view_yaw: f32,
    view_pitch: f32,
    zoom: f32,
) -> Result<Camera, String> {
    let center = (bounds.min + bounds.max) * 0.5;
    let radius = (bounds.max - bounds.min).length() * 0.5;
    if !center.is_finite() || !radius.is_finite() || radius <= f32::EPSILON {
        return Err("skin preview bounds are invalid".to_string());
    }

    let padding = 1.1;
    let base_height = (radius * 2.0 * padding).max(f32::EPSILON);
    let near = 0.1;
    let distance = PREVIEW_CAMERA_DISTANCE.max(radius + near + 0.01);
    let far = 100.0_f32.max(distance + radius + 1.0);

    OrbitCamera::new(
        center,
        -view_yaw,
        view_pitch,
        distance,
        Projection::Orthographic {
            height: base_height,
            near,
            far,
        },
    )
    .and_then(|camera| camera.zoom(zoom.recip()))
    .map(OrbitCamera::camera)
    .map_err(|error| error.to_string())
}

/// Uploads the skin atlas as an sRGB texture.
///
/// Skin previews use unlit materials and neutral vertex colors, so the sampled atlas remains at its
/// authored color without synthetic face shading.
fn skin_texture_asset(image: &DynamicImage) -> Result<Arc<TextureAsset>, String> {
    let (width, height) = image.dimensions();
    let rgba = image.to_rgba8();
    TextureAsset::rgba8(width, height, Arc::<[u8]>::from(rgba.into_raw()))
        .map(Arc::new)
        .map_err(|error| error.to_string())
}

fn build_meshes(
    image: DynamicImage,
    texture: Arc<TextureAsset>,
    custom_mesh: CustomGeometryMesh,
) -> Result<SkinPreviewMeshes, String> {
    let mut parts = Vec::with_capacity(custom_mesh.parts.len());
    let size = image.dimensions();

    for custom_part in custom_mesh.parts {
        if custom_part.indices.is_empty() {
            continue;
        }
        parts.push(CustomGeometryPartMesh {
            role: custom_part.role,
            pivot: custom_part.pivot,
            double_sided: custom_part.double_sided,
            vertices: custom_part.vertices,
            indices: custom_part.indices,
        });
    }
    if parts.is_empty() {
        return Err(t!(
            "SkinPreview.error.geometry_empty",
            width = size.0,
            height = size.1
        )
        .to_string());
    }

    let mut scene = Scene::new();
    // Preserve authored alpha (translucent wings, slime, portals, etc.) rather
    // than promoting every nonzero texel to an opaque surface. Keep opaque
    // texels in the depth-writing pass, grouped by their culling policy.
    let opaque = [
        baked_skin_material(AlphaMode::Opaque, false),
        baked_skin_material(AlphaMode::Opaque, true),
    ];
    let blended = [
        baked_skin_material(AlphaMode::Blend, false),
        baked_skin_material(AlphaMode::Blend, true),
    ];
    let mut tracks = Vec::new();
    let mut run_tracks = Vec::new();

    for part in parts {
        let (pivot, mesh_offset, swing_sign) =
            skin_part_layout(SkinPreviewPart::CustomGeometryBone {
                role: part.role,
                pivot: part.pivot,
            });
        let node = scene
            .insert(
                None,
                Node::new().with_transform(Transform {
                    translation: vec3(pivot),
                    ..Transform::IDENTITY
                }),
            )
            .map_err(|error| error.to_string())?;
        let side = usize::from(part.double_sided);
        for (alpha_mode, mesh) in split_custom_alpha(part.vertices, part.indices)? {
            let material = if alpha_mode == AlphaMode::Blend {
                &blended[side]
            } else {
                &opaque[side]
            };
            insert_mesh_node(&mut scene, node, mesh_offset, Arc::new(mesh), material)?;
        }
        if swing_sign != 0.0 {
            tracks.push(skin_gait_track(node, swing_sign, 0.55)?);
            run_tracks.push(skin_gait_track(node, swing_sign, 1.0)?);
        }
    }

    finish_skin_preview(
        scene,
        texture,
        None,
        None,
        tracks,
        run_tracks,
        CUSTOM_GEOMETRY_PREVIEW_FRONT_YAW,
        true,
    )
}

fn split_custom_alpha(
    vertices: Vec<SkinVertex>,
    indices: Vec<u32>,
) -> Result<Vec<(AlphaMode, Mesh)>, String> {
    if vertices.iter().all(|v| v.color[3] >= 1.) {
        return Ok(vec![(
            AlphaMode::Opaque,
            build_skin_mesh(vertices, indices)?,
        )]);
    }
    if vertices.iter().all(|v| v.color[3] < 1.) {
        return Ok(vec![(
            AlphaMode::Blend,
            build_skin_mesh(vertices, indices)?,
        )]);
    }
    // The authored-geometry builder emits per-texel triangles whose three
    // vertices have the same coverage. Do not copy the entire vertex stream
    // into both materials when only a few pixels are translucent.
    let mut solid = Vec::new();
    let mut translucent = Vec::new();
    for triangle in indices.chunks_exact(3) {
        let lookup = |index: u32| {
            vertices
                .get(index as usize)
                .copied()
                .ok_or_else(|| t!("SkinPreview.error.index_out_of_range").to_string())
        };
        let triangle = [
            lookup(triangle[0])?,
            lookup(triangle[1])?,
            lookup(triangle[2])?,
        ];
        let output = if triangle.iter().all(|v| v.color[3] >= 1.) {
            &mut solid
        } else {
            &mut translucent
        };
        output.extend(triangle);
    }
    let mut meshes = Vec::new();
    for (alpha, vertices) in [(AlphaMode::Opaque, solid), (AlphaMode::Blend, translucent)] {
        if !vertices.is_empty() {
            let count = u32::try_from(vertices.len()).map_err(|error| error.to_string())?;
            meshes.push((alpha, build_skin_mesh(vertices, (0..count).collect())?));
        }
    }
    Ok(meshes)
}

fn build_skin_player_meshes(
    texture: Arc<TextureAsset>,
    slim_arms: bool,
    layer_mode: SkinLayerMode,
    cape_texture: Option<Arc<TextureAsset>>,
    cape_elytra_texture: Option<Arc<TextureAsset>>,
    cape_mode: CapePreviewMode,
) -> Result<SkinPreviewMeshes, String> {
    let (width, height) = (texture.width(), texture.height());
    if width < SKIN_MIN_SIZE || height < 32 {
        return Err(t!(
            "SkinPreview.error.texture_too_small",
            width = width,
            height = height
        )
        .to_string());
    }

    let has_extended_skin = height >= 64;
    let arm_width = if slim_arms { 3.0 } else { 4.0 };
    let extruded = layer_mode.is_extruded();
    let mut parts = Vec::with_capacity(6);
    push_part(
        &mut parts,
        SkinPreviewPart::Head,
        CuboidSize {
            width: 8.0,
            height: 8.0,
            depth: 8.0,
        },
        head_uv(false),
        has_extended_skin.then(|| head_uv(true)),
        extruded,
    )?;
    push_part(
        &mut parts,
        SkinPreviewPart::Body,
        CuboidSize {
            width: 8.0,
            height: 12.0,
            depth: 4.0,
        },
        body_uv(false),
        has_extended_skin.then(|| body_uv(true)),
        extruded,
    )?;
    push_part(
        &mut parts,
        SkinPreviewPart::RightArm { width: arm_width },
        CuboidSize {
            width: arm_width,
            height: 12.0,
            depth: 4.0,
        },
        arm_uv(false, false, slim_arms),
        has_extended_skin.then(|| arm_uv(false, true, slim_arms)),
        extruded,
    )?;
    push_part(
        &mut parts,
        SkinPreviewPart::LeftArm { width: arm_width },
        CuboidSize {
            width: arm_width,
            height: 12.0,
            depth: 4.0,
        },
        arm_uv(has_extended_skin, false, slim_arms),
        has_extended_skin.then(|| arm_uv(true, true, slim_arms)),
        extruded,
    )?;
    push_part(
        &mut parts,
        SkinPreviewPart::RightLeg,
        CuboidSize {
            width: LEG_WIDTH,
            height: 12.0,
            depth: LIMB_DEPTH,
        },
        leg_uv(false, false),
        has_extended_skin.then(|| leg_uv(false, true)),
        extruded,
    )?;
    push_part(
        &mut parts,
        SkinPreviewPart::LeftLeg,
        CuboidSize {
            width: LEG_WIDTH,
            height: 12.0,
            depth: LIMB_DEPTH,
        },
        leg_uv(has_extended_skin, false),
        has_extended_skin.then(|| leg_uv(true, true)),
        extruded,
    )?;

    let mut scene = Scene::new();
    let base_material = textured_skin_material(&texture, AlphaMode::Opaque);
    let layer_material = textured_skin_material(&texture, AlphaMode::Mask);
    let mut tracks = Vec::new();
    let mut run_tracks = Vec::new();

    for part in parts {
        let (pivot, mesh_offset, swing_sign) = skin_part_layout(part.part);
        let node = scene
            .insert(
                None,
                Node::new().with_transform(Transform {
                    translation: vec3(pivot),
                    ..Transform::IDENTITY
                }),
            )
            .map_err(|error| error.to_string())?;
        insert_mesh_node(
            &mut scene,
            node,
            mesh_offset,
            part.base_mesh,
            &base_material,
        )?;
        if let Some(layer_mesh) = part.layer_mesh {
            // The overlay shares its part's pivot so both meshes swing together.
            insert_mesh_node(&mut scene, node, mesh_offset, layer_mesh, &layer_material)?;
        }
        if swing_sign != 0.0 {
            tracks.push(skin_gait_track(node, swing_sign, 0.55)?);
            run_tracks.push(skin_gait_track(node, swing_sign, 1.0)?);
        }
    }

    if let Some(cape_texture) = cape_texture.as_ref() {
        insert_cape_preview(
            &mut scene,
            &mut tracks,
            &mut run_tracks,
            cape_texture,
            cape_elytra_texture.as_ref(),
            cape_mode,
        )?;
    }
    finish_skin_preview(
        scene,
        texture,
        cape_texture,
        cape_elytra_texture,
        tracks,
        run_tracks,
        VANILLA_PREVIEW_FRONT_YAW,
        false,
    )
}

/// Inserts the cape panel or vanilla-shaped elytra wings behind the body.
///
/// Cape mode hangs one 10x16x1 panel from the body top with its outer face (1, 1)-(11, 17)
/// toward a viewer behind the player (Bedrock's cape bone is rotated 180° versus Java).
/// Bedrock uses the default wing pose on foot and the level glide pose when spread.
fn insert_cape_preview(
    scene: &mut Scene,
    tracks: &mut Vec<TransformTrack>,
    run_tracks: &mut Vec<TransformTrack>,
    cape_texture: &Arc<TextureAsset>,
    elytra_texture: Option<&Arc<TextureAsset>>,
    mode: CapePreviewMode,
) -> Result<(), String> {
    if cape_texture.width() < 64 || cape_texture.height() < 32 {
        return Err(t!("SkinPreview.error.cape_too_small").to_string());
    }
    if mode == CapePreviewMode::Cape {
        // Bedrock's geometry.cape rotates the cape bone by 180 degrees, so the face a viewer
        // behind the player sees samples the unwrap's front region (1, 1)-(11, 17) — the
        // opposite of the Java/skinview3d cape orientation. Keep the face swap.
        let mut uv = super::uv::cuboid(0, 0, 10, 16, 1);
        std::mem::swap(&mut uv.front, &mut uv.back);
        let mesh = Arc::new(build_cuboid_mesh_atlas(
            CuboidSize {
                width: 10.0,
                height: 16.0,
                depth: 1.0,
            },
            uv,
            0.0,
            64.0,
            32.0,
            false,
        )?);
        let pivot = scene
            .insert(
                None,
                Node::new().with_transform(Transform {
                    translation: Vec3::new(0.0, CAPE_PIVOT_Y, CAPE_PIVOT_Z),
                    rotation: cape_rotation(0.0)?,
                    ..Transform::IDENTITY
                }),
            )
            .map_err(|error| error.to_string())?;
        insert_mesh_node(
            scene,
            pivot,
            [0.0, -8.0, 0.0],
            mesh,
            &textured_skin_material(cape_texture, AlphaMode::Mask),
        )?;
        tracks.push(cape_motion_track(pivot, 0.22, 0.035)?);
        run_tracks.push(cape_motion_track(pivot, 0.46, 0.045)?);
        return Ok(());
    }

    let material = match elytra_texture {
        Some(texture) => {
            if texture.width() < 64 || texture.height() < 32 {
                return Err(t!("SkinPreview.error.elytra_too_small").to_string());
            }
            textured_skin_material(texture, AlphaMode::Mask)
        }
        None => textured_skin_material(cape_texture, AlphaMode::Mask),
    };
    // vanilla/animations/elytra.animation.json and geometry.elytra in models/mobs.json.
    // The wing boxes start four units below the pivot. Reflect Bedrock Z into preview space.
    let (inset, lift, tilt, flare) = match mode {
        CapePreviewMode::ElytraSpread => (2.0, 2.0, 20_f32, 90_f32),
        _ => (4.5, 4.0, 15_f32, 13_f32),
    };
    let scale = 1.067;
    let tilt = Quat::from_axis_angle(Vec3::X, tilt.to_radians())
        .ok_or_else(|| t!("SkinPreview.error.invalid_elytra_angle").to_string())?;
    for side in [-1.0, 1.0] {
        let mesh = Arc::new(build_cuboid_mesh_atlas(
            CuboidSize {
                width: 10.0,
                height: 20.0,
                depth: 2.0,
            },
            super::uv::cuboid(22, 0, 10, 20, 2),
            0.0,
            64.0,
            32.0,
            side > 0.0,
        )?);
        let pivot = scene
            .insert(
                None,
                Node::new().with_transform(Transform {
                    translation: Vec3::new(
                        -side * inset * scale,
                        CAPE_PIVOT_Y + lift * scale,
                        -2.0 * scale,
                    ),
                    rotation: Quat::from_axis_angle(Vec3::Z, side * flare.to_radians())
                        .ok_or_else(|| t!("SkinPreview.error.invalid_elytra_angle").to_string())?,
                    scale: Vec3::new(scale, scale, scale),
                }),
            )
            .map_err(|error| error.to_string())?;
        let wing = scene
            .insert(
                Some(pivot),
                Node::new().with_transform(Transform {
                    rotation: tilt,
                    scale: Vec3::new(1.0, 1.0, 2.0),
                    ..Transform::IDENTITY
                }),
            )
            .map_err(|error| error.to_string())?;
        insert_mesh_node(scene, wing, [side * 5.0, -14.0, -1.0], mesh, &material)?;
    }
    Ok(())
}

fn cape_rotation(flap: f32) -> Result<Quat, String> {
    // animation.player.cape, with the back pointing toward negative Z here.
    Quat::from_axis_angle(Vec3::X, (6.0 + 126.0 * flap).to_radians())
        .ok_or_else(|| t!("SkinPreview.error.invalid_cape_animation").to_string())
}

fn cape_motion_track(
    node: gpui_3d::NodeId,
    lift: f32,
    sway: f32,
) -> Result<TransformTrack, String> {
    // Approximate the engine's cape_flap_amount with two delayed pulses per stride.
    let mut keys = Vec::with_capacity(33);
    for step in 0..=32 {
        let phase = std::f32::consts::TAU * step as f32 / 16.0;
        let flap = lift - sway * (phase - 0.6).cos();
        keys.push(Keyframe::new(WALK_PERIOD * step / 32, cape_rotation(flap)?));
    }
    Ok(TransformTrack::new(node)
        .with_rotation(RotationTrack::new(keys).map_err(|error| error.to_string())?))
}

/// Inserts one animated part: a pivot node plus one mesh node offset into place.
#[cfg(test)]
fn insert_part_node(
    scene: &mut Scene,
    pivot: [f32; 3],
    mesh_offset: [f32; 3],
    mesh: Arc<Mesh>,
    material: &Arc<Material>,
) -> Result<gpui_3d::NodeId, String> {
    let pivot_node = scene
        .insert(
            None,
            Node::new().with_transform(Transform {
                translation: vec3(pivot),
                ..Transform::IDENTITY
            }),
        )
        .map_err(|error| error.to_string())?;
    insert_mesh_node(scene, pivot_node, mesh_offset, mesh, material)?;
    Ok(pivot_node)
}

/// Attaches one mesh node under an existing pivot node.
fn insert_mesh_node(
    scene: &mut Scene,
    pivot_node: gpui_3d::NodeId,
    mesh_offset: [f32; 3],
    mesh: Arc<Mesh>,
    material: &Arc<Material>,
) -> Result<(), String> {
    let node = Node::new()
        .with_mesh(mesh)
        .with_materials([material.clone()])
        .with_transform(Transform {
            translation: vec3(mesh_offset),
            ..Transform::IDENTITY
        });
    scene
        .insert(Some(pivot_node), node)
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn finish_skin_preview(
    scene: Scene,
    texture: Arc<TextureAsset>,
    cape_texture: Option<Arc<TextureAsset>>,
    cape_elytra_texture: Option<Arc<TextureAsset>>,
    tracks: Vec<TransformTrack>,
    run_tracks: Vec<TransformTrack>,
    front_yaw: f32,
    authored_rig: bool,
) -> Result<SkinPreviewMeshes, String> {
    let bounds = scene.bounds().map_err(|error| error.to_string())?;
    let walk_track_count = tracks.len();
    let camera = Camera::orthographic(
        Vec3::new(0.0, 0.0, PREVIEW_CAMERA_DISTANCE),
        Vec3::ZERO,
        Vec3::Y,
        2.0,
        0.1,
        100.0,
    );
    let mut textures = vec![texture];
    if let Some(cape_texture) = cape_texture {
        textures.push(cape_texture);
    }
    if let Some(cape_elytra_texture) = cape_elytra_texture {
        textures.push(cape_elytra_texture);
    }
    let scene_view = SceneView::new(Arc::new(scene), camera)
        .with_textures(textures.clone())
        .map_err(|error| error.to_string())?
        .with_projection_region(ProjectionRegion::VisibleSquare)
        .with_projection_inset(6.0, 0.08)
        .map_err(|error| error.to_string())?
        .with_blend_edge_feather(1.0)
        .map_err(|error| error.to_string())?
        .with_sampling(TextureSampling::Nearest);

    let run_scene_view = scene_view
        .with_animation(run_tracks, Duration::ZERO)
        .map_err(|error| error.to_string())?;
    let walk_scene_view = scene_view
        .with_animation(tracks, Duration::ZERO)
        .map_err(|error| error.to_string())?;
    Ok(SkinPreviewMeshes {
        scene_view: Arc::new(scene_view),
        walk_scene_view: Arc::new(walk_scene_view),
        run_scene_view: Arc::new(run_scene_view),
        _textures: textures,
        walk_period: WALK_PERIOD,
        walk_track_count,
        front_yaw,
        authored_rig,
        bounds,
    })
}

/// Material for parts that sample the skin atlas with their mesh UVs.
fn textured_skin_material(texture: &Arc<TextureAsset>, alpha_mode: AlphaMode) -> Arc<Material> {
    let mut material = Material::new();
    material.alpha_mode = alpha_mode;
    if alpha_mode == AlphaMode::Mask {
        material.alpha_cutoff = SKIN_LAYER_ALPHA_CUTOFF;
    }
    material.shading_model = ShadingModel::Unlit;
    material.double_sided = true;
    material.albedo_texture = Some(texture.id());
    Arc::new(material)
}

/// Material for parts whose colors were baked into the vertex stream.
fn baked_skin_material(alpha_mode: AlphaMode, double_sided: bool) -> Arc<Material> {
    let mut material = Material::new();
    material.alpha_mode = alpha_mode;
    material.shading_model = ShadingModel::Unlit;
    material.double_sided = double_sided;
    Arc::new(material)
}

fn skin_gait_track(
    node: gpui_3d::NodeId,
    swing_sign: f32,
    amplitude: f32,
) -> Result<TransformTrack, String> {
    let mut keys = Vec::with_capacity(usize::try_from(WALK_KEYFRAMES).unwrap_or(0) + 1);
    let frame_count = u16::try_from(WALK_KEYFRAMES).map_err(|error| error.to_string())?;
    for step in 0..=WALK_KEYFRAMES {
        let step = u16::try_from(step).map_err(|error| error.to_string())?;
        let time = Duration::from_nanos(
            u64::try_from(WALK_PERIOD.as_nanos() * u128::from(step) / u128::from(WALK_KEYFRAMES))
                .map_err(|error| error.to_string())?,
        );
        let phase = std::f32::consts::TAU * f32::from(step) / f32::from(frame_count);
        let angle = phase.sin() * amplitude * swing_sign;
        let rotation = Quat::from_axis_angle(Vec3::X, angle)
            .ok_or_else(|| t!("SkinPreview.error.invalid_animation_rotation").to_string())?;
        keys.push(Keyframe::new(time, rotation));
    }
    let rotation = RotationTrack::new(keys).map_err(|error| error.to_string())?;
    Ok(TransformTrack::new(node).with_rotation(rotation))
}

fn push_part(
    parts: &mut Vec<SkinPreviewPartMesh>,
    part: SkinPreviewPart,
    size: CuboidSize,
    base_uv: CuboidUv,
    overlay_uv: Option<CuboidUv>,
    extruded: bool,
) -> Result<(), String> {
    let base_mesh = Arc::new(build_cuboid_mesh(size, base_uv, 0.0)?);
    let layer_mesh = match overlay_uv.filter(|_| extruded) {
        Some(overlay_uv) => Some(Arc::new(build_cuboid_mesh(
            size,
            overlay_uv,
            SKIN_OVERLAY_INFLATE,
        )?)),
        None => None,
    };
    parts.push(SkinPreviewPartMesh {
        part,
        base_mesh,
        layer_mesh,
    });
    Ok(())
}

/// Builds one textured cuboid: six quads whose UVs address the skin atlas.
///
/// One cuboid replaces the previous per-texel tessellation, which emitted a quad per preview texel
/// and another side quad per overlay texel. Neighbouring texel quads also overlapped along the
/// texture's vertical axis, which produced the see-through seams in the preview.
fn build_cuboid_mesh(size: CuboidSize, uv: CuboidUv, inflate: f32) -> Result<Mesh, String> {
    build_cuboid_mesh_atlas(size, uv, inflate, SKIN_ATLAS_UNITS, SKIN_ATLAS_UNITS, false)
}

/// Builds one textured cuboid; `mirror` flips the geometry in X (same UVs), matching
/// skinview3d's `scale.x = -1` wing mirror.
fn build_cuboid_mesh_atlas(
    size: CuboidSize,
    uv: CuboidUv,
    inflate: f32,
    atlas_width: f32,
    atlas_height: f32,
    mirror: bool,
) -> Result<Mesh, String> {
    let grid = FaceGrid {
        width: 1,
        height: 1,
    };
    let run = ColorRun {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        color_index: 0,
    };
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);

    for face in skin_preview_faces() {
        let region = face_region(uv, *face);
        let corners = face_rect_corners(size, *face, grid, run, inflate);
        let texture = face_texture_rect(region, atlas_width, atlas_height);
        let shade = shade_cuboid_face(*face);
        let base = u32::try_from(vertices.len()).map_err(|error| error.to_string())?;
        for corner in 0..4 {
            let mut position = corners[corner];
            if mirror {
                position[0] = -position[0];
            }
            vertices.push(Vertex {
                position: vec3(position),
                normal: cuboid_face_normal(*face),
                uv: Vec2::new(texture[corner][0], texture[corner][1]),
                color: [shade, shade, shade, 1.0],
            });
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    Mesh::new(vertices, indices)
        .map(|mesh| mesh.with_uv_regions(true))
        .map_err(|error| error.to_string())
}

/// Texture rectangle for one atlas face in the corner order used by [`face_rect_corners`].
fn face_texture_rect(region: TextureRegion, atlas_width: f32, atlas_height: f32) -> [[f32; 2]; 4] {
    let left = region.x as f32 / atlas_width;
    let right = (region.x + region.width) as f32 / atlas_width;
    let top = region.y as f32 / atlas_height;
    let bottom = (region.y + region.height) as f32 / atlas_height;
    [[left, bottom], [right, bottom], [right, top], [left, top]]
}

fn cuboid_face_normal(face: Face) -> Vec3 {
    match face {
        Face::Top => Vec3::Y,
        Face::Bottom => -Vec3::Y,
        Face::Right => -Vec3::X,
        Face::Left => Vec3::X,
        Face::Front => Vec3::Z,
        Face::Back => -Vec3::Z,
    }
}

/// Builds a mesh whose colors were baked into the vertex stream.
fn build_skin_mesh(vertices: Vec<SkinVertex>, indices: Vec<u32>) -> Result<Mesh, String> {
    let mut normals = vec![Vec3::ZERO; vertices.len()];
    let mut edge_masks = Vec::with_capacity(indices.len() / 3);
    for triangle in indices.chunks_exact(3) {
        let a_index = usize::try_from(triangle[0]).map_err(|error| error.to_string())?;
        let b_index = usize::try_from(triangle[1]).map_err(|error| error.to_string())?;
        let c_index = usize::try_from(triangle[2]).map_err(|error| error.to_string())?;
        let Some(a) = vertices.get(a_index) else {
            return Err(t!("SkinPreview.error.index_out_of_range").to_string());
        };
        let Some(b) = vertices.get(b_index) else {
            return Err(t!("SkinPreview.error.index_out_of_range").to_string());
        };
        let Some(c) = vertices.get(c_index) else {
            return Err(t!("SkinPreview.error.index_out_of_range").to_string());
        };
        let edge1 = vec3(b.position) - vec3(a.position);
        let edge2 = vec3(c.position) - vec3(a.position);
        let normal = edge1.cross(edge2).normalized().unwrap_or(Vec3::Y);
        for index in [a_index, b_index, c_index] {
            normals[index] = normals[index] + normal;
        }
        let mask = a.edge_mask;
        edge_masks.push(TriangleEdgeMask::new([
            mask & 1 != 0,
            mask & 2 != 0,
            mask & 4 != 0,
        ]));
    }

    let vertices = vertices
        .into_iter()
        .zip(normals)
        .map(|(vertex, normal)| Vertex {
            position: vec3(vertex.position),
            normal: normal.normalized().unwrap_or(Vec3::Y),
            uv: Vec2::ZERO,
            color: skin_vertex_color_to_linear(vertex.color),
        })
        .collect::<Vec<_>>();
    let mesh = Mesh::new(vertices, indices).map_err(|error| error.to_string())?;
    if edge_masks
        .iter()
        .all(|mask| *mask == TriangleEdgeMask::NONE)
    {
        Ok(mesh)
    } else {
        mesh.with_edge_masks(edge_masks)
            .map_err(|error| error.to_string())
    }
}

/// Converts CPU-baked skin texels from the PNG's sRGB encoding into the linear vertex-color
/// space required by gpui-3d. Alpha is coverage, not a color channel, so it stays unmodified.
fn skin_vertex_color_to_linear(color: [f32; 4]) -> [f32; 4] {
    [
        srgb_channel_to_linear(color[0]),
        srgb_channel_to_linear(color[1]),
        srgb_channel_to_linear(color[2]),
        color[3],
    ]
}

fn srgb_channel_to_linear(channel: f32) -> f32 {
    let channel = channel.clamp(0.0, 1.0);
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn vec3(value: [f32; 3]) -> Vec3 {
    Vec3::new(value[0], value[1], value[2])
}

fn skin_part_layout(part: SkinPreviewPart) -> ([f32; 3], [f32; 3], f32) {
    match part {
        SkinPreviewPart::Head => ([0.0; 3], [0.0, 12.0, 0.0], 0.0),
        SkinPreviewPart::Body => ([0.0; 3], [0.0, 2.0, 0.0], 0.0),
        SkinPreviewPart::RightArm { width } => {
            let center_x = -4.0 - width * 0.5;
            ([center_x, 8.0, 0.0], [0.0, -6.0, 0.0], 1.0)
        }
        SkinPreviewPart::LeftArm { width } => {
            let center_x = 4.0 + width * 0.5;
            ([center_x, 8.0, 0.0], [0.0, -6.0, 0.0], -1.0)
        }
        SkinPreviewPart::RightLeg => ([-2.0, -4.0, 0.0], [0.0, -6.0, 0.0], -1.0),
        SkinPreviewPart::LeftLeg => ([2.0, -4.0, 0.0], [0.0, -6.0, 0.0], 1.0),
        SkinPreviewPart::CustomGeometryBone { role, pivot } => (
            pivot,
            [-pivot[0], -pivot[1], -pivot[2]],
            match role {
                CustomGeometryBoneRole::RightArm | CustomGeometryBoneRole::LeftLeg => 1.0,
                CustomGeometryBoneRole::LeftArm | CustomGeometryBoneRole::RightLeg => -1.0,
                CustomGeometryBoneRole::Static
                | CustomGeometryBoneRole::Head
                | CustomGeometryBoneRole::Body => 0.0,
            },
        ),
    }
}

#[cfg(test)]
mod tests;
