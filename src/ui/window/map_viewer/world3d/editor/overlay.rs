//! Small interactive outlines kept separate from the streamed world scene.

use super::*;

impl World3dEditorView {
    pub(super) fn update_target_scene(&mut self) {
        let camera=self.navigation.presented_camera();
        self.selection_outline_width=self.selection.map_or(0., |selection| selection_edge_width(&camera,selection,self.stage_size.1));
        let mut scene = outline_scene(
            self.selection
                .filter(|selection| selection.dimension == self.dimension),
            self.target.as_ref(),
            self.target_outline_mesh.as_ref(),
            &self.target_outline_material,
            self.render_origin,
            self.selection_outline_width,
        );
        self.other_outline_widths.clear();
        for &region in &self.extra_selections {
            let width=selection_edge_width(&camera,region,self.stage_size.1);
            self.other_outline_widths.push(width);
            if region.dimension==self.dimension && let Some(mesh)=selection_outline_mesh(region,width){
                insert_outline(&mut scene,Arc::new(mesh),&self.other_outline_material,region.min,self.render_origin);
            }
        }
        if let Some(stroke) = self.brush_stroke.as_ref() {
            use std::sync::OnceLock;
            static MESH: OnceLock<Arc<Mesh>> = OnceLock::new();
            static MATERIAL: OnceLock<Arc<Material>> = OnceLock::new();
            let mesh = MESH.get_or_init(|| Arc::new(Mesh::cube()));
            let material = MATERIAL.get_or_init(|| {
                let mut material = Material::new();
                material.shading_model = ShadingModel::Unlit;
                material.alpha_mode = AlphaMode::Blend;
                material.base_color = [0.08, 0.85, 0.28, 0.30];
                Arc::new(material)
            });
            for p in &stroke.points {
                let p: [f32; 3] = std::array::from_fn(|axis| {
                    (f64::from(p[axis]) - f64::from(self.render_origin[axis]) + 0.5) as f32
                });
                let _ = scene.insert(
                    None,
                    Node::new()
                        .with_mesh(mesh.clone())
                        .with_materials([material.clone()])
                        .with_transform(Transform {
                            translation: Vec3::new(p[0], p[1], p[2]),
                            ..Transform::IDENTITY
                        }),
                );
            }
        }
        if let Some(gizmo) = self.gizmo() {
            gizmo::insert_gizmo(&mut scene, gizmo, self.render_origin);
        }
        if scene.is_empty() {
            self.target_scene_view = None;
            return;
        }
        let scene = Arc::new(scene);
        let camera = self.camera.gpu_camera(self.render_origin);
        let view = match self.target_scene_view.as_ref() {
            Some(view) => view.with_scene(scene).with_camera(camera),
            None => SceneView::new(scene, camera),
        };
        // Rebase can occur between two GPU jobs. Bind this scene's immutable
        // origin to its sampler, exactly as for the terrain.
        let navigation = self.navigation.clone();
        let origin = self.render_origin;
        let view = view.with_camera_sampler(move |now| navigation.sample_camera(now, origin));
        self.target_scene_view = Some(Arc::new(view.with_voxel_shader()));
    }
}

fn outline_scene(
    selection: Option<World3dSelection>,
    target: Option<&World3dTargetBlock>,
    target_mesh: Option<&Arc<Mesh>>,
    material: &Arc<Material>,
    origin: [i32; 3],
    selection_width:f32,
) -> Scene {
    let mut scene = Scene::new();
    if let Some(selection) = selection
        && let Some(mesh) = selection_outline_mesh(selection,selection_width)
    {
        insert_outline(&mut scene, Arc::new(mesh), material, selection.min, origin);
    }
    if let Some(target) = target
        && !selection.is_some_and(|selection| {
            selection.dimension == target.dimension && selection.contains(target.position)
        })
        && let Some(mesh) = target_mesh
    {
        insert_outline(&mut scene, mesh.clone(), material, target.position, origin);
    }
    scene
}

fn insert_outline(
    scene: &mut Scene,
    mesh: Arc<Mesh>,
    material: &Arc<Material>,
    position: [i32; 3],
    origin: [i32; 3],
) {
    let _ = scene.insert(
        None,
        Node::new()
            .with_mesh(mesh)
            .with_materials([material.clone()])
            .with_transform(Transform {
                translation: Vec3::new(
                    position[0].saturating_sub(origin[0]) as f32,
                    position[1].saturating_sub(origin[1]) as f32,
                    position[2].saturating_sub(origin[2]) as f32,
                ),
                ..Transform::IDENTITY
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::{
        AlphaMode, Arc, ChunkPos, Dimension, World3dSelection, World3dTargetBlock,
        block_outline_mesh, outline_scene, selection_material,
    };

    #[test]
    fn selection_outlines_survive_without_a_hovered_block() {
        let selection =
            World3dSelection::from_corners(Dimension::Overworld, [0, 64, 0], [5, 70, 5]);
        let material = selection_material(AlphaMode::Blend);
        assert_eq!(
            outline_scene(Some(selection), None, None, &material, [0; 3],0.1).len(),
            1
        );
        assert!(outline_scene(None, None, None, &material, [0; 3],0.1).is_empty());
    }

    #[test]
    fn target_and_selection_share_a_bounded_overlay() {
        let selection =
            World3dSelection::from_corners(Dimension::Overworld, [0, 64, 0], [5, 70, 5]);
        let target = World3dTargetBlock {
            dimension: Dimension::Overworld,
            position: [6, 64, 6],
            normal: [0, 1, 0],
            block_name: "minecraft:stone".into(),
            chunk: ChunkPos {
                x: 0,
                z: 0,
                dimension: Dimension::Overworld,
            },
            loaded: true,
            fluid: false,
        };
        let mesh = Arc::new(block_outline_mesh().unwrap());
        let material = selection_material(AlphaMode::Blend);
        assert_eq!(
            outline_scene(
                Some(selection),
                Some(&target),
                Some(&mesh),
                &material,
                [0; 3],0.1
            )
            .len(),
            2
        );
        assert_eq!(
            outline_scene(None, Some(&target), Some(&mesh), &material, [0; 3],0.1).len(),
            1
        );
    }
}
