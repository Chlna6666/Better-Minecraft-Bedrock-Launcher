use super::super::color::Face;
use super::super::uv::head_uv;
use super::*;
use gpui_3d::{AlphaMode, Mesh, PreparedScene, Vec3, Vertex};
use image::{DynamicImage, ImageBuffer, Rgba};
use std::time::Duration;

/// A skin texture whose head-front region carries a recognizable per-texel pattern.
fn patterned_skin() -> DynamicImage {
    let mut image = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
    // Head front: x 8..16, y 8..16. Left half red, right half blue.
    for y in 8..16u32 {
        for x in 8..16u32 {
            let color = if x < 12 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 255])
            };
            image.put_pixel(x, y, color);
        }
    }
    // Body front: x 20..28, y 20..32. Solid green.
    for y in 20..32u32 {
        for x in 20..28u32 {
            image.put_pixel(x, y, Rgba([0, 255, 0, 255]));
        }
    }
    DynamicImage::ImageRgba8(image)
}

#[test]
fn default_pose_places_limbs_on_body_sides() {
    for (part, expected_pivot, expected_center) in [
        (
            SkinPreviewPart::RightArm { width: 4.0 },
            [-6.0, 8.0, 0.0],
            [-6.0, 2.0, 0.0],
        ),
        (
            SkinPreviewPart::LeftArm { width: 4.0 },
            [6.0, 8.0, 0.0],
            [6.0, 2.0, 0.0],
        ),
        (
            SkinPreviewPart::RightArm { width: 3.0 },
            [-5.5, 8.0, 0.0],
            [-5.5, 2.0, 0.0],
        ),
        (
            SkinPreviewPart::RightLeg,
            [-2.0, -4.0, 0.0],
            [-2.0, -10.0, 0.0],
        ),
        (
            SkinPreviewPart::LeftLeg,
            [2.0, -4.0, 0.0],
            [2.0, -10.0, 0.0],
        ),
    ] {
        let (pivot, mesh_offset, _) = skin_part_layout(part);
        assert_translation(pivot, expected_pivot);
        assert_translation(
            [
                pivot[0] + mesh_offset[0],
                pivot[1] + mesh_offset[1],
                pivot[2] + mesh_offset[2],
            ],
            expected_center,
        );
    }
}

#[test]
fn custom_geometry_limb_keeps_its_authored_pivot() {
    let pivot = [5.0, 6.0, 0.0];
    let (parent_translation, mesh_offset, swing_sign) =
        skin_part_layout(SkinPreviewPart::CustomGeometryBone {
            role: CustomGeometryBoneRole::LeftArm,
            pivot,
        });

    assert_point_near(parent_translation, pivot);
    assert_point_near(mesh_offset, [-pivot[0], -pivot[1], -pivot[2]]);
    assert_eq!(swing_sign, -1.0);
}

#[test]
fn cuboid_faces_use_outward_winding() {
    let size = CuboidSize {
        width: 8.0,
        height: 8.0,
        depth: 8.0,
    };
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

    for (face, expected_axis, expected_sign) in [
        (Face::Front, 2, 1.0),
        (Face::Back, 2, -1.0),
        (Face::Right, 0, -1.0),
        (Face::Left, 0, 1.0),
        (Face::Top, 1, 1.0),
        (Face::Bottom, 1, -1.0),
    ] {
        let normal = quad_normal(face_rect_corners(size, face, grid, run, 0.0));
        assert!(
            normal[expected_axis] * expected_sign > 0.0,
            "face winding was not outward for axis {expected_axis}: {normal:?}"
        );
    }
}

#[test]
fn a_skin_part_is_one_textured_cuboid() {
    let mesh = build_cuboid_mesh(
        CuboidSize {
            width: 8.0,
            height: 8.0,
            depth: 8.0,
        },
        head_uv(false),
        0.0,
    )
    .expect("cuboid mesh should build");

    // Six faces as six independent quads: 36 indices over 24 shared corners.
    assert_eq!(mesh.indices().len(), 36);
    assert_eq!(mesh.vertices().len(), 24);
    assert!(
        mesh.uses_uv_regions(),
        "a cuboid without texture regions would render flat vertex colors",
    );
}

#[test]
fn cuboid_face_uvs_address_the_authored_atlas_region() {
    let mesh = build_cuboid_mesh(
        CuboidSize {
            width: 8.0,
            height: 8.0,
            depth: 8.0,
        },
        head_uv(false),
        0.0,
    )
    .expect("cuboid mesh should build");
    // The head front region is x 8..16, y 8..16 of a 64x64 atlas.
    let front = mesh
        .vertices()
        .iter()
        .filter(|vertex| vertex.normal.z > 0.5)
        .collect::<Vec<_>>();

    assert_eq!(front.len(), 4);
    let min_u = front.iter().map(|v| v.uv.x).fold(f32::MAX, f32::min);
    let max_u = front.iter().map(|v| v.uv.x).fold(f32::MIN, f32::max);
    let min_v = front.iter().map(|v| v.uv.y).fold(f32::MAX, f32::min);
    let max_v = front.iter().map(|v| v.uv.y).fold(f32::MIN, f32::max);
    assert!(
        (min_u - 0.125).abs() < 1.0e-5,
        "unexpected front u min {min_u}"
    );
    assert!(
        (max_u - 0.25).abs() < 1.0e-5,
        "unexpected front u max {max_u}"
    );
    assert!(
        (min_v - 0.125).abs() < 1.0e-5,
        "unexpected front v min {min_v}"
    );
    assert!(
        (max_v - 0.25).abs() < 1.0e-5,
        "unexpected front v max {max_v}"
    );
}

