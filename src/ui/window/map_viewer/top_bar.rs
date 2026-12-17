//! Contextual map controls. Unlike document navigation they never appear
//! over a backpack, image or model preview.
use super::actions::MapViewerAction;
use super::model::ViewerMode;
use super::panels::mode_button;
use super::prelude::*;
use crate::ui::components::icon::themed_icon;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MapTopBarSnapshot {
    pub width: f32,
    pub mode: ViewerMode,
    pub y_layer: i32,
    pub zoom_percent: f32,
}

impl MapTopBarSnapshot {
    pub(super) fn inline_y(self) -> bool { self.width >= 475. }
    pub(super) fn inline_zoom(self) -> bool { self.width >= 598. }
}

#[derive(Default)]
pub struct MapTopBarView {
    snapshot: Option<MapTopBarSnapshot>,
}

impl MapTopBarView {
    pub fn set_snapshot(&mut self, snapshot: MapTopBarSnapshot, cx: &mut Context<Self>) {
        if self.snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        self.snapshot = Some(snapshot);
        cx.notify();
    }
}

impl EventEmitter<MapViewerAction> for MapTopBarView {}

impl Render for MapTopBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let Some(s) = self.snapshot else { return div() };
        let stepper = |label: SharedString, value: String, minus, plus| {
            let button = |icon, action| {
                div().size(px(28.)).flex().items_center().justify_center().cursor_pointer()
                    .rounded(px(7.)).hover(|h| h.bg(c.surface_hover))
                    .child(themed_icon(icon, 15., c.text_primary))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| {
                        cx.emit(action); cx.stop_propagation();
                    }))
            };
            div().flex().items_center().gap(px(2.)).text_size(px(12.))
                .text_color(c.text_primary)
                .child(div().pl(px(5.)).text_color(c.text_secondary).child(label))
                .child(button(lucide_gpui::icon!(minus), minus))
                .child(div().min_w(px(32.)).text_center().font_weight(FontWeight::SEMIBOLD).child(value))
                .child(button(lucide_gpui::icon!(plus), plus))
        };
        let split = || div().w(px(1.)).h(px(18.)).mx(px(4.)).bg(c.border);
        let modes = [
            (ViewerMode::Surface, t!("MapViewer.mode_surface")),
            (ViewerMode::Biome, t!("MapViewer.mode_biome")),
            (ViewerMode::Height, t!("MapViewer.mode_height")),
            (ViewerMode::Layer, t!("MapViewer.mode_layer")),
            (ViewerMode::Cave, t!("MapViewer.mode_cave")),
        ];
        div().flex().items_center().gap(px(2.))
            .max_w(px((s.width - 28.).max(256.).min(680.)))
            .children(modes.into_iter().map(|(mode,label)| {
                mode_button(&c, label, s.mode == mode).on_mouse_down(MouseButton::Left,
                    cx.listener(move |_, _, _, cx| {cx.emit(MapViewerAction::SetMode(mode)); cx.stop_propagation()}))
            }))
            .when(s.inline_y(), |bar| bar.child(split()).child(
                stepper("Y".into(), s.y_layer.to_string(), MapViewerAction::StepY(-1), MapViewerAction::StepY(1))))
            .when(s.inline_zoom(), |bar| bar.child(split()).child(
                stepper("".into(), format!("{:.0}%", s.zoom_percent), MapViewerAction::ZoomBy(0.8), MapViewerAction::ZoomBy(1.25))))
    }
}
