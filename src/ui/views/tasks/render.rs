use super::TasksPageView;
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use gpui::*;

mod card;
mod overlay;
mod page;
mod progress;
mod shell;

pub(crate) use overlay::preview_task_details;
pub use overlay::render_overlay;

use shell::{
    TaskVisualKind, page_shell, task_icon_button, task_status_accent, task_text_main,
    task_text_secondary, task_tile, task_visual_kind,
};

impl Render for TasksPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(now);
        page::render(colors, self, window, cx)
    }
}