#[test]
fn cape_preview_tracks_mannequin_changes() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let dummy = dir
        .path()
        .join(crate::core::minecraft::capes::DUMMY_TEXTURE);
    std::fs::create_dir_all(dummy.parent().unwrap())?;
    let cape = dir.path().join("cape.png");
    let panel = image::RgbaImage::from_pixel(64, 32, Rgba([1, 2, 3, 255]));
    panel.save(&cape)?;
    let preview = || {
        skin_player_mesh(
            &dummy,
            false,
            SkinLayerMode::Extruded,
            None,
            Some(&cape),
            None,
            CapePreviewMode::Cape,
        )
    };
    let fallback = preview()?;
    let gray = fallback._textures[0].pixels();
    assert_eq!(&gray[..4], &[145, 153, 161, 255]);
    let skin = patterned_skin();
    skin.save(&dummy)?;
    let loaded = preview()?;
    assert_eq!(loaded._textures[0].pixels(), skin.as_bytes());
    assert_eq!(loaded._textures[1].pixels(), panel.as_raw().as_slice());
    assert!(Arc::ptr_eq(&loaded, &preview()?));
    panel.save(&dummy)?;
    assert_eq!(preview()?._textures[0].pixels(), gray);
    std::fs::write(&dummy, b"broken")?;
    assert_eq!(preview()?._textures[0].pixels(), gray);
    std::fs::remove_file(&dummy)?;
    assert!(Arc::ptr_eq(&fallback, &preview()?));
    Ok(())
}

#[test]
fn appearance_mesh_cache_follows_texture_and_geometry_revisions()
-> Result<(), Box<dyn std::error::Error>> {
    use image::ImageEncoder as _;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use std::fs;

    let dir = tempfile::tempdir()?;
    let texture = dir.path().join("skin.png");
    let cape = dir.path().join("cape.png");
    let elytra = dir.path().join("elytra.png");
    let geometry = dir.path().join("geometry.json");
    let write_png = |path: &Path, width, height, color| -> Result<(), Box<dyn std::error::Error>> {
        let pixels = image::RgbaImage::from_pixel(width, height, Rgba(color));
        let file = fs::File::create(path)?;
        PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter)
            .write_image(
                pixels.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )?;
        Ok(())
    };
    let replace_png =
        |path: &Path, width, height, color| -> Result<(), Box<dyn std::error::Error>> {
            let previous = fs::metadata(path)?;
            let staged = dir.path().join("replacement");
            write_png(&staged, width, height, color)?;
            fs::File::options()
                .write(true)
                .open(&staged)?
                .set_times(fs::FileTimes::new().set_modified(previous.modified()?))?;
            fs::rename(&staged, path)?;
            assert_eq!(fs::metadata(path)?.len(), previous.len());
            assert_eq!(fs::metadata(path)?.modified()?, previous.modified()?);
            Ok(())
        };
    let skin = |geometry_source| {
        skin_player_mesh(
            &texture,
            false,
            SkinLayerMode::Flat,
            geometry_source,
            None,
            None,
            CapePreviewMode::Cape,
        )
    };
    write_png(&texture, 64, 64, [255, 0, 0, 255])?;
    let old = skin(None)?;
    assert!(Arc::ptr_eq(&old, &skin(None)?));
    replace_png(&texture, 64, 64, [0, 0, 255, 255])?;
    let updated = skin(None)?;
    assert!(!Arc::ptr_eq(&old, &updated));
    assert_eq!(&updated._textures[0].pixels()[..4], &[0, 0, 255, 255]);
    assert!(Arc::ptr_eq(&updated, &skin(None)?));

    write_png(&cape, 64, 32, [255, 0, 0, 255])?;
    write_png(&elytra, 64, 32, [0, 255, 0, 255])?;
    let cape_mesh = || {
        skin_player_mesh(
            &texture,
            false,
            SkinLayerMode::Flat,
            None,
            Some(&cape),
            Some(&elytra),
            CapePreviewMode::ElytraSpread,
        )
    };
    let first = cape_mesh()?;
    replace_png(&cape, 64, 32, [0, 0, 255, 255])?;
    let second = cape_mesh()?;
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(&second._textures[1].pixels()[..4], &[0, 0, 255, 255]);
    replace_png(&elytra, 64, 32, [255, 255, 0, 255])?;
    let third = cape_mesh()?;
    assert!(!Arc::ptr_eq(&second, &third));
    assert_eq!(&third._textures[2].pixels()[..4], &[255, 255, 0, 255]);
    assert!(Arc::ptr_eq(&third, &cape_mesh()?));

    let geometry_json = |width| {
        format!(
            r#"{{"format_version":"1.12.0","minecraft:geometry":[{{"description":{{"identifier":"geometry.fixture","texture_width":64,"texture_height":64}},"bones":[{{"name":"body","pivot":[0,0,0],"cubes":[{{"origin":[0,0,0],"size":[{width},8,4],"uv":[0,0]}}]}}]}}]}}"#
        )
    };
    let geometry_input = || {
        Some(SkinPreviewGeometrySource {
            path: geometry.to_string_lossy().into_owned(),
            identifier: "geometry.fixture".into(),
            initial_pose: None,
        })
    };
    fs::write(&geometry, geometry_json(6))?;
    let original_geometry = skin(geometry_input())?;
    assert!(original_geometry.uses_authored_rig());
    let before = fs::metadata(&geometry)?;
    let replacement = dir.path().join("geometry-replacement");
    fs::write(&replacement, geometry_json(7))?;
    fs::File::options()
        .write(true)
        .open(&replacement)?
        .set_times(fs::FileTimes::new().set_modified(before.modified()?))?;
    fs::rename(&replacement, &geometry)?;
    assert_eq!(fs::metadata(&geometry)?.len(), before.len());
    assert_eq!(fs::metadata(&geometry)?.modified()?, before.modified()?);
    let changed = skin(geometry_input())?;
    assert!(changed.uses_authored_rig());
    assert!(!Arc::ptr_eq(&original_geometry, &changed));
    assert!(Arc::ptr_eq(&changed, &skin(geometry_input())?));
    Ok(())
}

