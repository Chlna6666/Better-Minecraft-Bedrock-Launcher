//! The editor is a native document window. Its activity bar stays anchored;
//! open tabs are references to existing workspaces, never hidden render trees.
use super::prelude::*;
use super::layout::{IDE_ACTIVITY_WIDTH, IDE_COMMAND_HEIGHT, IDE_DOCUMENT_HEIGHT};
use crate::ui::components::{icon::themed_icon, tooltip::Tooltip};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct MapToolStripeSnapshot {
    pub workspace: Workspace,
    pub world3d_editor_open: bool,
}

#[derive(Default)]
pub struct MapToolStripeView {
    snapshot: Option<MapToolStripeSnapshot>,
}

impl MapToolStripeView {
    pub fn set_snapshot(&mut self, snapshot: MapToolStripeSnapshot, cx: &mut Context<Self>) {
        if self.snapshot.as_ref() != Some(&snapshot) {
            self.snapshot = Some(snapshot);
            cx.notify();
        }
    }
}

impl EventEmitter<MapViewerAction> for MapToolStripeView {}

impl Render for MapToolStripeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let Some(s) = self.snapshot.as_ref() else { return div() };
        let destinations = [
            ("map", lucide_gpui::icon!(map), t!("MapViewer.map"), Workspace::Map),
            ("players", lucide_gpui::icon!(users), t!("MapViewer.players"), Workspace::Players),
            ("model", lucide_gpui::icon!(blocks), t!("MapViewer.core.tool_stripe.model_to_blocks"), Workspace::Model),
            ("pixels", lucide_gpui::icon!(image), t!("MapViewer.core.tool_stripe.pixel_art"), Workspace::Pixels),
            ("maps", lucide_gpui::icon!(layers), t!("MapViewer.core.tool_stripe.map_art"), Workspace::MapArt),
        ];
        let activity = |id: &'static str, icon, label: SharedString, selected: bool, action| {
            Tooltip::new(label).attach(
                div().id(id).relative().w_full().h(px(IDE_COMMAND_HEIGHT)).flex_none().cursor_pointer()
                    .flex().justify_center().items_center()
                    .when(selected, |el| el.bg(c.paper)
                        .child(div().absolute().left_0().top(px(9.)).bottom(px(9.)).w(px(3.)).bg(c.accent)))
                    .when(!selected, |el| el.hover(|h| h.bg(c.surface_hover)))
                    .child(themed_icon(icon, 19., if selected { c.accent } else { c.text_secondary }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| {
                        cx.emit(action);
                        cx.stop_propagation();
                    })),
            )
        };
        div().w(px(IDE_ACTIVITY_WIDTH)).h_full().flex_none().flex().flex_col()
            .border_r_1().border_color(c.border).bg(c.surface)
            .children(destinations.into_iter().map(|(id, icon, title, page)| {
                activity(id, icon, title, s.workspace == page, MapViewerAction::Navigate(page))
            }))
            .child(div().flex_1())
            .child(activity("world-3d", lucide_gpui::icon!(boxes), t!("MapViewer.core.tool_stripe.world3d_editor"),
                s.world3d_editor_open, MapViewerAction::ShowWorld3dEditor))
    }
}

impl super::model::View {
    pub(super) fn render_documents(&self, c: &ThemeColors, window: &Window, cx: &mut Context<Self>) -> Div {
        let active = self.ui_state.workspace();
        let Some(studio) = self.studio.upgrade() else {return div()};
        let tabs = studio.read(cx).tab_row(c, self.window_width, self.studio.clone());
        let command = |id: &'static str, icon, label: SharedString, selected: bool, action| {
            Tooltip::new(label).attach(
                div().id(id).size(px(30.)).flex_none().rounded(px(6.)).cursor_pointer()
                    .window_control_area(WindowControlArea::Client)
                    .flex().items_center().justify_center().hover(|h| h.bg(c.surface_hover))
                    .child(themed_icon(icon, 16., if selected { c.accent } else { c.text_primary }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        this.handle_action(action, cx);
                        cx.stop_propagation();
                    })),
            )
        };
        let panel = self.ui_state.right_panel_open.then_some(self.ui_state.active_right_panel);
        div().h(px(IDE_DOCUMENT_HEIGHT)).flex_none().flex().items_center()
            .bg(c.surface).border_b_1().border_color(c.border).pr(px(6.))
            .when(cfg!(windows), |bar| bar.window_control_area(WindowControlArea::Drag))
            .child(tabs)
            .child(div().flex_1().h_full()
                .when(cfg!(windows), |space| space.occlude().window_control_area(WindowControlArea::Drag)))
            .when(active == Workspace::Map, |bar| bar
                .child(command("import", lucide_gpui::icon!(upload), t!("MapViewer.import"), false, MapViewerAction::ImportStructureFile))
                .child(command("nbt", lucide_gpui::icon!(file_text), "NBT".into(), panel == Some(MapViewerRightPanel::Nbt), MapViewerAction::ToggleRightPanel(MapViewerRightPanel::Nbt)))
                .child(command("preview", lucide_gpui::icon!(box), t!("MapViewer.core.tool_stripe.preview_3d"), panel == Some(MapViewerRightPanel::Preview3d), MapViewerAction::ToggleRightPanel(MapViewerRightPanel::Preview3d)))
                .child(command("inspector", lucide_gpui::icon!(panel_right), t!("MapViewer.layers_inspector"), self.ui_state.tools_inspector_visible(), MapViewerAction::ToggleLeftPanelKind(MapViewerLeftPanel::Tools))))
            .when(self.import_active() && self.import_has_source(), |bar| bar.child(
                command("parameters", lucide_gpui::icon!(panel_right), t!("MapViewer.studio.parameters"),
                    !self.ui_state.parameters_hidden, MapViewerAction::ToggleParameters)))
            .child(command("more", lucide_gpui::icon!(ellipsis), t!("MapViewer.more"), false, MapViewerAction::ToggleTopMore))
            .when(cfg!(windows), |bar| bar.child(super::studio::Studio::caption_controls(c, window, self.studio.clone())))
    }
}
