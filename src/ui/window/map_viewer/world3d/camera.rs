//! World-space camera math for the independent 3D editor.

use super::types::{
    WORLD3D_DEFAULT_FOV_Y_RADIANS, WORLD3D_DEFAULT_SPEED, WORLD3D_DEFAULT_VIEW_DISTANCE,
    WORLD3D_NEAR_PLANE, WORLD3D_SURFACE_EYE_OFFSET, World3dCameraSnapshot, World3dProjectionKind,
    World3dSelection,
};
use bedrock_world::Dimension;
use gpui_3d::{Camera, Vec3};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

const MAX_ABS_PITCH: f32 = 1.553_343; // 89 degrees
const MIN_SPEED: f32 = 2.0;
const MAX_SPEED: f32 = 120.0;
const MIN_FOV: f32 = 25.0_f32.to_radians();
const MAX_FOV: f32 = 110.0_f32.to_radians();
const MIN_ORTHO_HEIGHT: f32 = 2.0;
const MAX_ORTHO_HEIGHT: f32 = 512.0;

/// Mutable world camera owned by one 3D editor window only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct World3dCamera {
    /// Absolute world-space eye position in blocks.
    pub position: [f64; 3],
    /// Horizontal rotation; zero looks north (-Z), positive turns toward east (+X).
    pub yaw: f32,
    /// Vertical rotation; positive looks down.
    pub pitch: f32,
    pub fov_y_radians: f32,
    pub view_distance: f32,
    pub projection: World3dProjectionKind,
    pub ortho_height: f32,
    pub speed: f32,
}

/// Navigation state sampled by the 3D renderer independently of GPUI view updates.
#[derive(Clone)]
pub(super) struct World3dNavigation(Arc<Mutex<NavigationState>>);

struct NavigationState {
    camera: World3dCamera,
    keys_down: HashSet<String>,
    last_motion_at: Option<Instant>,
    // Both the terrain and its interaction overlay sample the same GPU frame.
    sampled: Option<(Instant, World3dCamera)>,
    #[cfg(any(test, all(windows, debug_assertions)))]
    scripted_input: bool,
}

impl World3dNavigation {
    pub(super) fn new(camera: World3dCamera) -> Self {
        Self(Arc::new(Mutex::new(NavigationState {
            camera,
            keys_down: HashSet::new(),
            last_motion_at: None,
            sampled: None,
            #[cfg(any(test, all(windows, debug_assertions)))]
            scripted_input: false,
        })))
    }