#[test]
fn cape_preview_gaits_and_wing_poses() -> Result<(), Box<dyn std::error::Error>> {
    let texture = skin_texture_asset(&patterned_skin())?;
    let build = |mode| {
        let mut scene = Scene::new();
        let mut walk = Vec::new();
        let mut run = Vec::new();
        insert_cape_preview(&mut scene, &mut walk, &mut run, &texture, None, mode)?;
        Ok::<_, String>((scene, walk, run))
    };
    let (cape, walk, run) = build(CapePreviewMode::Cape)?;
    let rest = cape.bounds()?.unwrap();
    for step in 0..=16 {
        let time = WALK_PERIOD * step / 16;
        let walking = cape.evaluate(&walk, time)?.bounds()?.unwrap();
        let running = cape.evaluate(&run, time)?.bounds()?.unwrap();
        assert!(running.min.z < walking.min.z && walking.min.z < rest.min.z);
        assert!(running.min.y > walking.min.y && walking.min.y > rest.min.y);
    }
    let (folded, walk, run) = build(CapePreviewMode::ElytraFolded)?;
    assert!(walk.is_empty() && run.is_empty());
    let folded = folded.bounds()?.unwrap();
    let spread = build(CapePreviewMode::ElytraSpread)?.0.bounds()?.unwrap();
    // At 90 degrees the tip projects the pivot-to-tip length onto X, minus the inset.
    let tip = (24.0 * 20_f32.to_radians().cos() - 2.0) * 1.067;
    assert!((spread.max.x - tip).abs() < 0.001, "{spread:?}");
    assert!(spread.max.x > folded.max.x);
    assert!((spread.min.x + spread.max.x).abs() < 0.001);
    assert!(spread.min.y > folded.min.y);
    Ok(())
}

// These assertions inspect the whole unscaled scene. The initial placeholder camera
// only sees the origin; the UI fits its orbit camera before preparing any draws.
fn prepared_whole_skin(preview: &SkinPreviewMeshes) -> PreparedScene {
    let camera =
        skin_preview_orbit_camera(preview.bounds.unwrap(), preview.front_yaw, 0., 1.).unwrap();
    PreparedScene::new(preview.scene_view.scene(), camera, 1.).unwrap()
}

#[test]
fn prepared_skin_preview_binds_the_skin_texture_to_every_part() {
    let image = patterned_skin();
    let texture = skin_texture_asset(&image).expect("skin texture asset should build");
    let preview = build_skin_player_meshes(
        texture.clone(),
        false,
        SkinLayerMode::Extruded,
        None,
        None,
        CapePreviewMode::Cape,
    )
    .expect("extruded skin preview should build");
    let prepared = prepared_whole_skin(&preview);

    assert_eq!(prepared.draws.len(), 12);
    let mut opaque = 0;
    let mut masked = 0;
    for draw in &prepared.draws {
        assert_eq!(
            draw.material.albedo_texture,
            Some(texture.id()),
            "every preview part must sample the skin atlas instead of flat vertex colors",
        );
        assert!(
            draw.mesh.uses_uv_regions(),
            "a draw without UV regions cannot sample the atlas",
        );
        match draw.material.alpha_mode {
            AlphaMode::Opaque => opaque += 1,
            AlphaMode::Mask => masked += 1,
            AlphaMode::Blend => panic!("preview parts must not need blend ordering"),
        }
    }
    assert_eq!(opaque, 6, "six base parts");
    assert_eq!(masked, 6, "six overlay parts");
}

#[test]
fn layered_and_flat_modes_use_the_authored_layer_alpha() {
    let image = patterned_skin();
    let texture = skin_texture_asset(&image).expect("skin texture asset should build");
    let flat = build_skin_player_meshes(
        texture.clone(),
        false,
        SkinLayerMode::Flat,
        None,
        None,
        CapePreviewMode::Cape,
    )
    .expect("flat skin preview should build");
    let extruded = build_skin_player_meshes(
        texture,
        false,
        SkinLayerMode::Extruded,
        None,
        None,
        CapePreviewMode::Cape,
    )
    .expect("extruded skin preview should build");

    let flat_draws = prepared_whole_skin(&flat).draws.len();
    let extruded_draws = prepared_whole_skin(&extruded).draws.len();

    // Six parts: one pivot node each. The overlay shares its part's pivot, so extruded mode adds
    // one mesh node per part instead of another pivot.
    assert_eq!(flat.scene_view.scene().len(), 12);
    assert_eq!(extruded.scene_view.scene().len(), 18);
    assert_eq!(flat_draws, 6);
    assert_eq!(extruded_draws, 12);
}

