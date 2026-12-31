use gpui::*;

use crate::ui::state::launch_prereq::LaunchPrereqState;

mod legacy;

pub fn render(window: &mut Window, cx: &mut App) -> AnyElement {
    // Onboarding is a separate guided tour, not a launch modal.
    let visible = cx.global::<LaunchPrereqState>().needs_attention();
    render_if(visible, window, cx)
}

pub(crate) fn render_if(visible: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = cx.global::<LaunchPrereqState>();
    let layer = if visible {
        legacy::render(state, window, cx)
    } else {
        div().into_any_element()
    };
    crate::ui::components::modal::retained_dialog_keyboard(
        layer,
        "launch-prereq-keyboard",
        visible,
        crate::ui::hooks::launcher::dismiss_prerequisites,
        window,
        cx,
    )
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use crate::ui::state::{
        i18n::I18n,
        launch_prereq::{LaunchPrereqMode, LaunchPrereqOperation},
        theme::ThemeState,
    };

    struct PrerequisiteProbe(FocusHandle);

    impl Render for PrerequisiteProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
                .child(div().track_focus(&self.0).child("Launch"))
                .child(super::render(window, cx))
        }
    }

    #[gpui::test]
    fn prerequisite_dialog_keyboard_protects_busy_operations_and_restores_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            let mut state = LaunchPrereqState::default();
            state.visible = false;
            state.mode = LaunchPrereqMode::Launch;
            cx.set_global(state);
        });
        let (view, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<LaunchPrereqState>(|_, cx| cx.notify()).detach();
            PrerequisiteProbe(cx.focus_handle().tab_stop(true))
        });
        let trigger = view.read_with(visual, |view, _| view.0.clone());
        visual.update(|window, cx| {
            window.focus(&trigger, cx);
            cx.update_global(|state: &mut LaunchPrereqState, _| {
                state.visible = true;
                state.operation = Some(LaunchPrereqOperation::InstallingGameInput);
            });
        });
        visual.run_until_parked();
        for width in [760., 1069., 1366.] {
            visual.simulate_resize(size(px(width), px(660.)));
            visual.run_until_parked();
            let bounds = visual.debug_bounds("launch-prerequisite-dialog").expect("runtime paper mounted");
            assert_eq!(bounds.size.width, px(472.));
            assert!(bounds.size.height > px(0.) && bounds.size.height <= px(594.));
        }
        visual.simulate_keystrokes("tab shift-tab escape");
        visual.update(|window, cx| {
            assert!(!trigger.is_focused(window));
            let state = cx.global::<LaunchPrereqState>();
            assert!(state.visible);
            assert_eq!(state.operation, Some(LaunchPrereqOperation::InstallingGameInput));
            cx.update_global(|state: &mut LaunchPrereqState, _| {
                state.operation = None;
                state.error_message = Some("Fixture error".into());
            });
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            assert!(!cx.global::<LaunchPrereqState>().visible);
            assert!(trigger.is_focused(window));
        });
    }
}