    fn state(&self) -> MutexGuard<'_, NavigationState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn camera(&self) -> World3dCamera {
        self.state().camera
    }

    pub(super) fn set_camera(&self, camera: World3dCamera) {
        let mut state = self.state();
        #[cfg(any(test, all(windows, debug_assertions)))]
        if state.scripted_input {
            return;
        }
        state.camera = camera;
        state.last_motion_at = Some(Instant::now());
    }

    pub(super) fn update_camera(&self, update: impl FnOnce(&mut World3dCamera)) -> World3dCamera {
        let mut state = self.state();
        #[cfg(any(test, all(windows, debug_assertions)))]
        if state.scripted_input {
            return state.camera;
        }
        update(&mut state.camera);
        state.camera
    }

    pub(super) fn set_key(&self, key: &str, pressed: bool) -> bool {
        let mut state = self.state();
        #[cfg(any(test, all(windows, debug_assertions)))]
        if state.scripted_input {
            return false;
        }
        let changed = if pressed {
            state.keys_down.insert(key.to_owned())
        } else {
            state.keys_down.remove(key)
        };
        if changed {
            state.last_motion_at = (!state.keys_down.is_empty()).then(Instant::now);
        }
        changed
    }

    pub(super) fn is_moving(&self) -> bool {
        !self.state().keys_down.is_empty()
    }

    pub(super) fn clear_keys(&self) {
        let mut state = self.state();
        #[cfg(any(test, all(windows, debug_assertions)))]
        if state.scripted_input {
            return;
        }
        state.keys_down.clear();
        state.last_motion_at = None;
    }

    #[cfg(any(test, all(windows, debug_assertions)))]
    pub(super) fn script_input(&self, key: Option<&str>, update: impl FnOnce(&mut World3dCamera)) {
        let mut state = self.state();
        state.scripted_input = true;
        state.keys_down.clear();
        if let Some(key) = key {
            state.keys_down.insert(key.to_owned());
        }
        update(&mut state.camera);
        state.last_motion_at = key.map(|_| Instant::now());
    }

    // Geometry and camera must use the same immutable snapshot origin, even
    // while the GPU owner is still presenting a previously queued SceneView.
    pub(super) fn sample_camera(&self, now: Instant, render_origin: [i32; 3]) -> Camera {
        let mut state = self.state();
        if let Some((sampled_at, camera)) = state.sampled
            && now <= sampled_at
        {
            return camera.gpu_camera(render_origin);
        }
        state.tick_motion(now);
        let camera = state.camera;
        state.sampled = Some((now, camera));
        camera.gpu_camera(render_origin)
    }

    /// Input must use the same projection as the most recently sampled scene,
    /// rather than the periodically refreshed inspector camera.
    pub(super) fn presented_camera(&self) -> World3dCamera {
        let state = self.state();
        state.sampled.map_or(state.camera, |(_, camera)| camera)
    }
}

impl NavigationState {
    fn tick_motion(&mut self, now: Instant) {
        if self.keys_down.is_empty() {
            self.last_motion_at = None;
            return;
        }
        if self.last_motion_at.is_some_and(|previous| now <= previous) {
            return;
        }
        let delta_seconds = self
            .last_motion_at
            .map_or(0.0, |previous| {
                now.saturating_duration_since(previous).as_secs_f32()
            })
            .clamp(0.0, 0.08);
        let forward =
            f64::from(self.keys_down.contains("w")) - f64::from(self.keys_down.contains("s"));
        let strafe =
            f64::from(self.keys_down.contains("d")) - f64::from(self.keys_down.contains("a"));
        let vertical = f64::from(self.keys_down.contains("space"))
            - f64::from(self.keys_down.contains("shift"));
        self.camera
            .move_by(forward, strafe, vertical, delta_seconds);
        self.last_motion_at = Some(now);
    }
}

impl Default for World3dCamera {
    fn default() -> Self {
        Self {
            position: [0.5, 96.0, 0.5],
            yaw: 0.0,
            pitch: 0.35,
            fov_y_radians: WORLD3D_DEFAULT_FOV_Y_RADIANS,
            view_distance: WORLD3D_DEFAULT_VIEW_DISTANCE,
            projection: World3dProjectionKind::Perspective,
            ortho_height: 48.0,
            speed: WORLD3D_DEFAULT_SPEED,
        }
    }
}

impl World3dCamera {
    #[must_use]
    pub fn forward(&self) -> [f64; 3] {
        let cos_pitch = self.pitch.cos() as f64;
        [
            -(self.yaw.sin() as f64) * cos_pitch,
            -(self.pitch.sin() as f64),
            -(self.yaw.cos() as f64) * cos_pitch,
        ]
    }

    #[must_use]
    pub fn forward_f32(&self) -> [f32; 3] {
        self.forward().map(|value| value as f32)
    }

    /// Horizontal right vector on the XZ plane.
    #[must_use]
    pub fn right(&self) -> [f64; 3] {
        [self.yaw.cos() as f64, 0.0, -self.yaw.sin() as f64]
    }

    #[must_use]
    pub fn up(&self) -> [f64; 3] {
        let f = self.forward();
        let r = self.right();
        [
            r[1] * f[2] - r[2] * f[1],
            r[2] * f[0] - r[0] * f[2],
            r[0] * f[1] - r[1] * f[0],
        ]
    }

