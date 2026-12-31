use super::mesh::{
    CapePreviewMode, SkinLayerMode, SkinPreviewGeometrySource, SkinPreviewMeshes, skin_player_mesh,
    skin_preview_motion_scene_view,
};
use super::selector::{
    page_count, page_for_index, render_current_preview, render_skin_pack_picker,
    render_skin_selector,
};
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SKIN_PREVIEW_WINDOW_WIDTH: f32 = 640.0;
const SKIN_PREVIEW_WINDOW_HEIGHT: f32 = 600.0;
const SKIN_PREVIEW_MIN_ZOOM: f32 = 0.72;
const SKIN_PREVIEW_MAX_ZOOM: f32 = 1.65;
const SKIN_PREVIEW_DEFAULT_ZOOM: f32 = 1.0;
const SKIN_PREVIEW_WHEEL_ZOOM_PER_LINE: f32 = 1.10;
const SKIN_PREVIEW_MAX_WHEEL_LINES_PER_EVENT: f32 = 4.0;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PreviewMotion {
    #[default]
    Still,
    Walk,
    Run,
}

impl PreviewMotion {
    fn time(self, started_at: Instant, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(started_at);
        match self {
            Self::Still => Duration::ZERO,
            Self::Walk => elapsed,
            // The renderer reuses the same retained rig and continuously samples
            // its gait at the run cadence, without rebuilding or reloading a mesh.
            Self::Run => elapsed.mul_f32(1.8),
        }
    }
}

fn skin_preview_wheel_zoom_factor(delta_y: f32, line_height: f32) -> f32 {
    if !delta_y.is_finite() || !line_height.is_finite() {
        return 1.0;
    }
    let line_height = line_height.abs().max(1.0);
    let lines = (delta_y / line_height).clamp(
        -SKIN_PREVIEW_MAX_WHEEL_LINES_PER_EVENT,
        SKIN_PREVIEW_MAX_WHEEL_LINES_PER_EVENT,
    );
    SKIN_PREVIEW_WHEEL_ZOOM_PER_LINE.powf(lines)
}

#[derive(Clone)]
pub struct SkinPreviewWindowSkin {
    pub display_name: SharedString,
    pub texture_path: SharedString,
    pub model_label: Option<SharedString>,
    pub preview_path: Option<SharedString>,
    pub geometry_path: Option<SharedString>,
    pub geometry_identifier: Option<SharedString>,
    pub base_pose_animation: Option<SharedString>,
    pub cape_texture_path: Option<SharedString>,
    pub cape_elytra_texture_path: Option<SharedString>,
}

#[derive(Clone)]
pub struct SkinPreviewWindowInit {
    pub instance_path: Option<SharedString>,
    pub title: SharedString,
    pub skins: Arc<[SkinPreviewWindowSkin]>,
    pub selected_index: usize,
}

pub struct SkinPreviewWindowView {
    instance_path: Option<SharedString>,
    missing_base_pose: bool,
    title: SharedString,
    skins: Arc<[SkinPreviewWindowSkin]>,
    embedded: bool,
    slim_override: Option<bool>,
    pack_rig_available: Option<bool>,
    selected_index: usize,
    mesh: Option<Result<Arc<SkinPreviewMeshes>, SharedString>>,
    mesh_request_id: u64,
    motion: PreviewMotion,
    walk_started_at: Instant,
    view_yaw: f32,
    view_pitch: f32,
    view_zoom: f32,
    drag_position: Option<Point<Pixels>>,
    layer_mode: SkinLayerMode,
    cape_mode: CapePreviewMode,
    selector_expanded: bool,
    selector_page: usize,
    _subscriptions: Vec<Subscription>,
}

fn default_view_angles(skin: Option<&SkinPreviewWindowSkin>) -> (f32, f32) {
    let cape = skin.is_some_and(|s| s.cape_texture_path.is_some());
    if cape {
        // Bedrock shows the mannequin from above its left shoulder.
        (215_f32.to_radians(), 13_f32.to_radians())
    } else if skin.is_some_and(|s| {
        s.base_pose_animation.is_some()
            && s.geometry_identifier
                .as_deref()
                .is_some_and(|id| !super::custom_geometry::is_stock_geometry(id))
    }) {
        // A straight-on view completely hides sagittal fins and turns horizontal
        // wings edge-on. Orbit only the camera; do not invent an animation pose.
        (32_f32.to_radians(), 19_f32.to_radians())
    } else {
        (0.0, 0.0)
    }
}

