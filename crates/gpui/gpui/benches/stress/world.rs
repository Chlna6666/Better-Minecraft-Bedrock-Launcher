//! A deterministic island built with the launcher's native SceneView sidecar.
//! Meshes and materials stay resident while the presentation thread moves the camera.
use anyhow::Result;
use gpui_3d::{
    AlphaMode, Light, Material, Mesh, Node, OrbitCamera, Projection, Scene, SceneView, Transform,
    Vec2, Vec3,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub struct World {
    still: Arc<SceneView>,
    moving: Arc<SceneView>,
    samples: Arc<AtomicUsize>,
}

impl World {
    pub fn new(load: usize) -> Result<Self> {
        let mut scene = Scene::new();
        scene.insert(
            None,
            Node::new().with_light(Light::Ambient {
                color: [0.83, 0.92, 1.],
                intensity: 0.57,
            }),
        )?;
        scene.insert(
            None,
            Node::new().with_light(Light::Directional {
                direction: Vec3::new(-0.42, -1., -0.28),
                color: [1., 0.95, 0.81],
                intensity: 2.5,
            }),
        )?;
        let cube = Arc::new(Mesh::cube());
        let palette = [
            [0.09, 0.26, 0.32, 1.],
            [0.85, 0.61, 0.32, 1.],
            [0.23, 0.58, 0.21, 1.],
            [0.09, 0.39, 0.20, 1.],
            [0.28, 0.36, 0.40, 1.],
            [0.84, 0.91, 0.93, 1.],
            [0.25, 0.11, 0.05, 1.],
            [0.02, 0.21, 0.14, 1.],
            [0.08, 0.48, 0.30, 1.],
            [0.02, 0.48, 0.78, 0.65],
        ]
        .map(|color| {
            let mut material = Material::new();
            material.base_color = color;
            material.roughness = 0.85;
            if color[3] < 1. {
                material.alpha_mode = AlphaMode::Blend;
                material.roughness = 0.2;
            }
            Arc::new(material)
        });
        let mut block = |pos: Vec3, scale: Vec3, color: usize| -> Result<()> {
            let node = Node::new()
                .with_mesh(cube.clone())
                .with_materials([palette[color].clone()])
                .with_transform(Transform {
                    translation: pos,
                    scale,
                    ..Transform::IDENTITY
                });
            scene.insert(None, node)?;
            Ok(())
        };
        let radius = match load {
            1 => 16,
            2 => 23,
            _ => 32,
        };
        let r = radius as f32;
        for i in -radius..radius {
            for j in -radius..radius {
                let x = i as f32 + 0.5;
                let z = j as f32 + 0.5;
                let (u, v) = (x / r, z / r);
                let noise = (u * 8. + v * 2.).cos() * 0.09 + (v * 9. - u * 3.).sin() * 0.07;
                let h = ((0.76 - (u * u + v * v).sqrt() + noise) * r * 0.65).round() as i32;
                let top = h.max(-2) as f32;
                let color = match h {
                    ..=-1 => 0,
                    0..=1 => 1,
                    2..=3 => 2,
                    4..=5 => 3,
                    6..=7 => 4,
                    _ => 5,
                };
                block(
                    Vec3::new(x, (top - 3.) * 0.5, z),
                    Vec3::new(1., top + 3., 1.),
                    color,
                )?;
                if (2..=5).contains(&h) && (i * 13 + j * 7 + i * j) % 19 == 0 {
                    block(Vec3::new(x, top + 0.65, z), Vec3::new(0.36, 1.3, 0.36), 6)?;
                    block(Vec3::new(x, top + 1.6, z), Vec3::new(1.55, 1.1, 1.55), 7)?;
                    block(Vec3::new(x, top + 2.55, z), Vec3::new(0.86, 0.9, 0.86), 8)?;
                }
            }
        }
        block(
            Vec3::new(0., -1., 0.),
            Vec3::new(2. * r + 0.02, 2.3, 2. * r + 0.02),
            9,
        )?;
        let orbit = OrbitCamera::new(
            Vec3::new(0., -0.19 * r, 0.),
            0.61,
            0.59,
            3.50 * r,
            Projection::Perspective {
                fov_y_radians: 0.83,
                near: 0.1,
                far: 10. * r,
            },
        )?;
        let still = Arc::new(SceneView::new(Arc::new(scene), orbit.camera()));
        let samples = Arc::new(AtomicUsize::new(0));
        let tick = samples.clone();
        let moving = Arc::new(still.with_camera_sampler(move |_| {
            let n = tick.fetch_add(1, Ordering::Relaxed) as f32;
            orbit
                .orbit(Vec2::new(n * 0.004, 0.09 * (n * 0.012).sin()))
                .expect("finite orbit offset")
                .camera()
        }));
        Ok(Self {
            still,
            moving,
            samples,
        })
    }

    pub fn samples(&self) -> usize {
        self.samples.load(Ordering::Relaxed)
    }
    pub fn instances(&self) -> usize {
        self.still.scene().len() - 2
    }

    pub fn element(&self, running: bool) -> impl gpui::IntoElement + use<> {
        gpui_3d::scene_view::element(if running {
            self.moving.clone()
        } else {
            self.still.clone()
        })
    }
}