    pub fn rotate_look(&mut self, delta_yaw: f32, delta_pitch: f32) {
        self.yaw = wrap_angle(self.yaw + delta_yaw);
        self.pitch = (self.pitch + delta_pitch).clamp(-MAX_ABS_PITCH, MAX_ABS_PITCH);
    }

    pub fn add_speed(&mut self, factor: f32) {
        self.speed = (self.speed * factor).clamp(MIN_SPEED, MAX_SPEED);
    }

    pub fn add_fov(&mut self, delta_radians: f32) {
        self.fov_y_radians = (self.fov_y_radians + delta_radians).clamp(MIN_FOV, MAX_FOV);
    }

    pub fn add_ortho_height(&mut self, factor: f32) {
        self.ortho_height = (self.ortho_height * factor).clamp(MIN_ORTHO_HEIGHT, MAX_ORTHO_HEIGHT);
    }

    /// Zoom the presented view rather than changing the movement speed.
    /// Perspective moves along the pointer ray; orthographic keeps its ray
    /// origin in place. The selected world coordinates are never changed.
    pub(super) fn zoom_at_pointer(&mut self,x:f32,y:f32,aspect:f32,steps:f32,depth:f64){
        let (origin,ray)=self.ray(x,y,aspect);
        if self.projection==World3dProjectionKind::Orthographic{
            self.add_ortho_height(1.18_f32.powf(-steps));
            let(after,_)=self.ray(x,y,aspect);
            for i in 0..3{self.position[i]+=origin[i]-after[i];}
        }else{
            let depth=depth.clamp(1.,4096.);
            let amount=(depth*(1.-1.18_f64.powf(-f64::from(steps)))).clamp(-256.,(depth-0.8).max(0.));
            for i in 0..3{self.position[i]+=ray[i]*amount;}
        }
        self.position[1]=self.position[1].clamp(-512.,1024.);
    }

    pub fn toggle_projection(&mut self) {
        self.projection = match self.projection {
            World3dProjectionKind::Perspective => World3dProjectionKind::Orthographic,
            World3dProjectionKind::Orthographic => World3dProjectionKind::Perspective,
        };
    }

    /// Applies WASD/Space/Shift-style movement.
    pub fn move_by(&mut self, forward: f64, strafe: f64, vertical: f64, delta_seconds: f32) {
        if delta_seconds <= 0.0 {
            return;
        }
        let distance = f64::from(self.speed) * f64::from(delta_seconds.clamp(0.0, 0.2));
        let f = self.forward();
        let r = self.right();
        self.position = [
            self.position[0] + f[0] * forward * distance + r[0] * strafe * distance,
            self.position[1] + f[1] * forward * distance + vertical * distance,
            self.position[2] + f[2] * forward * distance + r[2] * strafe * distance,
        ];
        self.position[1] = self.position[1].clamp(-512.0, 1024.0);
    }

    #[must_use]
    pub fn snapshot(
        &self,
        dimension: Dimension,
        aspect: f32,
        generation: u64,
    ) -> World3dCameraSnapshot {
        World3dCameraSnapshot {
            dimension,
            position: self.position,
            yaw: self.yaw,
            pitch: self.pitch,
            vertical_fov_radians: self.fov_y_radians,
            aspect: aspect.clamp(0.05, 20.0),
            view_distance: self.view_distance,
            projection: self.projection,
            ortho_height: self.ortho_height,
            generation,
        }
    }

