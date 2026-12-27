//! Native depth and alpha-composition readback for both map render paths.
use super::*;

/// Draws the same spatial layers through the CPU and GPU-culling paths. The
/// authored near blue part precedes the far red part in the same scene node.
pub(super) fn verify_alpha_depth<D: Device + TextureTransferDevice>(mut device: D) {
    let (target, depth, context) = color_depth_target(&mut device);
    let pass = context.render_pass();
    let view = alpha_depth_view(true);
    let mut resources =
        crate::scene_view::resources::RendererResources::new(&mut device, &context).unwrap();
    let mut scene =
        crate::scene_view::scene::SceneResources::new(&mut device, D::BACKEND_KIND).unwrap();
    for view in [view.clone(), view.with_voxel_shader()] {
        scene
            .prepare(&mut device, &mut resources, &view, &context)
            .unwrap();
        let mut commands = Vec::new();
        scene
            .append_steps(&resources, view.voxel_shader, &mut commands)
            .unwrap();
        PresentationDevice::render_to_textures(
            &mut device,
            &[RenderPassCommands {
                color_attachments: &[target.view],
                render_pass: pass,
                commands: &commands,
                color_load_op: LoadOp::Clear(ClearColor::default()),
                depth_attachment: Some(DepthAttachment {
                    target: depth.view,
                    depth_load_op: LoadOp::Clear(1.),
                    stencil_load_op: None,
                }),
                clear_region: None,
                viewport: None,
                resolve_target: None,
            }],
        )
        .unwrap();
        let color = TextureTransferDevice::read_texture(&mut device, target.texture).unwrap();
        let depth = TextureTransferDevice::read_texture(&mut device, depth.texture).unwrap();
        let offset = |x: usize, y: usize| (y * 64 + x) * 4;
        let rgba = |x, y| &color.bytes[offset(x, y)..offset(x, y) + 4];
        let z = |x, y| {
            f32::from_le_bytes(
                depth.bytes[offset(x, y)..offset(x, y) + 4]
                    .try_into()
                    .unwrap(),
            )
        };
        let visible_blend = rgba(23, 27);
        assert!(
            (63..=65).contains(&visible_blend[0]) && (127..=129).contains(&visible_blend[2]),
            "cutout hole must expose red behind blue: {visible_blend:?}"
        );
        assert_eq!(
            &rgba(40, 27)[..3],
            &[255, 255, 0],
            "solid cutout texel covers both layers"
        );
        assert_eq!(
            &rgba(23, 48)[..3],
            &[0, 255, 0],
            "the opaque wall occludes both blend layers"
        );
        assert!(
            (z(23, 27) - z(11, 27)).abs() < 1e-6,
            "blended layers leave backdrop depth intact"
        );
        assert!(z(40, 27) < z(23, 27), "solid cutout texel writes depth");
    }
    scene.destroy(&mut device).unwrap();
    resources.destroy(&mut device).unwrap();
}

fn color_depth_target<D: Device>(device: &mut D) -> (Target, Target, RendererExtensionContext) {
    let size = Extent2d::new(64, 64).unwrap();
    let target = Target::create(device, size, Format::Rgba8Unorm, false, 1).unwrap();
    let depth = Target::create(device, size, Format::Depth32Float, true, 1).unwrap();
    let pass = test_render_pass(device);
    let context =
        RendererExtensionContext::for_target(D::BACKEND_KIND, pass, Format::Rgba8Unorm, size);
    (target, depth, context)
}

