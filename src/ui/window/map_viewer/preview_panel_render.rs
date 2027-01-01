use super::model::*;
use super::panels::*;
use super::prelude::*;
use super::preview_detached::Preview3dDetachDrag;

#[derive(Clone, Copy, Debug)]
struct Preview3dWorldFrame {
    center: [f32; 3],
    fit_scale: f32,
}

impl View {
    pub(super) fn render_preview_3d_panel(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let _i18n = cx.global::<I18n>();
        let selection = self.selection_status();
        let status = self.preview_3d_status_label();
        let stats = self.preview_3d_stats_label();
        let mesh = self.preview_3d.mesh.clone();
        let camera = self.preview_3d.camera;
        let model_rotation = self.preview_3d.model_rotation;
        let view = cx.entity();
        let detach_view = view.downgrade();

        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(14.))
            .py(px(10.))
            .min_w(px(0.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(3.0))
                    .cursor_move()
                    .id("preview-3d-detach-header")
                    .on_drag(
                        Preview3dDetachDrag,
                        move |_drag: &Preview3dDetachDrag, position, window, cx| {
                            let window_origin = window.bounds().origin;
                            let detached_origin = point(
                                window_origin.x + position.x - px(140.0),
                                window_origin.y + position.y - px(28.0),
                            );
                            if let Some(view) = detach_view.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.open_detached_preview_3d(Some(detached_origin), false, cx)
                                });
                            }
                            cx.new(|_| Preview3dDetachDrag)
                        },
                    )
                    .child(panel_title(colors, t!("MapViewer.preview_3d")))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(colors.text_muted)
                            .child(selection),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        preview_control(
                            colors,
                            "preview-detach",
                            lucide_gpui::icon!(external_link),
                            t!("MapViewer.separate_window"),
                        ).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.open_detached_preview_3d(None, false, cx)
                            }),
                        ),
                    )
                    .child(preview_control(
                        colors,
                        "preview-refresh",
                        lucide_gpui::icon!(refresh_cw),
                        t!("common.refresh"),
                    ).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.refresh_preview_3d_exact(cx)),
                    ))
                    .child(
                        preview_control(
                            colors,
                            "preview-reset",
                            lucide_gpui::icon!(rotate_ccw),
                            t!("MapViewer.reset_camera"),
                        ).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.reset_preview_3d_camera(cx)
                            }),
                        ),
                    )
                    .child(dock_close_button(colors).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| this.close_right_panel(cx)),
                    )),
            );

        div()
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .bg(colors.paper)
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(colors.text_secondary)
            .child(header)
            .when_some(mesh.as_deref(), |panel, mesh| {
                panel.child(
                    div()
                        .flex_none()
                        .px(px(14.))
                        .pb(px(10.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(status_badge(colors, status))
                        .child(preview_metrics(colors, mesh, stats)),
                )
            })
            .child(self.render_preview_3d_canvas(colors, mesh, camera, model_rotation, cx))
    }

    /// Both sides of an import comparison manipulate one camera. Use the
    /// same capture/release paths for source and output, including release
    /// outside the view and an interrupted right-button orbit.
    pub(super) fn preview_pointer_surface(&self, colors: &ThemeColors, cx: &Context<Self>) -> Div {
        let mut canvas = div().flex_1().w_full().min_w(px(0.)).min_h(px(0.))
            .overflow_hidden().bg(colors.surface);
        for (button, mode) in [
            (MouseButton::Left, Preview3dDragMode::RotateModel),
            (MouseButton::Right, Preview3dDragMode::OrbitCamera),
        ] {
            let release = |this: &mut Self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                if this.release_preview_3d_pointer_capture("preview pointer release", cx) {
                    cx.stop_propagation();
                }
            };
            canvas = canvas
                .on_mouse_down(button, cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.preview_3d_focus_handle.focus(window, cx);
                    this.cancel_pointer_captures("preview pointer down", cx);
                    this.preview_3d_begin_drag(mode, event.position, cx);
                    cx.stop_propagation();
                }))
                .on_mouse_up(button, cx.listener(release))
                .on_mouse_up_out(button, cx.listener(release));
        }
        canvas
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if event.pressed_button.is_none() {
                    this.release_preview_3d_pointer_capture(
                        "preview_3d mouse move without pressed button",
                        cx,
                    );
                    cx.stop_propagation();
                    return;
                }
                if this.preview_3d.drag.is_none() {
                    this.release_preview_3d_pointer_capture(
                        "preview_3d mouse move without preview drag",
                        cx,
                    );
                    cx.stop_propagation();
                    return;
                }
                match event.pressed_button {
                    Some(MouseButton::Left) => this.preview_3d_rotate_model_to(event.position, cx),
                    Some(MouseButton::Right) => this.preview_3d_orbit_camera_to(event.position, cx),
                    _ => {
                        this.release_preview_3d_pointer_capture(
                            "preview_3d mouse move with unsupported button",
                            cx,
                        );
                    }
                }
                cx.stop_propagation();
            }))
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                let delta = event.delta.pixel_delta(px(48.0));
                if delta.y == px(0.0) {
                    cx.stop_propagation();
                    return;
                }
                let factor = if delta.y > px(0.0) { 1.12 } else { 0.90 };
                this.preview_3d_zoom_by(factor, cx);
                cx.stop_propagation();
            }))
    }

    pub(super) fn render_preview_3d_canvas(
        &self,
        colors: &ThemeColors,
        mesh: Option<Arc<Preview3dMesh>>,
        camera: Preview3dCamera,
        model_rotation: Preview3dModelRotation,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut panel = self.preview_pointer_surface(colors, cx)
            .track_focus(&self.preview_3d_focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if is_preview_3d_navigation_key(key) {
                    this.press_navigation_key(
                        key,
                        event.keystroke.modifiers,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _window, cx| {
                let key = event.keystroke.key.as_str();
                if is_preview_3d_navigation_key(key) {
                    this.release_navigation_key(key, cx);
                    cx.stop_propagation();
                }
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &ModifiersChangedEvent, window, cx| {
                    this.sync_modifier_navigation(event.modifiers, window, cx);
                    cx.stop_propagation();
                },
            ));

        if let Some(mesh) = mesh {
            // Converted OBJ/image previews must use their own mesh bounds. Reusing
            // the world's region selection bounds makes imported models microscopic.
            let importing = self.import_active();
            let selection_bounds = if importing {
                None
            } else {
                self.preview_3d.signature.map(|signature| signature.bounds)
            };
            let world_frame = preview_3d_world_frame(mesh.as_ref(), selection_bounds, importing);
            match mesh.scene_view_for(
                camera,
                world_frame.center,
                world_frame.fit_scale,
                model_rotation,
            ) {
                Ok(scene_view) => {
                    panel = panel.child(
                        div()
                            .relative()
                            .size_full()
                            .overflow_hidden()
                            .child(gpui_3d::scene_view::element(scene_view)),
                    );
                }
                Err(error) => {
                    tracing::error!(%error, "failed to configure map preview scene view");
                }
            }
        } else {
            panel = panel.child(preview_placeholder(colors, self.preview_3d_empty_label()));
        }

        panel
    }
}

fn preview_3d_world_frame(
    mesh: &Preview3dMesh,
    selection_bounds: Option<bedrock_world::SlimeChunkBounds>,
    import_preview: bool,
) -> Preview3dWorldFrame {
    let (center_x, center_z, horizontal_span) = selection_bounds.map_or_else(
        || {
            let min_x = f64::from(mesh.min_x);
            let max_x = f64::from(mesh.max_x) + 1.0;
            let min_z = f64::from(mesh.min_z);
            let max_z = f64::from(mesh.max_z) + 1.0;
            (
                ((min_x + max_x) * 0.5) as f32,
                ((min_z + max_z) * 0.5) as f32,
                (max_x - min_x).max(max_z - min_z).max(1.0) as f32,
            )
        },
        |bounds| {
            let min_x = f64::from(bounds.min_chunk_x.saturating_mul(16));
            let max_x = f64::from(bounds.max_chunk_x.saturating_add(1).saturating_mul(16));
            let min_z = f64::from(bounds.min_chunk_z.saturating_mul(16));
            let max_z = f64::from(bounds.max_chunk_z.saturating_add(1).saturating_mul(16));
            (
                ((min_x + max_x) * 0.5) as f32,
                ((min_z + max_z) * 0.5) as f32,
                (max_x - min_x).max(max_z - min_z).max(1.0) as f32,
            )
        },
    );

    let min_y = f64::from(mesh.min_y);
    let max_y = f64::from(mesh.max_y) + 1.0;
    let center_y = ((min_y + max_y) * 0.5) as f32;
    let vertical_span = (max_y - min_y).max(1.0) as f32;
    let fitted_span = horizontal_span.max(vertical_span * 1.25).max(1.0);

    Preview3dWorldFrame {
        center: [center_x, center_y, center_z],
        // Leave room for perspective and the bottom corners of a rotated
        // model. This changes camera framing only, never mesh density or LOD.
        fit_scale: if import_preview { 1.68 } else { 1.48 } / fitted_span,
    }
}

fn is_preview_3d_navigation_key(key: &str) -> bool {
    matches!(
        key,
        "w" | "a" | "s" | "d" | "up" | "left" | "down" | "right" | "space" | "shift"
    )
}