    /// Builds the GPU camera for a camera-relative render origin.
    #[must_use]
    pub fn gpu_camera(&self, render_origin: [i32; 3]) -> Camera {
        let origin = [
            f64::from(render_origin[0]),
            0.0,
            f64::from(render_origin[2]),
        ];
        let eye = Vec3::new(
            (self.position[0] - origin[0]) as f32,
            self.position[1] as f32,
            (self.position[2] - origin[2]) as f32,
        );
        let f = self.forward_f32();
        let target = eye + Vec3::new(f[0], f[1], f[2]);
        let far = self.view_distance.max(64.0) * 2.0;
        match self.projection {
            World3dProjectionKind::Perspective => Camera::perspective(
                eye,
                target,
                Vec3::Y,
                self.fov_y_radians,
                WORLD3D_NEAR_PLANE,
                far,
            ),
            World3dProjectionKind::Orthographic => Camera::orthographic(
                eye,
                target,
                Vec3::Y,
                self.ortho_height,
                WORLD3D_NEAR_PLANE,
                far,
            ),
        }
    }

    /// Casts a normalized-device-coordinate ray in world space with f64 precision.
    #[must_use]
    pub fn ray(&self, ndc_x: f32, ndc_y: f32, aspect: f32) -> ([f64; 3], [f64; 3]) {
        let f = self.forward();
        let r = self.right();
        let u = self.up();
        let aspect = f64::from(aspect.clamp(0.05, 20.0));
        match self.projection {
            World3dProjectionKind::Perspective => {
                let half_h = f64::from(self.fov_y_radians * 0.5).tan();
                let half_w = half_h * aspect;
                let dx = f64::from(ndc_x) * half_w;
                let dy = f64::from(ndc_y) * half_h;
                let dir = normalize3([
                    f[0] + r[0] * dx + u[0] * dy,
                    f[1] + r[1] * dx + u[1] * dy,
                    f[2] + r[2] * dx + u[2] * dy,
                ]);
                (self.position, dir)
            }
            World3dProjectionKind::Orthographic => {
                let half_h = f64::from(self.ortho_height) * 0.5;
                let half_w = half_h * aspect;
                let dx = f64::from(ndc_x) * half_w;
                let dy = f64::from(ndc_y) * half_h;
                let origin = [
                    self.position[0] + r[0] * dx + u[0] * dy,
                    self.position[1] + r[1] * dx + u[1] * dy,
                    self.position[2] + r[2] * dx + u[2] * dy,
                ];
                (origin, f)
            }
        }
    }

    /// Places the camera at a block column with an explicit world Y.
    pub fn teleport_to(&mut self, x: i32, y: f64, z: i32) {
        self.position = [f64::from(x) + 0.5, y, f64::from(z) + 0.5];
    }

    /// Places the camera above a safe surface block.
    pub fn teleport_to_surface(&mut self, x: i32, surface_y: i32, z: i32) {
        self.teleport_to(x, f64::from(surface_y) + WORLD3D_SURFACE_EYE_OFFSET, z);
    }

    /// Frames a selection from outside its center.
    pub fn frame_selection(&mut self, selection: &World3dSelection) {
        let center: [f64; 3] = std::array::from_fn(|i| {
            (f64::from(selection.min[i]) + f64::from(selection.max[i]) + 1.) * 0.5
        });
        let size = selection.size();
        let span = f64::from(size[0].max(size[2]).max(size[1])).max(8.0);
        self.position = [
            center[0] + span * 0.9,
            center[1] + span * 0.8,
            center[2] + span * 0.9,
        ];
        self.yaw = std::f32::consts::FRAC_PI_4;
        self.pitch = (0.8_f32 / (2.0_f32.sqrt() * 0.9)).atan();
        self.ortho_height = ((span * 1.8) as f32).clamp(MIN_ORTHO_HEIGHT, MAX_ORTHO_HEIGHT);
    }
}

fn normalize3(value: [f64; 3]) -> [f64; 3] {
    let len = (value[0] * value[0] + value[1] * value[1] + value[2] * value[2])
        .sqrt()
        .max(1.0e-9);
    [value[0] / len, value[1] / len, value[2] / len]
}