impl SkinPreviewWindowView {
    fn new(init: SkinPreviewWindowInit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(init, false, cx);
        this._subscriptions
            .push(cx.observe_global_in::<I18n>(window, |this, window, cx| {
                let title = if this
                    .current_skin()
                    .is_some_and(|skin| skin.cape_texture_path.is_some())
                {
                    t!("CapePreview.window_title", name = &this.title)
                } else {
                    t!("SkinPreview.window_title", name = &this.title)
                };
                window.set_title(title.as_ref());
                cx.notify();
            }));
        this
    }

    pub(crate) fn embedded(init: SkinPreviewWindowInit, cx: &mut Context<Self>) -> Self {
        Self::build(init, true, cx)
    }

    fn build(init: SkinPreviewWindowInit, embedded: bool, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<I18n>(|_, cx| cx.notify()),
        ];
        let selected_index = init.selected_index.min(init.skins.len().saturating_sub(1));
        let selector_page = page_for_index(selected_index);
        let (view_yaw, view_pitch) = default_view_angles(init.skins.get(selected_index));
        let mut this = Self {
            title: init.title,
            instance_path: init.instance_path,
            missing_base_pose: false,
            skins: init.skins,
            embedded,
            slim_override: None,
            pack_rig_available: None,
            selected_index,
            mesh: None,
            mesh_request_id: 0,
            motion: PreviewMotion::Still,
            walk_started_at: Instant::now(),
            view_yaw,
            view_pitch,
            view_zoom: SKIN_PREVIEW_DEFAULT_ZOOM,
            drag_position: None,
            layer_mode: SkinLayerMode::Extruded,
            cape_mode: CapePreviewMode::Cape,
            selector_expanded: false,
            selector_page,
            _subscriptions: subscriptions,
        };
        this.load_mesh(cx);
        this
    }

    fn load_mesh(&mut self, cx: &mut Context<Self>) {
        let Some(skin) = self.current_skin().cloned() else {
            self.mesh = Some(Err(t!("SkinPreview.no_texture")));
            cx.notify();
            return;
        };
        self.mesh = None;
        self.mesh_request_id = self.mesh_request_id.saturating_add(1);
        let request_id = self.mesh_request_id;
        let texture_path = skin.texture_path.to_string();
        let slim_arms = self.slim_arms();
        let layer_mode = self.layer_mode;
        let cape_mode = self.cape_mode;
        let cape_texture_path = skin.cape_texture_path.map(|path| path.to_string());
        let cape_elytra_texture_path = skin
            .cape_elytra_texture_path
            .as_ref()
            .filter(|_| cape_texture_path.is_some())
            .map(|path| path.to_string());
        let pack_default = self.slim_override.is_none();
        if pack_default
            && skin.geometry_path.is_none()
            && let Some(identifier) = skin.geometry_identifier.as_ref()
            && !super::custom_geometry::is_stock_geometry(identifier.as_ref())
        {
            self.pack_rig_available = Some(false);
            self.mesh = Some(Err(t!(
                "SkinPreview.error.geometry_missing",
                name = identifier
            )));
            cx.notify();
            return;
        }
        let geometry_source = pack_default
            .then_some(skin.geometry_path.as_ref())
            .flatten()
            .zip(skin.geometry_identifier.as_ref())
            .map(|(path, identifier)| (path.to_string(), identifier.to_string()));
        let base_pose = skin.base_pose_animation;
        let instance = self.instance_path.clone();
        self.missing_base_pose = false;
        cx.notify();
        cx.spawn(async move |handle, cx| {
            let (result, unavailable) = cx
                .background_spawn(async move {
                    let mut unavailable = false;
                    let geometry_source = geometry_source.map(|(path, identifier)| {
                        let initial_pose = base_pose.as_ref().and_then(|id| {
                            let rotation = crate::core::minecraft::skin_packs::pose::rotations(
                                Path::new(&path).parent()?,
                                instance.as_ref().map(|p| Path::new(p.as_ref())),
                                id.as_ref(),
                            );
                            unavailable = rotation.is_none();
                            rotation
                        });
                        SkinPreviewGeometrySource {
                            path,
                            identifier,
                            initial_pose,
                        }
                    });
                    (
                        skin_player_mesh(
                            Path::new(&texture_path),
                            slim_arms,
                            layer_mode,
                            geometry_source,
                            cape_texture_path.as_deref().map(Path::new),
                            cape_elytra_texture_path.as_deref().map(Path::new),
                            cape_mode,
                        )
                        .map_err(SharedString::from),
                        unavailable,
                    )
                })
                .await;

            if let Err(error) = handle.update(cx, |this, cx| {
                if this.mesh_request_id == request_id {
                    // A pack can ship one geometry file for many textures. A
                    // stock skin in that pack still uses the stock layers unless
                    // its particular geometry identifier actually resolved.
                    if pack_default && let Ok(mesh) = &result {
                        this.pack_rig_available = Some(mesh.uses_authored_rig());
                    }
                    this.missing_base_pose = unavailable;
                    this.mesh = Some(result);
                    cx.notify();
                }
            }) {
                eprintln!("Failed to update skin preview mesh: {error:?}");
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn theme_colors(&self, now: Instant, cx: &App) -> ThemeColors {
        let theme = cx.global::<ThemeState>();
        theme.colors(now)
    }

    /// Refresh the source pack without resetting the camera or selector.
    pub(crate) fn refresh_sources(&mut self, init: SkinPreviewWindowInit, cx: &mut Context<Self>) {
        let selected = self.current_skin().map(|skin| skin.display_name.clone());
        let next_index = selected
            .as_ref()
            .and_then(|name| {
                init.skins
                    .iter()
                    .position(|skin| &skin.display_name == name)
            })
            .unwrap_or_else(|| self.selected_index.min(init.skins.len().saturating_sub(1)));
        self.title = init.title;
        self.instance_path = init.instance_path;
        self.skins = init.skins;
        self.selected_index = next_index;
        self.selector_page = page_for_index(next_index);
        self.pack_rig_available = None;
        self.load_mesh(cx);
        cx.notify();
    }

    fn current_skin(&self) -> Option<&SkinPreviewWindowSkin> {
        self.skins.get(self.selected_index)
    }

    fn detected_slim_arms(&self) -> bool {
        self.current_skin()
            .and_then(|skin| skin.model_label.as_ref())
            .is_some_and(|label| label.as_ref().eq_ignore_ascii_case("Alex"))
    }

    fn slim_arms(&self) -> bool {
        self.slim_override
            .unwrap_or_else(|| self.detected_slim_arms())
    }

    fn automatic_model_label(&self) -> SharedString {
        let model = if self.pack_rig_available() {
            t!("SkinPreview.pack_model")
        } else if self.detected_slim_arms() {
            t!("SkinPreview.slim_model")
        } else {
            t!("SkinPreview.classic_model")
        };
        t!("SkinPreview.auto_model", model = &model)
    }

    fn select_model(&mut self, index: usize, cx: &mut Context<Self>) {
        let next = match index {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => return,
        };
        if self.slim_override == next {
            return;
        }
        let previous = (self.uses_pack_geometry(), self.slim_arms());
        let custom_model_mode_changed = self.slim_override.is_none() != next.is_none()
            && self
                .current_skin()
                .and_then(|skin| skin.geometry_identifier.as_ref())
                .is_some_and(|id| !super::custom_geometry::is_stock_geometry(id.as_ref()));
        self.slim_override = next;
        if !custom_model_mode_changed && previous == (self.uses_pack_geometry(), self.slim_arms()) {
            // Pinning the detected stock model changes only the menu. Avoid a
            // loading frame or an unnecessary trip through the mesh worker.
            cx.notify();
        } else {
            self.load_mesh(cx);
        }
    }

    fn current_skin_label(&self) -> SharedString {
        self.current_skin()
            .map(|skin| skin.display_name.clone())
            .filter(|label| !label.as_ref().trim().is_empty())
            .unwrap_or_else(|| self.title.clone())
    }

    pub(super) fn select_skin(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.skins.len() || index == self.selected_index {
            return;
        }

        let untouched =
            (self.view_yaw, self.view_pitch) == default_view_angles(self.current_skin());
        self.selected_index = index;
        if untouched {
            (self.view_yaw, self.view_pitch) = default_view_angles(self.current_skin());
        }
        self.slim_override = None;
        self.pack_rig_available = None;
        self.selector_page = page_for_index(index);
        self.walk_started_at = Instant::now();
        self.load_mesh(cx);
    }

    fn select_previous_skin(&mut self, cx: &mut Context<Self>) {
        if self.skins.len() < 2 {
            return;
        }
        let index = if self.selected_index == 0 {
            self.skins.len() - 1
        } else {
            self.selected_index - 1
        };
        self.select_skin(index, cx);
    }

    fn select_next_skin(&mut self, cx: &mut Context<Self>) {
        if self.skins.len() < 2 {
            return;
        }
        self.select_skin((self.selected_index + 1) % self.skins.len(), cx);
    }

    fn set_motion(&mut self, motion: PreviewMotion, now: Instant, cx: &mut Context<Self>) {
        if self.motion == motion {
            return;
        }
        self.motion = motion;
        self.walk_started_at = now;
        cx.notify();
    }

    fn toggle_walking(&mut self, now: Instant, cx: &mut Context<Self>) {
        self.set_motion(
            if self.motion == PreviewMotion::Still {
                PreviewMotion::Walk
            } else {
                PreviewMotion::Still
            },
            now,
            cx,
        );
    }

    fn pack_rig_available(&self) -> bool {
        self.pack_rig_available.unwrap_or_else(|| {
            self.current_skin().is_some_and(|skin| {
                skin.geometry_path.is_some() && skin.geometry_identifier.is_some()
            })
        })
    }

    fn uses_pack_geometry(&self) -> bool {
        self.slim_override.is_none() && self.pack_rig_available()
    }

    fn shows_texture(&self) -> bool {
        self.embedded && self.uses_pack_geometry() && self.layer_mode == SkinLayerMode::Flat
    }

    fn can_animate(&self) -> bool {
        matches!(&self.mesh, Some(Ok(mesh)) if mesh.has_walk_animation())
    }

    fn toggle_layer_mode(&mut self, cx: &mut Context<Self>) {
        self.layer_mode = if self.layer_mode.is_extruded() {
            SkinLayerMode::Flat
        } else {
            SkinLayerMode::Extruded
        };
        if self.uses_pack_geometry() {
            // The authored rig doesn't describe a separate vanilla clothing
            // layer. Let the user inspect its actual texture without replacing it.
            cx.notify();
        } else {
            self.load_mesh(cx);
        }
    }

    fn toggle_cape_mode(&mut self, cx: &mut Context<Self>) {
        self.cape_mode = match self.cape_mode {
            CapePreviewMode::Cape => CapePreviewMode::ElytraFolded,
            CapePreviewMode::ElytraFolded => CapePreviewMode::ElytraSpread,
            CapePreviewMode::ElytraSpread => CapePreviewMode::Cape,
        };
        self.load_mesh(cx);
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        (self.view_yaw, self.view_pitch) = default_view_angles(self.current_skin());
        self.view_zoom = SKIN_PREVIEW_DEFAULT_ZOOM;
        cx.notify();
    }

    fn zoom_preview_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let next_zoom =
            (self.view_zoom * factor).clamp(SKIN_PREVIEW_MIN_ZOOM, SKIN_PREVIEW_MAX_ZOOM);
        if (next_zoom - self.view_zoom).abs() <= f32::EPSILON {
            return;
        }
        self.view_zoom = next_zoom;
        cx.notify();
    }

    pub(super) fn toggle_selector_expanded(&mut self, cx: &mut Context<Self>) {
        self.selector_page = page_for_index(self.selected_index);
        self.selector_expanded = !self.selector_expanded;
        cx.notify();
    }

    pub(super) fn select_previous_selector_page(&mut self, cx: &mut Context<Self>) {
        let page_count = page_count(self.skins.len());
        if page_count < 2 {
            return;
        }
        self.selector_page = if self.selector_page == 0 {
            page_count - 1
        } else {
            self.selector_page - 1
        };
        cx.notify();
    }

    pub(super) fn select_next_selector_page(&mut self, cx: &mut Context<Self>) {
        let page_count = page_count(self.skins.len());
        if page_count < 2 {
            return;
        }
        self.selector_page = (self.selector_page + 1) % page_count;
        cx.notify();
    }

    fn begin_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.drag_position = Some(position);
        cx.notify();
    }

    fn update_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !event.dragging() {
            self.drag_position = None;
            return;
        }
        let Some(previous) = self.drag_position.replace(event.position) else {
            cx.notify();
            return;
        };
        let delta_x = (event.position.x - previous.x) / px(1.0);
        let delta_y = (event.position.y - previous.y) / px(1.0);
        self.view_yaw += delta_x * 0.012;
        self.view_pitch = (self.view_pitch + delta_y * 0.010).clamp(-0.75, 0.45);
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        self.drag_position = None;
        cx.notify();
    }

    fn render_button(
        &self,
        colors: &ThemeColors,
        id: &'static str,
        icon: &'static str,
        active: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .w(px(34.))
            .h(px(34.))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .border_1()
            .border_color(if active { colors.accent } else { colors.border })
            .bg(if active {
                Hsla {
                    a: 0.12,
                    ..colors.accent
                }
            } else {
                colors.surface
            })
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(
                svg()
                    .path(icon)
                    .w(px(15.))
                    .h(px(15.))
                    .text_color(if active {
                        colors.accent
                    } else {
                        colors.text_secondary
                    }),
            )
    }

    fn render_canvas(
        &self,
        colors: &ThemeColors,
        now: Instant,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _i18n = cx.global::<I18n>().clone();
        match &self.mesh {
            Some(Ok(mesh)) => {
                let mesh = mesh.clone();
                let view_yaw = self.view_yaw;
                let view_pitch = self.view_pitch;
                let view_zoom = self.view_zoom;
                let walk_time = self.motion.time(self.walk_started_at, now);
                let scene_view = match skin_preview_motion_scene_view(
                    &mesh,
                    view_yaw,
                    view_pitch,
                    view_zoom,
                    walk_time,
                    self.motion == PreviewMotion::Run,
                ) {
                    Ok(scene_view) => scene_view,
                    Err(error) => {
                        return centered_status(
                            colors,
                            t!("SkinPreview.mesh_error", detail = error),
                        );
                    }
                };
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .bg(colors.surface)
                    .cursor_pointer()
                    .child(gpui_3d::scene_view::element(scene_view))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                            this.begin_drag(event.position, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                        this.update_drag(event, cx);
                        cx.stop_propagation();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                            this.end_drag(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                            this.end_drag(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                        let line_height = window.line_height();
                        let delta_y = event.delta.pixel_delta(line_height).y / px(1.0);
                        let factor = skin_preview_wheel_zoom_factor(delta_y, line_height / px(1.0));
                        if (factor - 1.0).abs() > f32::EPSILON {
                            this.zoom_preview_by(factor, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .into_any_element()
            }
            Some(Err(error)) => {
                centered_status(colors, t!("SkinPreview.mesh_error", detail = error))
            }
            None => centered_status(colors, t!("SkinPreview.generating")),
        }
    }
}

impl SkinPreviewWindowView {
    fn render_embedded(
        &self,
        c: &ThemeColors,
        now: Instant,
        split: bool,
        stage_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::ui::components::{
            button::{command_with_hover, icon_action},
            dropdown::{Dropdown, DropdownOption},
            slider::Slider,
            tooltip::Tooltip,
        };

        let cape = self
            .current_skin()
            .is_some_and(|skin| skin.cape_texture_path.is_some());
        let texture_view = self.shows_texture();
        let owner = cx.entity().downgrade();
        let rotate = Slider::new(
            "appearance-preview-rotation",
            c,
            0.,
            360.,
            self.view_yaw.to_degrees().rem_euclid(360.),
            move |angle, cx| {
                let _ = owner.update(cx, |view, cx| {
                    view.view_yaw = angle.to_radians();
                    cx.notify();
                });
            },
        )
        .width(px(if split { 100. } else { 88. }));
        let mut selection = vec![];
        if cape {
            selection.extend([
                t!("CapePreview.mode_cape"),
                t!("CapePreview.mode_elytra_folded"),
                t!("CapePreview.mode_elytra_spread"),
            ]);
        } else {
            selection.push(self.automatic_model_label());
            selection.push(t!("SkinPreview.classic_model"));
            selection.push(t!("SkinPreview.slim_model"));
        }
        let index = if cape {
            match self.cape_mode {
                CapePreviewMode::Cape => 0,
                CapePreviewMode::ElytraFolded => 1,
                CapePreviewMode::ElytraSpread => 2,
            }
        } else {
            self.slim_override.map_or(0, |slim| 1 + usize::from(slim))
        };
        let owner = cx.entity().downgrade();
        let mode = Dropdown::new(
            "appearance-preview-shape",
            c,
            px(156.),
            selection[index].clone(),
            selection.into_iter().map(DropdownOption::from).collect(),
            index,
            self.current_skin().is_some(),
            move |index, _, cx| {
                let _ = owner.update(cx, |view, cx| {
                    if cape {
                        let next = match index {
                            1 => CapePreviewMode::ElytraFolded,
                            2 => CapePreviewMode::ElytraSpread,
                            _ => CapePreviewMode::Cape,
                        };
                        if view.cape_mode != next {
                            view.cape_mode = next;
                            view.load_mesh(cx);
                        }
                    } else {
                        view.select_model(index, cx);
                    }
                });
            },
        )
        .with_height(px(36.))
        .fit_trigger_label()
        .align_menu_end()
        .activate_on_press();

        let accessory_row = |label: SharedString, right: AnyElement| {
            h_stack()
                .w_full()
                .min_h(px(36.))
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.))
                .text_size(px(13.))
                .child(div().flex_none().child(label))
                .child(right)
        };
        let segment = |children: Vec<AnyElement>| {
            h_stack()
                .flex_wrap()
                .p(px(3.))
                .gap(px(2.))
                .rounded(px(10.))
                .bg(c.surface)
                .children(children)
        };
        let segment_button = |id, selected, label: SharedString| {
            command_with_hover(
                c,
                id,
                false,
                Some(if selected { c.paper } else { c.surface_hover }),
            )
            .h(px(30.))
            .px(px(8.))
            .rounded(px(8.))
            .bg(if selected {
                c.paper
            } else {
                transparent_black()
            })
            .when(selected, |item| item.font_weight(FontWeight::SEMIBOLD))
            .child(label)
        };
        let layer = segment(
            [
                (true, t!("SkinPreview.layer_3d")),
                (
                    false,
                    if self.uses_pack_geometry() {
                        t!("SkinPreview.flat_texture")
                    } else {
                        t!("SkinPreview.layer_flat")
                    },
                ),
            ]
            .into_iter()
            .map(|(extruded, label)| {
                segment_button(
                    ("appearance-preview-layer", extruded as usize),
                    extruded == self.layer_mode.is_extruded(),
                    label,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        if extruded != view.layer_mode.is_extruded() {
                            view.toggle_layer_mode(cx);
                        }
                    }),
                )
                .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                    if event.is_keyboard() && extruded != view.layer_mode.is_extruded() {
                        view.toggle_layer_mode(cx);
                    }
                }))
                .into_any_element()
            })
            .collect(),
        );
        let motion = segment(
            [
                (PreviewMotion::Still, t!("SkinPreview.motion_still")),
                (PreviewMotion::Walk, t!("SkinPreview.motion_walk")),
                (PreviewMotion::Run, t!("SkinPreview.motion_run")),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (motion, label))| {
                let available =
                    motion == PreviewMotion::Still || (!texture_view && self.can_animate());
                segment_button(
                    ("appearance-preview-motion", index),
                    self.motion == motion,
                    label,
                )
                .tab_stop(available)
                .when(!available, |item| item.opacity(0.45).cursor_default())
                .when(available, |item| {
                    item.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            view.set_motion(motion, window.animation_time(), cx);
                        }),
                    )
                    .on_click(cx.listener(
                        move |view, event: &ClickEvent, window, cx| {
                            if event.is_keyboard() {
                                view.set_motion(motion, window.animation_time(), cx);
                            }
                        },
                    ))
                })
                .into_any_element()
            })
            .collect(),
        );
        let reset = Tooltip::new(t!("SkinPreview.reset_view")).attach(
            icon_action(
                c,
                "appearance-preview-reset-view",
                lucide_gpui::icon!(rotate_ccw),
            )
            .size(px(36.))
            .rounded_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, _, cx| {
                    view.reset_view(cx);
                }),
            )
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                if event.is_keyboard() {
                    view.reset_view(cx);
                }
            })),
        );
        let preview = if texture_view {
            let skin = self
                .current_skin()
                .expect("texture view requires a selected skin");
            center()
                .size_full()
                .p(px(16.))
                .bg(c.surface)
                .child(
                    img(std::path::PathBuf::from(skin.texture_path.as_ref()))
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        .render_to_bounds()
                        .with_fallback({
                            let c = *c;
                            move || centered_status(&c, t!("SkinPreview.no_texture"))
                        }),
                )
                .into_any_element()
        } else {
            self.render_canvas(c, now, cx)
        };

        // Keep camera controls in the preview surface, separate from the
        // skin inspector. The toolbar is a sibling of the draggable canvas,
        // so its hit targets don't compete with orbit/zoom.
        let stage = v_stack()
            .min_w(px(0.))
            .when(split, |stage| stage.flex_1())
            .when(!split, |stage| stage.w_full())
            .rounded(px(16.))
            .overflow_hidden()
            .bg(c.surface)
            .child(
                div()
                    .w_full()
                    // Keep the sheet and close target stationary when the
                    // camera toolbar is replaced with a flat texture.
                    .h(stage_height + if texture_view { px(44.) } else { px(0.) })
                    .flex_none()
                    .child(preview),
            )
            .when(!texture_view, |stage| {
                stage.child(
                    h_stack()
                        .px(px(12.))
                        .pb(px(8.))
                        .min_w(px(0.))
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .gap(px(4.))
                        .child(
                            div()
                                .min_w(px(0.))
                                .text_size(px(12.))
                                .text_color(c.text_secondary)
                                .child(if self.missing_base_pose {
                                    t!("SkinPreview.static_pose_hint")
                                } else {
                                    t!("SkinPreview.viewport_hint")
                                }),
                        )
                        .child(
                            h_stack()
                                .items_center()
                                .gap(px(4.))
                                .child(rotate)
                                .child(reset),
                        ),
                )
            });

        let controls = v_stack()
            .min_w(px(0.))
            .gap(px(8.))
            .child(accessory_row(
                if cape {
                    t!("SkinPreview.display_mode")
                } else {
                    t!("SkinPreview.model")
                },
                mode.into_any_element(),
            ))
            .when(!cape, |panel| {
                panel.child(accessory_row(
                    t!("SkinPreview.layer"),
                    layer.into_any_element(),
                ))
            })
            .when(!texture_view && self.can_animate(), |panel| {
                panel.child(accessory_row(
                    t!("SkinPreview.motion"),
                    motion.into_any_element(),
                ))
            })
            .when(
                !texture_view && matches!(&self.mesh, Some(Ok(_))) && !self.can_animate(),
                |panel| {
                    panel.child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(t!("SkinPreview.no_motion_rig")),
                    )
                },
            );

        let panel = v_stack()
            .min_w(px(0.))
            .gap(px(20.))
            .when(split, |panel| panel.w(px(280.)).flex_none())
            .when(!split, |panel| panel.w_full())
            .child(render_skin_pack_picker(
                &self.skins,
                self.selected_index,
                self.selector_page,
                c,
                cx,
            ))
            .child(controls);

        div()
            .w_full()
            .flex()
            .gap(px(if split { 24. } else { 18. }))
            .items_start()
            .when(!split, |body| body.flex_col())
            .child(stage)
            .child(panel)
    }
}

