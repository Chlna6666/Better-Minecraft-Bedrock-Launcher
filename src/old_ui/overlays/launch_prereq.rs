use gpui::*;

use crate::old_ui::state::launch_prereq::LaunchPrereqState;

mod legacy;

pub fn render(
    state: &LaunchPrereqState,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    if !state.needs_attention() {
        // 首次运行导览已经迁移到 RootView 上的独立 Guided Tour。
        // LaunchPrereqState 继续保留旧字段只用于兼容现有启动前置状态机，
        // 这里不再把 onboarding 当作 modal 渲染。
        return div().into_any_element();
    }

    legacy::render(state, window, cx)
}