#[test]
fn prepared_skin_preview_geometry_stays_small() {
    let image = patterned_skin();
    let texture = skin_texture_asset(&image).expect("skin texture asset should build");
    let preview = build_skin_player_meshes(
        texture,
        false,
        SkinLayerMode::Extruded,
        None,
        None,
        CapePreviewMode::Cape,
    )
    .expect("extruded skin preview should build");
    let prepared = prepared_whole_skin(&preview);

    let triangles = prepared
        .draws
        .iter()
        .map(|draw| draw.mesh.indices().len() / 3)
        .sum::<usize>();
    assert_eq!(
        triangles,
        12 * (6 + 6),
        "six base cuboids and six overlay cuboids, each with twelve triangles",
    );
}

#[test]
fn baked_skin_mesh_converts_srgb_vertex_colors_to_linear() {
    let color = [0.5, 0.25, 1.0, 0.4];
    let vertices = vec![
        SkinVertex {
            position: [0.0, 0.0, 0.0],
            color,
            edge_mask: 0,
        },
        SkinVertex {
            position: [1.0, 0.0, 0.0],
            color,
            edge_mask: 0,
        },
        SkinVertex {
            position: [0.0, 1.0, 0.0],
            color,
            edge_mask: 0,
        },
    ];
    let mesh = build_skin_mesh(vertices, vec![0, 1, 2]).expect("baked skin mesh should build");
    let converted = mesh.vertices()[0].color;

    assert!((converted[0] - 0.21404114).abs() < 1.0e-5);
    assert!((converted[1] - 0.05087609).abs() < 1.0e-5);
    assert!((converted[2] - 1.0).abs() < 1.0e-6);
    assert!((converted[3] - 0.4).abs() < 1.0e-6);
}