impl Render for SkinPreviewWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        if self.motion != PreviewMotion::Still && self.can_animate() && !self.shows_texture() {
            window.request_animation_frame();
        }
        let colors = self.theme_colors(now, cx);
        if self.embedded {
            let viewport = window.viewport_size();
            let split = viewport.width >= px(800.);
            let stage_height = if split {
                (viewport.height * 0.58).clamp(px(216.), px(380.))
            } else {
                (viewport.height * 0.34).clamp(px(148.), px(220.))
            };
            return self.render_embedded(&colors, now, split, stage_height, cx);
        }
        let model_label = self.automatic_model_label();
        let skin_label = self.current_skin_label();
        let is_cape_preview = self
            .current_skin()
            .is_some_and(|skin| skin.cape_texture_path.is_some());
        let cape_mode_label = match self.cape_mode {
            CapePreviewMode::Cape => t!("CapePreview.mode_cape"),
            CapePreviewMode::ElytraFolded => t!("CapePreview.mode_elytra_folded"),
            CapePreviewMode::ElytraSpread => t!("CapePreview.mode_elytra_spread"),
        };
        let layer_label = if self.layer_mode.is_extruded() {
            t!("SkinPreview.layer_3d")
        } else {
            t!("SkinPreview.layer_flat")
        };
        let skin_counter = if self.skins.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.selected_index + 1, self.skins.len())
        };

        div()
            .size_full()
            .bg(colors.paper)
            .text_color(colors.text_primary)
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(58.))
                    .px(px(18.))
                    .border_b_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(render_current_preview(self.current_skin(), &colors))
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(self.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11.))
                                            .text_color(colors.text_secondary)
                                            .child(if is_cape_preview {
                                                SharedString::from(format!("{skin_label} · {skin_counter} · {cape_mode_label}"))
                                            } else {
                                                t!("SkinPreview.subtitle",
                                                    layer = &layer_label,
                                                    skin = &skin_label,
                                                    counter = &skin_counter,
                                                    model = &model_label)
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .when(self.skins.len() > 1, |this| {
                                this.child(
                                    self.render_button(
                                        &colors,
                                        "skin-preview-previous",
                                        lucide_gpui::icon!(chevron_left),
                                        false,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.select_previous_skin(cx);
                                        }),
                                    ),
                                )
                                .child(
                                    self.render_button(
                                        &colors,
                                        "skin-preview-next",
                                        lucide_gpui::icon!(chevron_right),
                                        false,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.select_next_skin(cx);
                                        }),
                                    ),
                                )
                            })
                            .when(is_cape_preview, |this| this.child(
                                self.render_button(&colors, "cape-preview-mode", lucide_gpui::icon!(wind), true)
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.toggle_cape_mode(cx);
                                    })),
                            ))
                            .when(!is_cape_preview, |this| this.child(
                                self.render_button(
                                    &colors,
                                    "skin-preview-toggle-layer-mode",
                                    lucide_gpui::icon!(layers_2),
                                    self.layer_mode.is_extruded(),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.toggle_layer_mode(cx);
                                    }),
                                ),
                            ))
                            .child(
                                self.render_button(
                                    &colors,
                                    "skin-preview-toggle-motion",
                                    if self.motion != PreviewMotion::Still {
                                        lucide_gpui::icon!(pause)
                                    } else {
                                        lucide_gpui::icon!(play)
                                    },
                                    self.motion != PreviewMotion::Still,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_walking(window.animation_time(), cx);
                                    }),
                                ),
                            )
                            .child(
                                self.render_button(
                                    &colors,
                                    "skin-preview-close",
                                    lucide_gpui::icon!(x),
                                    false,
                                )
                                .on_click(|_event, window, _cx| {
                                    window.remove_window();
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(self.render_canvas(&colors,now,cx)),
            )
            .when(self.skins.len() > 1, |this| {
                this.child(render_skin_selector(
                    &self.skins,
                    self.selected_index,
                    self.selector_expanded,
                    self.selector_page,
                    &colors,
                    cx,
                ))
            })
    }
}

