//! World-space selection and placement handles. The native overlay and terrain
//! share the renderer's camera sample; no screen-space gizmo follows a stale UI camera.
use super::*;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SelectionTransform {
    #[default]
    Resize,
    ResizeMin,
    Translate,
}

#[derive(Clone, Copy)]
enum DragTarget {
    Import(ChunkPos, i32),
    Selection(World3dSelection, SelectionTransform),
}

#[derive(Clone, Copy)]
pub(super) struct AxisDrag {
    axis: usize,
    anchor: [f64; 3],
    initial_parameter: f64,
    camera: World3dCamera,
    stage: (f32, f32, f32, f32),
    target: DragTarget,
    last_offset: i32,
    start_pointer: Point<Pixels>,
    moved: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Gizmo {
    target: DragTarget,
    anchor: [f64; 3],
    length: f32,
    direction: f64,
    include_y: bool,
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

fn difference(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

/// Solve the closest point on the world axis to the pointer ray. This respects
/// perspective foreshortening and preserves the original grab offset.
fn axis_parameter(origin: [f64; 3], ray: [f64; 3], anchor: [f64; 3], axis: usize) -> Option<f64> {
    let relative = difference(origin, anchor);
    let direction = ray[axis];
    let denominator = 1.0 - direction * direction;
    if denominator <= 0.0001 {
        return None;
    }
    let parameter = (relative[axis] - direction * dot(relative, ray)) / denominator;
    let distance_along_ray = direction * parameter - dot(relative, ray);
    (parameter.is_finite() && distance_along_ray >= 0.0).then_some(parameter)
}

fn pointer_ray(
    camera: World3dCamera,
    pointer: Point<Pixels>,
    stage: (f32, f32, f32, f32),
) -> ([f64; 3], [f64; 3]) {
    let (left, top, width, height) = stage;
    let x = (pointer.x / px(1.0) - left) / width;
    let y = (pointer.y / px(1.0) - top) / height;
    camera.ray(x * 2.0 - 1.0, 1.0 - y * 2.0, width / height)
}

fn project(camera: &World3dCamera, position: [f64; 3], size: (f32, f32)) -> Option<[f32; 2]> {
    let relative = difference(position, camera.position);
    let depth = dot(relative, camera.forward());
    if depth <= f64::from(super::super::types::WORLD3D_NEAR_PLANE) {
        return None;
    }
    let half_height = match camera.projection {
        World3dProjectionKind::Perspective => depth * f64::from(camera.fov_y_radians * 0.5).tan(),
        World3dProjectionKind::Orthographic => f64::from(camera.ortho_height) * 0.5,
    };
    let scale = f64::from(size.1) / (2.0 * half_height);
    Some([
        size.0 * 0.5 + (dot(relative, camera.right()) * scale) as f32,
        size.1 * 0.5 - (dot(relative, camera.up()) * scale) as f32,
    ])
}

#[cfg(test)]
fn hit_axis(gizmo:Gizmo,camera:&World3dCamera,size:(f32,f32),pointer:[f32;2])->Option<usize>{
    hit_axis_scaled(gizmo,camera,size,pointer,1.)
}
fn hit_axis_scaled(
    gizmo: Gizmo,
    camera: &World3dCamera,
    size: (f32, f32),
    pointer: [f32; 2],
    scale: f32,
) -> Option<usize> {
    let start = project(camera, gizmo.anchor, size)?;
    (0..3)
        .filter(|&axis| axis != 1 || gizmo.include_y)
        .filter_map(|axis| {
            let mut tip = gizmo.anchor;
            tip[axis] += f64::from(gizmo.length) * gizmo.direction;
            let end = project(camera, tip, size)?;
            let direction = [end[0] - start[0], end[1] - start[1]];
            let length2 = direction[0] * direction[0] + direction[1] * direction[1];
            let length=length2.sqrt();
            // No ambiguous shared pivot or truly collapsed handle. Short
            // handles remain usable with a screen-space, DPI-aware tip radius.
            if length < 6.0{return None;}
            let delta=[pointer[0]-start[0],pointer[1]-start[1]];
            if delta[0].hypot(delta[1])<4.5{return None;}
            let radius_min=(10.0/scale.max(0.5)).clamp(8.,15.);
            let raw=(delta[0]*direction[0]+delta[1]*direction[1])/length2;
            if raw<(4.0/length).min(0.50) || raw>1.+radius_min/length{return None;}
            let t=raw.clamp(0.,1.);
            let dx=delta[0]-direction[0]*t;
            let dy=delta[1]-direction[1]*t;
            let distance2=dx*dx+dy*dy;
            let radius=(length*if t>0.75{0.14}else{0.035}).max(radius_min).min(26.);
            // Prefer the nearest actual shaft, and prefer controllable length
            // if two projected axes nearly overlap.
            (distance2<=radius*radius).then_some((axis,distance2 + (10./length).min(2.)))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(axis, _)| axis)
}

pub(super) fn transform_selection(
    mut selection: World3dSelection,
    mode: SelectionTransform,
    axis: usize,
    offset: i32,
) -> World3dSelection {
    let (min, max) = if axis == 1 {
        ChunkPos {
            x: 0,
            z: 0,
            dimension: selection.dimension,
        }
        .y_range(::bedrock_world::ChunkVersion::New)
    } else {
        (i32::MIN, i32::MAX)
    };
    match mode {
        SelectionTransform::Resize => {
            selection.max[axis] = selection.max[axis]
                .saturating_add(offset)
                .clamp(selection.min[axis].min(max), max);
        }
        SelectionTransform::ResizeMin => {
            selection.min[axis] = selection.min[axis]
                .saturating_add(offset)
                .clamp(min, selection.max[axis].max(min));
        }
        SelectionTransform::Translate => {
            // Clamp the offset once, so the box size NEVER changes.
            let low = i64::from(min) - i64::from(selection.min[axis]);
            let high = i64::from(max) - i64::from(selection.max[axis]);
            if low <= high {
                let offset = i64::from(offset).clamp(low, high);
                selection.min[axis] = (i64::from(selection.min[axis]) + offset) as i32;
                selection.max[axis] = (i64::from(selection.max[axis]) + offset) as i32;
            }
        }
    }
    selection
}

impl World3dEditorView {
    pub(super) fn gizmo(&self) -> Option<Gizmo> {
        match self.tool {
            World3dTool::Import => {
                let preview = self.import_preview.as_ref()?;
                let anchor = preview.target_anchor;
                if anchor.dimension != self.dimension || preview.is_writing {
                    return None;
                }
                Some(Gizmo {
                    target: DragTarget::Import(anchor, preview.origin_y),
                    anchor: [
                        f64::from(anchor.x) * 16.0,
                        f64::from(preview.origin_y),
                        f64::from(anchor.z) * 16.0,
                    ],
                    length: 6.,
                    direction: 1.,
                    include_y: preview.is_structure,
                })
            }
            World3dTool::Select | World3dTool::Fill | World3dTool::Ellipsoid | World3dTool::Replace | World3dTool::Clear => {
                let selection = self.selection.filter(|s| s.dimension == self.dimension)?;
                let mode = self.selection_transform;
                let anchor = match mode {
                    SelectionTransform::Resize => selection.max.map(|v| f64::from(v) + 1.),
                    SelectionTransform::ResizeMin => selection.min.map(f64::from),
                    SelectionTransform::Translate => std::array::from_fn(|i| {
                        (f64::from(selection.min[i]) + f64::from(selection.max[i]) + 1.) * 0.5
                    }),
                };
                let span = selection.size().into_iter().max().unwrap_or(1) as f32;
                Some(Gizmo {
                    target: DragTarget::Selection(selection, mode),
                    anchor,
                    // Size from the authored selection, not a stale screen
                    // projection. At the framing distance the handles occupy
                    // a compact fraction of the viewport.
                    length: (span * 0.18).clamp(0.75, 256.),
                    direction: if mode == SelectionTransform::ResizeMin {
                        -1.
                    } else {
                        1.
                    },
                    include_y: true,
                })
            }
            _ => None,
        }
    }

    pub(super) fn start_axis_drag(&mut self, position: Point<Pixels>, window: &Window) -> bool {
        let Some(gizmo) = self.gizmo() else {
            return false;
        };
        let stage = self.stage_rect(window);
        let (left, top, width, height) = stage;
        let pointer = [position.x / px(1.0) - left, position.y / px(1.0) - top];
        if pointer[0] < 0.0 || pointer[1] < 0.0 || pointer[0] > width || pointer[1] > height {
            return false;
        }
        let camera = self.navigation.presented_camera();
        let Some(axis) = hit_axis_scaled(gizmo, &camera, (width, height), pointer,window.scale_factor()) else {
            return false;
        };
        let (origin, ray) = pointer_ray(camera, position, stage);
        let Some(initial_parameter) = axis_parameter(origin, ray, gizmo.anchor, axis) else {
            return false;
        };
        self.navigation.clear_keys();
        self.look_drag = None;
        // The pointer stays attached to the same camera pose and original world
        // axis until release, even while asynchronous tile jobs are in flight.
        self.camera = camera;
        self.navigation.set_camera(camera);
        self.axis_drag = Some(AxisDrag {
            axis,
            anchor: gizmo.anchor,
            initial_parameter,
            camera,
            stage,
            target: gizmo.target,
            last_offset: 0,
            start_pointer:position,
            moved:false,
        });
        self.status = t!("MapViewer.world3d.gizmo.drag_hint");
        self.status_kind = StatusKind::Info;
        true
    }

    pub(super) fn drag_axis_to(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.axis_drag else {
            return;
        };
        if drag.stage != self.stage_rect(window) {
            // A viewport resize is not an axis gesture.
            self.cancel_axis_drag(cx);
            return;
        }
        if !drag.moved {
            if !pointer_motion_reached(drag.start_pointer,position,window.scale_factor()){return;}
            drag.moved=true;
            self.axis_drag=Some(drag);
        }
        let (origin, ray) = pointer_ray(drag.camera, position, drag.stage);
        let Some(parameter) = axis_parameter(origin, ray, drag.anchor, drag.axis) else {
            return;
        };
        let step = if matches!(drag.target, DragTarget::Import(..)) && drag.axis != 1 {
            16
        } else {
            1
        };
        let offset = (((parameter - drag.initial_parameter) / f64::from(step)).round() as i32)
            .saturating_mul(step);
        if offset == drag.last_offset {
            return;
        }
        drag.last_offset = offset;
        self.axis_drag = Some(drag);
        self.apply_axis_offset(drag, offset, cx);
        cx.notify();
    }

    pub(super) fn rebase_axis_camera(&mut self,camera:World3dCamera,position:Point<Pixels>,window:&Window)->bool{
        let Some(mut drag)=self.axis_drag else{return true};
        if drag.stage!=self.stage_rect(window){return false;}
        let(origin,ray)=pointer_ray(camera,position,drag.stage);
        let Some(parameter)=axis_parameter(origin,ray,drag.anchor,drag.axis) else{return false};
        drag.camera=camera;
        // Preserve the snapped offset exactly at the zoom cursor. Subsequent
        // pointer movement follows the same captured world axis, not another hit.
        drag.initial_parameter=parameter-f64::from(drag.last_offset);
        if !drag.moved{drag.start_pointer=position;}
        self.axis_drag=Some(drag);
        true
    }

    fn apply_axis_offset(&mut self, drag: AxisDrag, offset: i32, cx: &mut Context<Self>) {
        match drag.target {
            DragTarget::Import(mut anchor, mut y) => {
                match drag.axis {
                    0 => anchor.x = anchor.x.saturating_add(offset / 16),
                    1 => y = y.saturating_add(offset),
                    _ => anchor.z = anchor.z.saturating_add(offset / 16),
                }
                self.request_import_action(World3dImportAction::MoveTo(anchor, y), cx);
            }
            DragTarget::Selection(selection, mode) => {
                self.selection = Some(transform_selection(selection, mode, drag.axis, offset));
                self.update_target_scene();
                self.status =
                    format!("{} {:+} 格 · Esc 取消", ["X", "Y", "Z"][drag.axis], offset).into();
            }
        }
    }

    pub(super) fn finish_axis_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.axis_drag.take() {
            if matches!(drag.target, DragTarget::Selection(..)) {
                self.selection_anchor = self.selection.map(|s| {
                    if self.selection_transform == SelectionTransform::ResizeMin { s.max } else { s.min }
                });
                self.publish_selection_to_2d(cx);
            }
            self.update_target_scene();
            self.status = "已结束轴向调整".into();
            self.status_kind = StatusKind::Info;
            cx.notify();
        }
    }

    pub(super) fn cancel_axis_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.axis_drag.take() else {
            return false;
        };
        self.apply_axis_offset(drag, 0, cx);
        self.status = t!("MapViewer.world3d.gizmo.drag_cancelled");
        self.status_kind = StatusKind::Info;
        cx.notify();
        true
    }
}

/// Shaft and taper are real world-axis geometry. The mesh is shared between
/// selections and windows; only the node's anchor/scale changes.
fn arrow_mesh(include_y: bool) -> Mesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for axis in 0..3 {
        if axis == 1 && !include_y {
            continue;
        }
        let color = [
            [1., 0.12, 0.10, 1.],
            [0.08, 0.85, 0.18, 1.],
            [0.10, 0.38, 1., 1.],
        ][axis];
        let base = vertices.len() as u32;
        for (along, radius) in [(0., 0.035), (0.76, 0.035), (0.76, 0.10)] {
            for side in 0..8 {
                let angle = side as f32 * std::f32::consts::TAU / 8.0;
                let mut position = [0.; 3];
                position[axis] = along;
                position[(axis + 1) % 3] = angle.cos() * radius;
                position[(axis + 2) % 3] = angle.sin() * radius;
                vertices.push(gpui_3d::Vertex {
                    position: Vec3::new(position[0], position[1], position[2]),
                    normal: Vec3::Y,
                    uv: gpui_3d::Vec2::ZERO,
                    color,
                });
            }
        }
        let mut tip = [0.; 3];
        tip[axis] = 1.;
        vertices.push(gpui_3d::Vertex {
            position: Vec3::new(tip[0], tip[1], tip[2]),
            normal: Vec3::Y,
            uv: gpui_3d::Vec2::ZERO,
            color,
        });
        for side in 0..8 {
            let next = (side + 1) % 8;
            for ring in 0..2 {
                let a = base + ring * 8 + side;
                let b = base + ring * 8 + next;
                indices.extend([a, b, b + 8, a, b + 8, a + 8]);
            }
            indices.extend([base + 16 + side, base + 16 + next, base + 24]);
        }
    }
    Mesh::new(vertices, indices).expect("valid world-axis arrow mesh")
}

pub(super) fn insert_gizmo(scene: &mut Scene, gizmo: Gizmo, origin: [i32; 3]) {
    static FULL: OnceLock<Arc<Mesh>> = OnceLock::new();
    static HORIZONTAL: OnceLock<Arc<Mesh>> = OnceLock::new();
    static MATERIAL: OnceLock<Arc<Material>> = OnceLock::new();
    let mesh = if gizmo.include_y { &FULL } else { &HORIZONTAL }
        .get_or_init(|| Arc::new(arrow_mesh(gizmo.include_y)));
    let material = MATERIAL.get_or_init(|| {
        let mut material = Material::new();
        material.shading_model = ShadingModel::Unlit;
        material.double_sided = true;
        material.base_color = [1.; 4];
        Arc::new(material)
    });
    let p: [f32; 3] = std::array::from_fn(|i| (gizmo.anchor[i] - f64::from(origin[i])) as f32);
    let length = gizmo.length * gizmo.direction as f32;
    let _ = scene.insert(
        None,
        Node::new()
            .with_mesh(mesh.clone())
            .with_materials([material.clone()])
            .with_transform(Transform {
                translation: Vec3::new(p[0], p[1], p[2]),
                scale: Vec3::new(length, length, length),
                ..Transform::IDENTITY
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection() -> World3dSelection {
        World3dSelection::from_corners(Dimension::Overworld, [-5, 60, -3], [4, 70, 8])
    }

    #[::std::prelude::v1::test]
    fn accurate_world_drag_and_projection_at_many_camera_poses() {
        let anchor = [100025.5, 85., -200045.5];
        for projection in [
            World3dProjectionKind::Perspective,
            World3dProjectionKind::Orthographic,
        ] {
            for size in [(800., 400.), (350., 820.), (1300., 720.)] {
                let camera = World3dCamera {
                    position: [anchor[0] + 9., anchor[1] + 8., anchor[2] + 12.],
                    yaw: 0.6435011,
                    pitch: (8.0_f32 / 15.).atan(),
                    projection,
                    ..World3dCamera::default()
                };
                for axis in 0..3 {
                    for offset in [-3., 0., 3., 8.] {
                        let mut p = anchor;
                        p[axis] += offset;
                        let pixel = project(&camera, p, size).unwrap();
                        let (origin, direction) = camera.ray(
                            pixel[0] / size.0 * 2. - 1.,
                            1. - pixel[1] / size.1 * 2.,
                            size.0 / size.1,
                        );
                        let parameter = axis_parameter(origin, direction, anchor, axis).unwrap();
                        assert!(
                            (parameter - offset).abs() < 0.002,
                            "{axis} {parameter} {offset}"
                        );
                    }
                }
            }
        }
        assert!(axis_parameter([0.; 3], [1., 0., 0.], [0.; 3], 0).is_none());
    }

    #[::std::prelude::v1::test]
    fn projection_matches_renderer_matrix_after_world_origin_rebase() {
        // Test logical coordinates (including fractional DPI): the GPU receives
        // relative world coordinates and the same aspect regardless of scale.
        let base = [1_005_025.5, 85., -2_000_045.5];
        for projection in [
            World3dProjectionKind::Perspective,
            World3dProjectionKind::Orthographic,
        ] {
            let camera = World3dCamera {
                position: [base[0] + 9., base[1] + 8., base[2] + 12.],
                yaw: 0.6435011,
                pitch: (8.0_f32 / 15.).atan(),
                projection,
                ..World3dCamera::default()
            };
            let origin = world_render_origin(camera.position, None);
            for size in [(966., 788.), (520.5, 600.25), (1400., 500.)] {
                let matrix = camera
                    .gpu_camera(origin)
                    .view_projection(size.0 / size.1)
                    .unwrap();
                for delta in [[0., 0., 0.], [2., 0., 0.], [0., 2., 0.], [0., 0., 2.]] {
                    let p: [f64; 3] = std::array::from_fn(|axis| base[axis] + delta[axis]);
                    let cpu = project(&camera, p, size).unwrap();
                    let [x, y, _, w] = matrix.transform4([
                        (p[0] - f64::from(origin[0])) as f32,
                        (p[1] - f64::from(origin[1])) as f32,
                        (p[2] - f64::from(origin[2])) as f32,
                        1.,
                    ]);
                    let gpu = [(x / w + 1.) * size.0 * 0.5, (1. - y / w) * size.1 * 0.5];
                    for i in 0..2 {
                        assert!((cpu[i] - gpu[i]).abs() < 0.5, "{cpu:?} {gpu:?}");
                    }
                }
            }
        }
    }

    #[::std::prelude::v1::test]
    fn resize_and_translation_are_clamped_and_reversible() {
        let original = selection();
        let resized = transform_selection(original, SelectionTransform::Resize, 1, 12);
        assert_eq!(resized.max, [4, 82, 8]);
        assert_eq!(resized.min, original.min);
        assert_eq!(
            transform_selection(original, SelectionTransform::Resize, 1, -100).max,
            [4, 60, 8]
        );
        assert_eq!(
            transform_selection(original, SelectionTransform::Resize, 1, 1000).max,
            [4, 319, 8]
        );
        let low = transform_selection(original, SelectionTransform::ResizeMin, 1, -1000);
        assert_eq!(low.min[1], -64);
        assert_eq!(low.max, original.max);
        assert_eq!(
            transform_selection(original, SelectionTransform::ResizeMin, 1, 1000).min[1],
            original.max[1]
        );
        let translated = transform_selection(original, SelectionTransform::Translate, 1, 1000);
        assert_eq!(translated.max[1], 319);
        assert_eq!(translated.size(), original.size());
        assert_eq!(
            transform_selection(original, SelectionTransform::Resize, 1, 0),
            original
        );
        assert_eq!(
            transform_selection(original, SelectionTransform::Translate, 1, 0),
            original
        );
    }

    #[::std::prelude::v1::test]
    fn projected_handle_hit_matches_geometry() {
        let anchor = [0., 64., 0.];
        let camera = World3dCamera {
            position: [9., 72., 12.],
            yaw: 0.6435011,
            pitch: (8.0_f32 / 15.).atan(),
            ..World3dCamera::default()
        };
        let gizmo = Gizmo {
            target: DragTarget::Selection(selection(), SelectionTransform::Resize),
            anchor,
            length: 5.,
            direction: 1.,
            include_y: true,
        };
        let size = (900., 600.);
        let root = project(&camera, anchor, size).unwrap();
        assert_eq!(hit_axis(gizmo, &camera, size, root), None);
        for axis in 0..3 {
            let mut tip = anchor;
            tip[axis] += 4.5;
            let pointer = project(&camera, tip, size).unwrap();
            assert_eq!(hit_axis(gizmo, &camera, size, pointer), Some(axis));
        }
        assert!(hit_axis(gizmo, &camera, size, [0., 0.]).is_none());
    }
    #[::std::prelude::v1::test]
    fn zoomed_axis_rebase_retains_snapped_offset_and_pick_tolerance(){
        let camera=World3dCamera{position:[90.,144.,120.],yaw:0.6435011,pitch:(8_f32/15.).atan(),..Default::default()};
        let anchor=[0.,64.,0.];
        let size=(900.,600.);
        let gizmo=Gizmo{target:DragTarget::Selection(selection(),SelectionTransform::Resize),anchor,length:8.,direction:1.,include_y:false};
        let mut tip=anchor;tip[0]+=8.;
        let tip=project(&camera,tip,size).unwrap();
        assert_eq!(hit_axis_scaled(gizmo,&camera,size,[tip[0]+4.,tip[1]],1.5),Some(0));
        let pointer=point(px(tip[0]),px(tip[1]));
        let mut zoomed=camera;
        zoomed.zoom_at_pointer(tip[0]/size.0*2.-1.,1.-tip[1]/size.1*2.,size.0/size.1,-2.,160.);
        let (origin,ray)=pointer_ray(zoomed,pointer,(0.,0.,size.0,size.1));
        let parameter=axis_parameter(origin,ray,anchor,0).unwrap();
        let start=parameter-7.;
        assert_eq!((parameter-start).round() as i32,7);
    }

}