fn wrap_angle(value: f32) -> f32 {
    let two_pi = std::f32::consts::TAU;
    let mut wrapped = value % two_pi;
    if wrapped > std::f32::consts::PI {
        wrapped -= two_pi;
    } else if wrapped < -std::f32::consts::PI {
        wrapped += two_pi;
    }
    wrapped
}
#[cfg(test)]
mod tests {
    #[::std::prelude::v1::test]
    fn pointer_zoom_preserves_the_world_ray(){
        let mut camera=World3dCamera{position:[50.,100.,50.],yaw:0.4,pitch:0.3,..World3dCamera::default()};
        for projection in [World3dProjectionKind::Perspective,World3dProjectionKind::Orthographic]{
            camera.projection=projection;
            let (origin,ray)=camera.ray(0.4,-0.3,1.7);
            let point:[f64;3]=std::array::from_fn(|i|origin[i]+ray[i]*30.);
            let before=camera.position;
            camera.zoom_at_pointer(0.4,-0.3,1.7,-2.,30.);
            assert_ne!(camera.position,before);
            let (after,direction)=camera.ray(0.4,-0.3,1.7);
            let delta:[f64;3]=std::array::from_fn(|i|point[i]-after[i]);
            let distance=delta.into_iter().zip(direction).map(|(a,b)|a*b).sum::<f64>();
            for i in 0..3{assert!((delta[i]-direction[i]*distance).abs()<0.001);}
        }
    }

    use super::*;
    use crate::ui::window::map_viewer::world3d::types::{World3dProjectionKind, World3dSelection};
    use bedrock_world::Dimension;

    fn assert_close(left: f32, right: f32) {
        assert!((left - right).abs() < 1.0e-4, "{left} != {right}");
    }

    #[test]
    fn forward_uses_minecraft_yaw_pitch_convention() {
        let mut camera = World3dCamera::default();
        camera.yaw = 0.0;
        camera.pitch = 0.0;
        let forward = camera.forward();
        assert!(forward[0].abs() < 1.0e-6);
        assert!(forward[1].abs() < 1.0e-6);
        assert_close(forward[2] as f32, -1.0);
        camera.yaw = std::f32::consts::FRAC_PI_2;
        let forward = camera.forward();
        assert_close(forward[0] as f32, -1.0);
        assert_close(forward[2] as f32, 0.0);
    }

    #[test]
    fn horizontal_fov_is_wider_than_vertical_for_landscape_viewports() {
        let camera = World3dCamera::default();
        let snapshot = camera.snapshot(Dimension::Overworld, 16.0 / 9.0, 1);
        assert!(snapshot.horizontal_fov_radians() > snapshot.vertical_fov_radians);
        let square = camera.snapshot(Dimension::Overworld, 1.0, 1);
        assert!((square.horizontal_fov_radians() - square.vertical_fov_radians).abs() < 1.0e-5);
    }

    #[test]
    fn gpu_camera_is_relative_to_the_render_origin() {
        let mut camera = World3dCamera::default();
        camera.position = [10_000.5, 120.0, -40_000.5];
        camera.yaw = 0.0;
        camera.pitch = 0.0;
        let gpu = camera.gpu_camera([9_984, 0, -40_000]);
        assert!((gpu.eye.x - 16.5).abs() < 1.0e-3);
        assert!((gpu.eye.z + 0.5).abs() < 1.0e-3);
    }

    #[test]
    fn navigation_moves_on_renderer_samples_without_ui_render() {
        let navigation = World3dNavigation::new(World3dCamera::default());
        navigation.set_key("w", true);
        let frame = Instant::now() + std::time::Duration::from_millis(16);
        let initial_z = navigation.camera().position[2];
        let sampled = navigation.sample_camera(frame, [0; 3]);
        assert!(sampled.eye.z < initial_z as f32);
        navigation.clear_keys();
        let stopped_z = navigation.camera().position[2];
        navigation.sample_camera(frame + std::time::Duration::from_millis(16), [0; 3]);
        assert_eq!(navigation.camera().position[2], stopped_z);
        navigation.update_camera(|camera| camera.position[0] = 512.5);
        assert_close(
            navigation
                .sample_camera(frame + std::time::Duration::from_millis(32), [512, 0, 0])
                .eye
                .x,
            0.5,
        );
    }