pub fn open_skin_preview_window(init: SkinPreviewWindowInit, cx: &mut App) {
    let title = if init
        .skins
        .first()
        .is_some_and(|skin| skin.cape_texture_path.is_some())
    {
        t!("CapePreview.window_title", name = &init.title).to_string()
    } else {
        t!("SkinPreview.window_title", name = &init.title).to_string()
    };
    let options = skin_preview_window_options(cx);
    let window = cx.open_window(options, move |window, cx| {
        window.set_title(&title);
        window.on_window_should_close(cx, |window, _cx| {
            window.remove_window();
            true
        });
        window.activate_window();

        let view = cx.new(|cx| SkinPreviewWindowView::new(init, window, cx));
        cx.new(|cx| crate::ui::runtime::root_view::RootView::new(view, window, cx))
    });

    if let Err(error) = window {
        eprintln!("Failed to open skin preview window: {error:?}");
    }
}

fn skin_preview_window_options(cx: &mut App) -> WindowOptions {
    let mut options = WindowOptions::default();
    let fixed_size = size(
        px(SKIN_PREVIEW_WINDOW_WIDTH),
        px(SKIN_PREVIEW_WINDOW_HEIGHT),
    );
    options.window_bounds = Some(WindowBounds::centered(fixed_size, cx));
    options.window_min_size = Some(fixed_size);
    options.is_resizable = false;
    options.is_minimizable = true;
    options.is_movable = true;

    #[cfg(windows)]
    {
        options.titlebar = Some(TitlebarOptions {
            title: Some(t!("SkinPreview.title")),
            appears_transparent: false,
            ..Default::default()
        });
        options.window_background = WindowBackgroundAppearance::Opaque;
    }

    options
}

