use super::model::*;
use super::panels::*;
use super::prelude::*;

impl View {
    pub(super) fn render_player_quick_actions(
        &self,
        colors: &ThemeColors,
        _i18n: &I18n,
        cx: &mut Context<Self>,
    ) -> Div {
        let pending = self.players.pending_save_confirmation.as_ref();
        let move_label = if pending == Some(&PlayerQuickEdit::MoveToMapCenter) {
            t!("MapViewer.confirm_move")
        } else {
            t!("MapViewer.move_player_to_center")
        };
        let dimension_edit = PlayerQuickEdit::SetDimension(self.dimension);
        let dimension_label_text = if pending == Some(&dimension_edit) {
            t!("MapViewer.confirm_dimension")
        } else {
            t!("MapViewer.set_current_dimension")
        };
        let clear_label = if pending == Some(&PlayerQuickEdit::ClearInventory) {
            t!("MapViewer.confirm_clear_inventory")
        } else {
            t!("MapViewer.clear_inventory")
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(toolbar_button(colors, move_label).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.run_player_quick_edit(PlayerQuickEdit::MoveToMapCenter, cx)
                }),
            ))
            .child(toolbar_button(colors, dimension_label_text).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.run_player_quick_edit(PlayerQuickEdit::SetDimension(this.dimension), cx)
                }),
            ))
            .child(danger_button(colors, clear_label).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.run_player_quick_edit(PlayerQuickEdit::ClearInventory, cx)
                }),
            ))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(colors.text_muted)
                    .child(t!("MapViewer.dangerous_action_hint")),
            )
    }
}