    #[test]
    fn queued_camera_samples_preserve_each_scene_origin() {
        let mut camera = World3dCamera::default();
        camera.position = [512.5, 80., 0.5];
        let navigation = World3dNavigation::new(camera);
        let old_navigation = navigation.clone();
        let old_sample = move |now| old_navigation.sample_camera(now, [0; 3]);
        // The UI has rebased its next snapshot, while the GPU owner can still
        // present the previously queued snapshot through its retained sampler.
        let new_navigation = navigation.clone();
        let new_sample = move |now| new_navigation.sample_camera(now, [512, 0, 0]);
        let frame = Instant::now();
        assert_close(old_sample(frame).eye.x, 512.5);
        assert_close(new_sample(frame).eye.x, 0.5);
    }

    #[test]
    fn terrain_and_overlay_share_one_camera_per_frame_even_with_input_between_samples() {
        let navigation = World3dNavigation::new(World3dCamera::default());
        navigation.set_key("d", true);
        let frame = Instant::now() + std::time::Duration::from_millis(20);
        let terrain = navigation.sample_camera(frame, [0; 3]);
        navigation.update_camera(|camera| camera.rotate_look(0.7, 0.2));
        let overlay = navigation.sample_camera(frame, [0; 3]);
        assert_eq!(terrain.eye, overlay.eye);
        assert_eq!(terrain.target, overlay.target);
        let next = navigation.sample_camera(frame + std::time::Duration::from_millis(8), [0; 3]);
        assert_ne!(next.target, terrain.target);
        assert_eq!(
            navigation.presented_camera().gpu_camera([0; 3]).eye,
            next.eye
        );
    }

    #[test]
    fn rays_are_finite_and_normalized_at_extreme_pitch() {
        let mut camera = World3dCamera::default();
        camera.pitch = 1.5;
        let (origin, direction) = camera.ray(0.0, 0.0, 16.0 / 9.0);
        assert!(origin.iter().all(|value| value.is_finite()));
        assert!(direction.iter().all(|value| value.is_finite()));
        let length = (direction[0] * direction[0]
            + direction[1] * direction[1]
            + direction[2] * direction[2])
            .sqrt();
        assert!((length - 1.0).abs() < 1.0e-5);
    }

    #[test]
    fn orthographic_projection_uses_parallel_rays() {
        let mut camera = World3dCamera::default();
        camera.projection = World3dProjectionKind::Orthographic;
        let (left_origin, left_direction) = camera.ray(-1.0, 0.0, 2.0);
        let (right_origin, right_direction) = camera.ray(1.0, 0.0, 2.0);
        assert!((left_origin[0] - right_origin[0]).abs() > 0.1);
        assert!((left_direction[0] - right_direction[0]).abs() < 1.0e-6);
        assert!((left_direction[1] - right_direction[1]).abs() < 1.0e-6);
        assert!((left_direction[2] - right_direction[2]).abs() < 1.0e-6);
    }

    #[test]
    fn framing_a_selection_stays_outside_its_volume() {
        let mut camera = World3dCamera::default();
        camera.frame_selection(&World3dSelection {
            dimension: Dimension::Overworld,
            min: [0, 64, 0],
            max: [15, 79, 15],
        });
        assert!(camera.position[0] > 0.0);
        assert!(camera.position[1] > 79.0);
        assert!(camera.position[2] > 0.0);
        let center = [8., 72., 8.];
        let direction = normalize3(std::array::from_fn(|i| center[i] - camera.position[i]));
        for (actual, expected) in camera.forward().into_iter().zip(direction) {
            assert_close(actual as f32, expected as f32);
        }
    }
}