pub(super) fn verify_layered_effects<D: Device + TextureTransferDevice>(mut device: D) {
    let (target, depth, context) = color_depth_target(&mut device);
    let settings = ScreenEffects {
        transparency: crate::ScreenTransparency::AlphaBlend,
        resolution_scale: 1.,
        reflections: false,
        clouds: false,
        volumetric_fog: false,
        background_color: Some([0., 1., 0.]),
        ..ScreenEffects::default()
    };
    let mut renderer = EffectsRenderer::new(&mut device, context.clone(), settings).unwrap();
    for has_backdrop in [true, false] {
        let view = alpha_depth_view(has_backdrop)
            .with_voxel_shader()
            .with_voxel_shading(VoxelShading {
                illumination: VoxelIllumination::Unlit,
                sun_intensity: 0.,
                ..VoxelShading::default()
            })
            .unwrap()
            .with_screen_effects(Some(settings))
            .unwrap();
        let colors = draw(&mut device, &mut renderer, &context, &view, &target, &depth);
        assert!(renderer.hdr.deferred());
        assert!(renderer.scenes[&view.id].targets.surface_depth.is_none());
        let blend = &colors[(27 * 64 + 23) * 4..][..4];
        let wall = &colors[(48 * 64 + 23) * 4..][..4];
        assert!(
            blend[0] > 100 && blend[2].saturating_sub(blend[0]) > 20,
            "both water and glass must composite in camera order: {blend:?}"
        );
        if has_backdrop {
            assert!(
                blend[1] < 5,
                "the backdrop occludes the green sky: {blend:?}"
            );
        } else {
            assert!(
                blend[1] > 100,
                "both blend layers transmit green sky: {blend:?}"
            );
            // The green wall's left edge crosses this pixel. Every MSAA
            // sample is either wall or the identically colored sky.
            let edge = &colors[(55 * 64 + 15) * 4..][..4];
            assert!(
                edge[0] < 5 && edge[1].abs_diff(wall[1]) <= 1 && edge[2] < 5,
                "wall coverage must not double-count or darken the sky: {edge:?}"
            );
            let z = TextureTransferDevice::read_texture(&mut device, depth.texture).unwrap();
            let offset = (27 * 64 + 23) * 4;
            assert_eq!(
                f32::from_le_bytes(z.bytes[offset..offset + 4].try_into().unwrap()),
                1.
            );
        }
        assert!(
            wall[1] > 200 && wall[0] < 5 && wall[2] < 5,
            "opaque wall hides both effects layers: {wall:?}"
        );
    }
}

fn alpha_depth_view(has_backdrop: bool) -> SceneView {
    use crate::{MeshPart, SurfaceKind, Vec2, Vertex};
    let cutout = Arc::new(
        crate::TextureAsset::linear_rgba8(2, 1, vec![255, 255, 255, 0, 255, 255, 255, 255])
            .unwrap()
            .with_point_sampling(),
    );
    let mut quads = Vec::new();
    let mut parts = Vec::new();
    let mut materials = Vec::new();
    for (z, x, y, mode, surface, color) in [
        (
            2.,
            [-1., 1.],
            [-1.6, 1.6],
            AlphaMode::Blend,
            SurfaceKind::Glass,
            [0., 0., 1., 0.5],
        ),
        (
            1.,
            [-1., 1.],
            [-1.6, 1.6],
            AlphaMode::Blend,
            SurfaceKind::Water,
            [1., 0., 0., 0.5],
        ),
        (
            3.,
            [-1.6, 1.6],
            [-1.6, 1.6],
            AlphaMode::Mask,
            SurfaceKind::Standard,
            [1., 1., 0., 1.],
        ),
        (
            2.5,
            [-1., 0.],
            [-1.6, -0.5],
            AlphaMode::Opaque,
            SurfaceKind::Standard,
            [0., 1., 0., 0.],
        ),
        (
            0.,
            [-3., 3.],
            [-3., 3.],
            AlphaMode::Opaque,
            SurfaceKind::Standard,
            [0., 0., 0., 1.],
        ),
    ] {
        if !has_backdrop && z == 0. {
            continue;
        }
        let mut material = Material::new();
        material.base_color = color;
        material.alpha_mode = mode;
        material.surface = surface;
        material.double_sided = true;
        material.shading_model = crate::ShadingModel::Unlit;
        if mode == AlphaMode::Mask {
            material.albedo_texture = Some(cutout.id());
        }
        quads.push([(0, 0), (1, 0), (1, 1), (0, 1)].map(|(u, v)| Vertex {
            position: Vec3::new(x[u], y[v], z),
            normal: Vec3::Z,
            uv: Vec2::new(u as f32, v as f32),
            color: [1.; 4],
        }));
        parts.push(MeshPart::new(
            6 * parts.len() as u32,
            6,
            materials.len() as u32,
        ));
        materials.push(Arc::new(material));
    }
    let mut scene = Scene::new();
    scene
        .insert(
            None,
            Node::new()
                .with_mesh(Arc::new(
                    Mesh::from_voxel_quads_without_raycast(quads, parts).unwrap(),
                ))
                .with_materials(materials),
        )
        .unwrap();
    SceneView::new(
        Arc::new(scene),
        Camera::perspective(Vec3::new(0., 0., 6.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.),
    )
    .with_textures([cutout])
    .unwrap()
}
