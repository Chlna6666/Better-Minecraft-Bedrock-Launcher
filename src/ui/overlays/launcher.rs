use crate::ui::components::modal;
use crate::ui::hooks::launcher::LauncherSnapshot;
use gpui::*;

pub(crate) mod presentation;
mod progress;
use progress::render_launch_dialog;

pub fn render_launcher_overlay(
    snapshot: &LauncherSnapshot,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if !snapshot.show_modal {
        return div().into_any_element();
    }

    let dialog = window
        .use_keyed_state("launch-dialog-dismiss", cx, |_, _| {
            modal::DismissHandle::new()
        })
        .read(cx)
        .clone();
    render_launch_dialog(snapshot, dialog, window, cx)
}

#[cfg(all(test, target_os = "windows"))]
mod keyboard_tests {
    use super::*;
    use crate::tasks::task_manager::{TaskSnapshot, TaskType, TaskVisibility};
    use crate::ui::hooks::launcher;
    use crate::ui::state::{i18n::I18n, launcher::LauncherState, theme::ThemeState};
    use std::sync::Arc;
    use std::time::Instant;

    struct LaunchDialogProbe {
        trigger: FocusHandle,
        sibling: FocusHandle,
        dismiss: modal::DismissHandle,
    }

    impl Render for LaunchDialogProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let snapshot = launcher::snapshot(cx);
            v_stack()
                .size_full()
                .child(div().track_focus(&self.trigger).child("Launch"))
                .child(div().track_focus(&self.sibling).child("Behind the dialog"))
                .when(snapshot.show_modal, |root| {
                    root.child(render_launch_dialog(
                        &snapshot,
                        self.dismiss.clone(),
                        window,
                        cx,
                    ))
                })
        }
    }

    fn launch_snapshot(status: &'static str) -> Arc<TaskSnapshot> {
        Arc::new(TaskSnapshot {
            id: Arc::from("keyboard-fixture"),
            title: Arc::from("Keyboard fixture"),
            detail: None,
            stage: crate::tasks::TaskStage::LAUNCHING,
            total: None,
            done: 0,
            speed_bytes_per_sec: 0.,
            eta: Arc::from(""),
            percent: Some(48.),
            status: Arc::from(status),
            cancel_requested: false,
            message: Some(Arc::from("Fixture message, no game process")),
            supports_pause: false,
            visualization: None,
            started_at_unix: 0,
            last_update_unix: 0,
            sequence: 0,
            visibility: TaskVisibility::Visible,
            parent_id: None,
            task_type: TaskType::Operation,
            generic_title: false,
        })
    }

    #[gpui::test]
    fn running_launcher_dialog_preserves_task_on_escape(cx: &mut TestAppContext) {
        verify_dialog_keyboard(cx, "running");
    }

    #[gpui::test]
    fn completed_launcher_dialog_restores_keyboard_focus(cx: &mut TestAppContext) {
        verify_dialog_keyboard(cx, "completed");
    }

    #[gpui::test]
    fn failed_launcher_dialog_restores_keyboard_focus(cx: &mut TestAppContext) {
        verify_dialog_keyboard(cx, "error");
    }

    fn verify_dialog_keyboard(cx: &mut TestAppContext, status: &'static str) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.set_global(LauncherState::default());
        });
        let (probe, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<LauncherState>(|_, cx| cx.notify())
                .detach();
            LaunchDialogProbe {
                trigger: cx.focus_handle().tab_stop(true),
                sibling: cx.focus_handle().tab_stop(true),
                dismiss: modal::DismissHandle::new(),
            }
        });
        let (trigger, sibling, dismiss) = probe.read_with(visual, |probe, _| {
            (
                probe.trigger.clone(),
                probe.sibling.clone(),
                probe.dismiss.clone(),
            )
        });
        visual.update(|window, cx| {
            window.focus(&trigger, cx);
            cx.update_global(|state: &mut LauncherState, _| {
                state.begin(
                    "keyboard-fixture",
                    "Test instance".into(),
                    "Test instance".into(),
                    "1.26.40".into(),
                    "GDK".into(),
                    "".into(),
                    None,
                    "".into(),
                    Instant::now(),
                );
                state.apply_snapshot(launch_snapshot(status));
                state.apply_task_logs(Arc::from([Arc::from("Fixture log")]), 1);
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(
                window.focused(cx).is_some(),
                "{status}: dialog has no initial focus"
            );
            assert!(
                !trigger.is_focused(window),
                "{status}: opening did not move focus"
            );
        });
        for key in ["tab", "tab", "tab", "tab", "shift-tab", "shift-tab"] {
            visual.simulate_keystrokes(key);
            visual.update(|window, _| {
                assert!(
                    !trigger.is_focused(window),
                    "{status}: focus left via {key}"
                );
                assert!(
                    !sibling.is_focused(window),
                    "{status}: focus reached background"
                );
            });
        }
        visual.simulate_keystrokes("escape");
        visual.update(|window, _| {
            assert!(
                dismiss.finish_requested_close_for_test(window.animation_time()),
                "{status}: Escape did not reach the dialog"
            );
        });
        probe.update(visual, |_, cx| cx.notify());
        visual.run_until_parked();
        visual.update(|window, cx| {
            let state = cx.global::<LauncherState>();
            assert!(!state.show_modal, "{status}: Esc must dismiss");
            assert!(
                trigger.is_focused(window),
                "{status}: focus must return to Launch"
            );
            assert_eq!(state.task_id.is_some(), status == "running");
            if status == "running" {
                assert!(state.launch_in_progress());
                assert!(!state.last_snapshot.as_ref().unwrap().cancel_requested);
            }
        });
    }
}