#[test]
fn skin_view_changes_reuse_scene_and_renderer_identity() -> Result<(), String> {
    let mesh = Arc::new(
        Mesh::new(
            [
                Vertex {
                    position: Vec3::new(-1.0, -1.0, 0.0),
                    normal: Vec3::Z,
                    uv: Vec2::ZERO,
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                Vertex {
                    position: Vec3::new(1.0, -1.0, 0.0),
                    normal: Vec3::Z,
                    uv: Vec2::ZERO,
                    color: [1.0, 0.0, 0.0, 1.0],
                },
                Vertex {
                    position: Vec3::new(0.0, 1.0, 0.0),
                    normal: Vec3::Z,
                    uv: Vec2::ZERO,
                    color: [1.0, 0.0, 0.0, 1.0],
                },
            ],
            [0, 1, 2],
        )
        .map_err(|error| error.to_string())?,
    );
    let texture = skin_texture_asset(&patterned_skin())?;
    let mut scene = Scene::new();
    let material = baked_skin_material(AlphaMode::Opaque, true);
    insert_part_node(
        &mut scene,
        [0.0, 0.0, 0.0],
        [0.0, 2.0, 0.0],
        mesh,
        &material,
    )?;
    let meshes = finish_skin_preview(
        scene,
        texture,
        None,
        None,
        Vec::new(),
        Vec::new(),
        VANILLA_PREVIEW_FRONT_YAW,
        false,
    )?;
    let base = skin_preview_scene_view(&meshes, 0.0, 0.0, 1.0, Duration::ZERO)?;
    let rotated = skin_preview_scene_view(&meshes, 0.4, -0.2, 1.0, Duration::ZERO)?;
    let zoomed = skin_preview_scene_view(&meshes, 0.0, 0.0, 1.2, Duration::ZERO)?;

    assert!(Arc::ptr_eq(meshes.scene_view.scene(), rotated.scene()));
    assert_eq!(base.scene_transform(), rotated.scene_transform());
    assert_eq!(base.scene_transform(), zoomed.scene_transform());
    assert_ne!(base.camera(), zoomed.camera());
    assert_ne!(base.camera(), rotated.camera());
    let camera = base.camera();
    assert!((camera.eye.x - camera.target.x).abs() < 1.0e-5);
    assert!((camera.eye.y - camera.target.y).abs() < 1.0e-5);
    assert!(camera.eye.z > camera.target.z);
    assert_eq!(meshes.front_yaw, VANILLA_PREVIEW_FRONT_YAW);
    assert!(matches!(camera.projection, Projection::Orthographic { .. }));
    let Projection::Orthographic {
        height: base_height,
        ..
    } = camera.projection
    else {
        unreachable!("skin preview should use orthographic projection")
    };
    let Projection::Orthographic {
        height: rotated_height,
        ..
    } = rotated.camera().projection
    else {
        unreachable!("skin preview should use orthographic projection")
    };
    let Projection::Orthographic {
        height: zoomed_height,
        ..
    } = zoomed.camera().projection
    else {
        unreachable!("skin preview should use orthographic projection")
    };
    assert!(
        (rotated_height - base_height).abs() < 1.0e-6,
        "orbiting must not change skin preview scale",
    );
    assert_eq!(base.camera().target, rotated.camera().target);
    assert!(zoomed_height < base_height);
    assert!((base.camera().target.y - 2.0 * SKIN_PREVIEW_SCALE).abs() < 1.0e-4);
    let view_projection = base.camera().view_projection(1.0).unwrap();
    let front = view_projection.transform4([0.0, 0.5, 0.5, 1.0]);
    let back = view_projection.transform4([0.0, 0.5, -0.5, 1.0]);
    assert!((front[1] / front[3] - back[1] / back[3]).abs() < 1.0e-5);
    assert_eq!(meshes.scene_view.scene().len(), 2);
    Ok(())
}

#[test]
fn orbit_pitch_keeps_rotation_invariant_preview_scale() -> Result<(), String> {
    let texture = skin_texture_asset(&patterned_skin())?;
    let preview = build_skin_player_meshes(
        texture,
        false,
        SkinLayerMode::Extruded,
        None,
        None,
        CapePreviewMode::Cape,
    )?;
    let base = skin_preview_scene_view(&preview, 0.0, 0.0, 1.0, Duration::ZERO)?;
    let upper = skin_preview_scene_view(&preview, 0.0, 0.45, 1.0, Duration::ZERO)?;
    let lower = skin_preview_scene_view(&preview, 0.0, -0.75, 1.0, Duration::ZERO)?;
    let diagonal = skin_preview_scene_view(&preview, 1.25, -0.55, 1.0, Duration::ZERO)?;

    let height = |view: &Arc<SceneView>| match view.camera().projection {
        Projection::Orthographic { height, .. } => height,
        Projection::Perspective { .. } => panic!("skin preview must stay orthographic"),
    };
    let expected = height(&base);
    for actual in [height(&upper), height(&lower), height(&diagonal)] {
        assert!(
            (actual - expected).abs() < 1.0e-6,
            "yaw/pitch must not mutate orthographic preview height",
        );
    }
    Ok(())
}

#[test]
fn custom_geometry_limb_builds_walk_animation() -> Result<(), String> {
    let image = patterned_skin();
    let texture = skin_texture_asset(&image)?;
    let color = [1.0, 1.0, 1.0, 1.0];
    let custom_mesh = CustomGeometryMesh {
        parts: vec![
            CustomGeometryPartMesh {
                role: CustomGeometryBoneRole::Body,
                pivot: [0.0, 2.0, 0.0],
                double_sided: true,
                vertices: vec![
                    SkinVertex {
                        position: [-1.0, 0.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                    SkinVertex {
                        position: [1.0, 0.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                    SkinVertex {
                        position: [0.0, 2.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                ],
                indices: vec![0, 1, 2],
            },
            CustomGeometryPartMesh {
                role: CustomGeometryBoneRole::LeftArm,
                pivot: [4.0, 8.0, 0.0],
                double_sided: true,
                vertices: vec![
                    SkinVertex {
                        position: [4.0, 8.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                    SkinVertex {
                        position: [5.0, 8.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                    SkinVertex {
                        position: [4.0, 3.0, 0.0],
                        color,
                        edge_mask: 0,
                    },
                ],
                indices: vec![0, 1, 2],
            },
        ],
    };

    let preview = build_meshes(image, texture, custom_mesh)?;
    assert!(preview.has_walk_animation());
    assert_eq!(preview.walk_track_count, 1);
    assert_eq!(preview.front_yaw, CUSTOM_GEOMETRY_PREVIEW_FRONT_YAW);

    let initial = skin_preview_scene_view(&preview, 0.0, 0.0, 1.0, Duration::ZERO)?;
    assert!(
        initial.camera().eye.z < initial.camera().target.z,
        "custom Bedrock geometry should open from its authored front (-Z)",
    );

    let quarter = preview.walk_period / 4;
    let looped = preview.walk_clip_time(preview.walk_period + quarter);
    assert_eq!(looped, quarter);
    Ok(())
}

#[test]
fn custom_geometry_without_limb_roles_stays_static() -> Result<(), String> {
    let image = patterned_skin();
    let texture = skin_texture_asset(&image)?;
    let custom_mesh = CustomGeometryMesh {
        parts: vec![CustomGeometryPartMesh {
            role: CustomGeometryBoneRole::Body,
            pivot: [0.0, 2.0, 0.0],
            double_sided: true,
            vertices: vec![
                SkinVertex {
                    position: [-1.0, 0.0, 0.0],
                    color: [1.0; 4],
                    edge_mask: 0,
                },
                SkinVertex {
                    position: [1.0, 0.0, 0.0],
                    color: [1.0; 4],
                    edge_mask: 0,
                },
                SkinVertex {
                    position: [0.0, 2.0, 0.0],
                    color: [1.0; 4],
                    edge_mask: 0,
                },
            ],
            indices: vec![0, 1, 2],
        }],
    };

    let preview = build_meshes(image, texture, custom_mesh)?;
    assert!(!preview.has_walk_animation());
    assert_eq!(preview.walk_track_count, 0);
    assert_eq!(
        preview.walk_clip_time(Duration::from_secs(5)),
        Duration::ZERO
    );
    Ok(())
}

#[test]
fn camera_moves_keep_the_retained_scene_snapshot() -> Result<(), String> {
    let texture = skin_texture_asset(&patterned_skin())?;
    let preview = build_skin_player_meshes(
        texture,
        false,
        SkinLayerMode::Extruded,
        None,
        None,
        CapePreviewMode::Cape,
    )?;
    let first = skin_preview_scene_view(&preview, 0.0, 0.0, 1.0, Duration::ZERO)?;
    let second = skin_preview_scene_view(&preview, 0.3, 0.1, 1.0, Duration::ZERO)?;

    assert!(Arc::ptr_eq(first.scene(), second.scene()));
    assert_eq!(first.scene().len(), second.scene().len());
    Ok(())
}

fn assert_translation(actual: [f32; 3], expected: [f32; 3]) {
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected translation {expected}, got {actual}",
        );
    }
}

fn assert_point_near(actual: [f32; 3], expected: [f32; 3]) {
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected point coordinate {expected}, got {actual}",
        );
    }
}

fn quad_normal(corners: [[f32; 3]; 4]) -> [f32; 3] {
    let a = [
        corners[1][0] - corners[0][0],
        corners[1][1] - corners[0][1],
        corners[1][2] - corners[0][2],
    ];
    let b = [
        corners[2][0] - corners[0][0],
        corners[2][1] - corners[0][1],
        corners[2][2] - corners[0][2],
    ];
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Validate the coplanar side selection on the same DX11 renderer as the
/// native preview, including the legacy single-painted-side case.
#[cfg(windows)]
fn render_native_preview(
    device: &mut gfx_dx11::Dx11Device,
    view: &SceneView,
    size: u32,
    clear: [f32; 4],
) -> Vec<u8> {
    use gfx_core::*;
    use gpui::{RendererExtension, RendererExtensionContext};
    let extent = Extent2d::new(size, size).unwrap();
    let format = Format::Rgba8Unorm;
    let texture = ResourceDevice::create_texture(
        device,
        &TextureDescriptor {
            label: Some("skin preview QA".into()),
            size: extent,
            mip_level_count: 1,
            format,
            usage: TextureUsage::COLOR_ATTACHMENT | TextureUsage::COPY_SRC,
            memory_location: MemoryLocation::GpuOnly,
            dimension: TextureDimension::D2,
            sample_count: 1,
        },
    )
    .unwrap();
    let target = ResourceDevice::create_texture_view(
        device,
        &TextureViewDescriptor {
            label: None,
            texture,
            base_mip_level: 0,
            mip_level_count: 1,
            format,
        },
    )
    .unwrap();
    let pass = PipelineDevice::create_render_pass(
        device,
        &RenderPassDescriptor {
            label: None,
            color_attachments: vec![ColorAttachmentDescriptor { format }],
            depth_attachment: None,
            sample_count: 1,
            resolve_target: None,
        },
    )
    .unwrap();
    let context = RendererExtensionContext::for_target(BackendKind::Dx11, pass, format, extent);
    let mut renderer = view.create_renderer(device, context.clone()).unwrap();
    let mut steps = Vec::new();
    renderer.render(view, device, context, &mut steps).unwrap();
    assert!(
        renderer.has_native_offscreen_work(),
        "must use the production SceneView sidecar"
    );
    renderer.submit_native_offscreen(device).unwrap();
    PresentationDevice::render_to_textures(
        device,
        &[RenderPassCommands {
            color_attachments: &[target],
            render_pass: pass,
            commands: &steps,
            color_load_op: LoadOp::Clear(ClearColor {
                red: clear[0],
                green: clear[1],
                blue: clear[2],
                alpha: clear[3],
            }),
            depth_attachment: None,
            clear_region: None,
            viewport: None,
            resolve_target: None,
        }],
    )
    .unwrap();
    let pixels = TextureTransferDevice::read_texture(device, texture)
        .unwrap()
        .bytes;
    // Synchronous texture readback has completed the ordered producer and
    // consumer GPU work; retirement is safe only after this point.
    renderer.gpu_work_completed();
    renderer.destroy(device).unwrap();
    PipelineDevice::destroy_render_pass(device, pass).unwrap();
    ResourceDevice::destroy_texture_view(device, target).unwrap();
    ResourceDevice::destroy_texture(device, texture).unwrap();
    pixels
}

#[cfg(windows)]
#[test]
#[ignore = "requires native DX11"]
fn dx11_tail_plane_preserves_distinct_faces_and_visible_single_side() {
    let temp = tempfile::tempdir().unwrap();
    let geometry_path = temp.path().join("geometry.json");
    std::fs::write(&geometry_path, r#"{"geometry.tail":{"texturewidth":64,"textureheight":64,"bones":[{"name":"tail","cubes":[{"origin":[0,0,0],"size":[0,5,12],"uv":[2,19]}]}]}}"#).unwrap();
    let mut device = gfx_dx11::Dx11Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    for both in [true, false] {
        let texture_path = temp.path().join(format!("tail-{both}.png"));
        let mut atlas = ImageBuffer::from_pixel(64, 64, Rgba([0u8, 0, 0, 0]));
        for y in 19..24 {
            for x in 2..14 {
                atlas.put_pixel(x, y, Rgba([0, 0, 255, 255]));
            }
        }
        for y in 31..36 {
            for x in 2..14 {
                atlas.put_pixel(x, y, Rgba([255, 0, 0, 255]));
                if both {
                    atlas.put_pixel(x + 12, y, Rgba([0, 255, 0, 255]));
                }
            }
        }
        atlas.save(&texture_path).unwrap();
        let preview = skin_player_mesh(
            &texture_path,
            false,
            SkinLayerMode::Extruded,
            Some(SkinPreviewGeometrySource {
                path: geometry_path.to_string_lossy().into_owned(),
                identifier: "geometry.tail".into(),
                initial_pose: None,
            }),
            None,
            None,
            CapePreviewMode::Cape,
        )
        .unwrap();
        let view = skin_preview_scene_view(&preview, 0., 0., 1., Duration::ZERO).unwrap();
        let bounds = preview.bounds.unwrap();
        let center = (bounds.min + bounds.max) * 0.5;
        for direction in [1., -1.] {
            let camera = Camera::orthographic(
                center + Vec3::new(direction * 100., 0., 0.),
                center,
                Vec3::Y,
                60.,
                0.1,
                200.,
            );
            let view = view
                .with_camera(camera)
                .with_scene_transform(gpui_3d::Mat4::IDENTITY)
                .unwrap();
            let image = render_native_preview(&mut device, &view, 128, [0., 0., 0., 1.]);
            let mut counts = [0; 3];
            for rgba in image.chunks_exact(4) {
                for c in 0..3 {
                    if rgba[c] > 200 && rgba[(c + 1) % 3] < 10 && rgba[(c + 2) % 3] < 10 {
                        counts[c] += 1;
                    }
                }
            }
            let expected = usize::from(both && direction < 0.);
            assert!(
                counts[expected] > 300,
                "tail side {direction} both={both}: {counts:?}"
            );
            assert_eq!(
                counts[(expected + 1) % 3] + counts[(expected + 2) % 3],
                0,
                "incorrectly painted tail side"
            );
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "requires native DX11"]
fn dx11_translucent_wing_is_not_promoted_to_opaque() {
    let temp = tempfile::tempdir().unwrap();
    let texture_path = temp.path().join("wing.png");
    let geometry_path = temp.path().join("geometry.json");
    std::fs::write(&geometry_path,r#"{"geometry.wing":{"texturewidth":64,"textureheight":64,"bones":[{"name":"wing","cubes":[{"origin":[0,0,0],"size":[0,4,8],"uv":[0,0]}]}]}}"#).unwrap();
    let mut atlas = ImageBuffer::from_pixel(64, 64, Rgba([0u8, 0, 0, 0]));
    for y in 8..12 {
        for x in 0..8 {
            let color = if x < 4 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 255, 0, 128])
            };
            atlas.put_pixel(x, y, color);
        }
    }
    atlas.save(&texture_path).unwrap();
    let preview = skin_player_mesh(
        &texture_path,
        false,
        SkinLayerMode::Extruded,
        Some(SkinPreviewGeometrySource {
            path: geometry_path.to_string_lossy().into_owned(),
            identifier: "geometry.wing".into(),
            initial_pose: None,
        }),
        None,
        None,
        CapePreviewMode::Cape,
    )
    .unwrap();
    let view = skin_preview_scene_view(&preview, 0., 0., 1., Duration::ZERO).unwrap();
    let bounds = preview.bounds.unwrap();
    let center = (bounds.min + bounds.max) * 0.5;
    let mut device = gfx_dx11::Dx11Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    for direction in [1., -1.] {
        let camera = Camera::orthographic(
            center + Vec3::new(direction * 100., 0., 0.),
            center,
            Vec3::Y,
            60.,
            0.1,
            200.,
        );
        let view = view
            .with_camera(camera)
            .with_scene_transform(gpui_3d::Mat4::IDENTITY)
            .unwrap();
        let pixels = render_native_preview(&mut device, &view, 128, [0., 0., 0., 1.]);
        let red = pixels
            .chunks_exact(4)
            .filter(|p| p[0] > 240 && p[1] < 10 && p[2] < 10)
            .count();
        let blended = pixels
            .chunks_exact(4)
            .filter(|p| p[0] < 10 && (96..=160).contains(&p[1]) && p[2] < 10)
            .count();
        let opaque_green = pixels
            .chunks_exact(4)
            .filter(|p| p[0] < 10 && p[1] > 240 && p[2] < 10)
            .count();
        assert!(
            red > 300 && blended > 300,
            "wing direction={direction}: opaque red={red}, blended green={blended}"
        );
        assert_eq!(opaque_green, 0);
    }
}

/// Local pack audit; no game/client/account is needed. Keep third-party packs out of git.
#[cfg(windows)]
#[test]
#[ignore = "requires a local BMCBL_SKIN_QA_PACK and native DX11"]
fn real_pack_geometry_and_dx11_preview() {
    use crate::core::minecraft::skin_packs::parse_geometry;
    use gpui_3d::{OffscreenRenderer, RenderOptions};
    let path =
        std::path::PathBuf::from(std::env::var_os("BMCBL_SKIN_QA_PACK").expect("pack directory"));
    let skins = parse_geometry(&std::fs::read_to_string(path.join("skins.json")).unwrap()).unwrap();
    let geometry_path = path.join("geometry.json");
    let selections =
        std::env::var("BMCBL_SKIN_QA_NAMES").expect("comma-separated localization names");
    let wanted: std::collections::BTreeSet<_> = selections.split(',').collect();
    let mut drawn = std::collections::BTreeSet::new();
    let mut device = gfx_dx11::Dx11Device::new(&gfx_core::DeviceDescriptor::default()).unwrap();
    let mut renderer = OffscreenRenderer::new(&mut device, 320, 320).unwrap();
    let mut counts = [0usize; 4]; // authored, built-in, missing input, empty geometry
    for skin in skins["skins"].as_array().unwrap() {
        let id = skin["geometry"].as_str().unwrap_or_default();
        let name = skin["localization_name"].as_str().unwrap_or_default();
        let Some(file) = skin["texture"].as_str() else {
            counts[2] += 1;
            continue;
        };
        let file = std::path::Path::new(file);
        assert!(
            file.components()
                .all(|p| matches!(p, std::path::Component::Normal(_)))
        );
        let texture_path = path.join(file);
        if !texture_path.is_file() {
            counts[2] += 1;
            continue;
        }
        let image = open_skin_texture(&texture_path).unwrap_or_else(|e| panic!("{name}: {e}"));
        if id == "geometry.humanoid.custom" || id == "geometry.humanoid.customSlim" {
            counts[1] += 1;
            continue;
        }
        let mesh = build_mesh(&image, &geometry_path, id, None)
            .unwrap_or_else(|e| panic!("{name} ({id}): {e}"));
        let Some(mesh) = mesh else {
            counts[3] += 1;
            eprintln!("empty: {name} ({id})");
            continue;
        };
        assert!(
            mesh.parts.iter().all(|part| part.indices.len() % 3 == 0
                && part
                    .indices
                    .iter()
                    .all(|&i| (i as usize) < part.vertices.len())
                && part
                    .vertices
                    .iter()
                    .all(|v| v.position.iter().all(|x| x.is_finite()))),
            "{name}"
        );
        counts[0] += 1;
        if !wanted.contains(name) {
            continue;
        }
        // Go through the real profile-independent preview entry, including its file decoder.
        let preview = skin_player_mesh(
            &texture_path,
            false,
            SkinLayerMode::Extruded,
            Some(SkinPreviewGeometrySource {
                path: geometry_path.to_string_lossy().into_owned(),
                identifier: id.into(),
                initial_pose: skin
                    .pointer("/animations/humanoid_base_pose")
                    .and_then(|v| v.as_str())
                    .and_then(|id| {
                        crate::core::minecraft::skin_packs::pose::rotations(
                            &path,
                            std::env::var_os("BMCBL_SKIN_QA_INSTANCE")
                                .as_deref()
                                .map(Path::new),
                            id,
                        )
                    }),
            }),
            None,
            None,
            CapePreviewMode::Cape,
        )
        .unwrap();
        assert!(preview.uses_authored_rig());
        let yaw = std::env::var("BMCBL_SKIN_QA_YAW")
            .ok()
            .map(|value| value.parse::<f32>().unwrap().to_radians())
            .unwrap_or(0.);
        let pitch = std::env::var("BMCBL_SKIN_QA_PITCH")
            .ok()
            .map(|value| value.parse::<f32>().unwrap().to_radians())
            .unwrap_or(0.);
        let view = skin_preview_scene_view(&preview, yaw, pitch, 1., Duration::ZERO).unwrap();
        if let Some(dir) = std::env::var_os("BMCBL_SKIN_QA_NATIVE_OUTPUT") {
            let safe_name = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>();
            let rgba = render_native_preview(&mut device, &view, 320, [0.88, 0.89, 0.91, 1.]);
            assert!(
                rgba.chunks_exact(4)
                    .map(|p| [p[0], p[1], p[2]])
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    > 3
            );
            // The production SceneView already emits display-referred
            // color. Unlike the legacy offscreen capture below, write its
            // RGBA8 readback directly without applying sRGB a second time.
            image::save_buffer(
                Path::new(&dir).join(format!("{safe_name}.png")),
                &rgba,
                320,
                320,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
        // Render directly in scene units, equivalent to the SceneView's uniform presentation scale.
        let camera =
            skin_preview_orbit_camera(preview.bounds.unwrap(), preview.front_yaw + yaw, pitch, 1.)
                .unwrap();
        let image = renderer
            .render_to_image(
                &mut device,
                view.scene(),
                &std::collections::HashMap::new(),
                camera,
                &RenderOptions {
                    clear_color: [0.88, 0.89, 0.91, 1.],
                    post_process: false,
                    ..RenderOptions::default()
                },
            )
            .unwrap();
        let colors = image
            .rgba()
            .chunks_exact(4)
            .map(|p| [p[0], p[1], p[2]])
            .collect::<std::collections::HashSet<_>>();
        assert!(colors.len() > 3, "empty or flat screenshot: {name}");
        if let Some(dir) = std::env::var_os("BMCBL_SKIN_QA_OUTPUT") {
            let safe_name = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>();
            // With post-processing off the RGBA8 capture contains linear color. PNG
            // viewers expect display-referred RGB. Never apply the transfer to alpha.
            let mut srgb = image.rgba().to_vec();
            for pixel in srgb.chunks_exact_mut(4) {
                for c in &mut pixel[..3] {
                    let x = f32::from(*c) / 255.;
                    let encoded = if x <= 0.0031308 {
                        12.92 * x
                    } else {
                        1.055 * x.powf(1. / 2.4) - 0.055
                    };
                    *c = (encoded * 255.).round() as u8;
                }
            }
            image::save_buffer(
                Path::new(&dir).join(format!("{safe_name}.png")),
                &srgb,
                image.width(),
                image.height(),
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
        println!("DX11 {name}: {} colors", colors.len());
        drawn.insert(name);
    }
    assert_eq!(drawn, wanted);
    println!(
        "skin entries: authored={}, built-in={}, missing source={}, empty={}",
        counts[0], counts[1], counts[2], counts[3]
    );
    assert!(counts[0] > 0);
    assert_eq!(
        counts[3], 0,
        "an authored model with a texture produced no mesh"
    );
    renderer.destroy(&mut device).unwrap();
}