fn centered_status(colors: &ThemeColors, label: SharedString) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.surface)
        .text_size(px(12.))
        .text_color(colors.text_secondary)
        .child(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        PreviewMotion, SKIN_PREVIEW_MAX_WHEEL_LINES_PER_EVENT, SKIN_PREVIEW_WHEEL_ZOOM_PER_LINE,
        skin_preview_wheel_zoom_factor,
    };

    #[test]
    fn paused_walk_time_stays_neutral_during_pointer_rerenders() {
        let started = Instant::now();
        let later = started + Duration::from_secs(20);
        assert_eq!(PreviewMotion::Still.time(started, later), Duration::ZERO,);
    }

    #[test]
    fn running_walk_time_uses_the_frame_clock() {
        let started = Instant::now();
        let now = started + Duration::from_millis(250);
        assert_eq!(
            PreviewMotion::Walk.time(started, now),
            Duration::from_millis(250),
        );
    }

    #[test]
    fn run_has_a_faster_cycle_without_advancing_the_still_pose() {
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        assert!(PreviewMotion::Run.time(start, now) > PreviewMotion::Walk.time(start, now));
        assert_eq!(PreviewMotion::Still.time(start, now), Duration::ZERO);
    }

    #[test]
    fn wheel_zoom_tracks_fractional_scroll_delta() {
        let one_line = skin_preview_wheel_zoom_factor(16.0, 16.0);
        let quarter_line = skin_preview_wheel_zoom_factor(4.0, 16.0);
        let reverse_line = skin_preview_wheel_zoom_factor(-16.0, 16.0);

        assert!((one_line - SKIN_PREVIEW_WHEEL_ZOOM_PER_LINE).abs() < 1.0e-6);
        assert!(quarter_line > 1.0 && quarter_line < one_line);
        assert!((reverse_line - one_line.recip()).abs() < 1.0e-6);
    }

    #[test]
    fn wheel_zoom_clamps_single_event_spikes() {
        let clamped = skin_preview_wheel_zoom_factor(10_000.0, 16.0);
        let expected =
            SKIN_PREVIEW_WHEEL_ZOOM_PER_LINE.powf(SKIN_PREVIEW_MAX_WHEEL_LINES_PER_EVENT);
        assert!((clamped - expected).abs() < 1.0e-6);
    }
}
