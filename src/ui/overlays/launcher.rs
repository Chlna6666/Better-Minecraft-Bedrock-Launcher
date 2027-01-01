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
    #[cfg(target_os = "windows")]
    if cx.try_global::<crate::ui::state::launch_prereq::LaunchPrereqState>()
        .is_some_and(|state| state.needs_attention()) {
        return div().into_any_element();
    }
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

    // Render the same mutually exclusive layers as the real root, without a game
    // process, installer, registry write or a request to a network service.
    struct PreflightProbe;
    impl Render for PreflightProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let snapshot = launcher::snapshot(cx);
            let colors = cx.global::<ThemeState>().colors(window.animation_time());
            div().relative().size_full().bg(colors.bg).text_color(colors.text_primary)
                .child(render_launcher_overlay(&snapshot, window, cx))
                .child(crate::ui::overlays::launch_prereq::render(window, cx))
        }
    }

    #[gpui::test]
    fn routine_check_and_repair_never_stack_two_dialogs(cx: &mut TestAppContext) {
        use crate::ui::state::launch_prereq::{LaunchPrereqState, PendingLaunchVersion};
        use crate::core::minecraft::launcher::preflight::{LaunchPrerequisiteCheck, LaunchPlatform};
        let version = PendingLaunchVersion {
            folder: "26.40".into(), name: "Fixture".into(), version: "1.26.40".into(),
            kind: "GDK".into(), path: "fixture".into(), launch_args: None,
            world_account: None,
        };
        let generation = cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            let mut task = LauncherState::default();
            task.begin("fixture", version.folder.clone(), version.name.clone(), version.version.clone(),
                       version.kind.clone(), version.path.clone(), None, "".into(), Instant::now());
            task.apply_task_logs(Arc::from([Arc::from("Checking")]), 1);
            cx.set_global(task);
            let mut pre = LaunchPrereqState::default();
            let id = pre.begin(version.clone());
            cx.set_global(pre);
            id
        });
        let (_, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<LaunchPrereqState>(|_, cx| cx.notify()).detach();
            cx.observe_global::<LauncherState>(|_, cx| cx.notify()).detach();
            PreflightProbe
        });
        visual.simulate_resize(size(px(760.), px(420.)));
        visual.run_until_parked();
        assert!(visual.debug_bounds("launch-task-paper").is_some());
        assert!(visual.debug_bounds("launch-prerequisite-dialog").is_none());
        visual.update(|_, cx| {
            cx.update_global(|pre: &mut LaunchPrereqState, _| {
                pre.set_check_if_matches(generation, LaunchPrerequisiteCheck {
                    architecture: Default::default(), platform: LaunchPlatform::Uwp, developer_mode_required: true,
                    missing_uwp_dependencies: vec![], game_input_plan: None, windows_app_sdk_plan: None
                });
            });
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("launch-task-paper").is_none());
        assert!(visual.debug_bounds("launch-prerequisite-dialog").is_some());
        visual.update(|_, cx| {
            cx.update_global(|pre: &mut LaunchPrereqState, _| { pre.recheck(version); });
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("launch-task-paper").is_some());
        assert!(visual.debug_bounds("launch-prerequisite-dialog").is_none());
    }

    #[gpui::test]
    fn launch_disclosure_uses_only_its_control_and_keeps_actions_visible(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.set_global(crate::ui::state::launch_prereq::LaunchPrereqState::default());
            let mut state = LauncherState::default();
            state.begin(
                "keyboard-fixture",
                "26.40".into(),
                "Microsoft.MinecraftUWP".into(),
                "1.26.40.5".into(),
                "GDK".into(),
                "".into(),
                None,
                "0.2.122.0".into(),
                Instant::now(),
            );
            state.apply_snapshot(launch_snapshot("running"));
            state.apply_task_logs(Arc::from([Arc::from("Fixture log")]), 1);
            cx.set_global(state);
        });
        let (_, visual) = cx.add_window_view(|_, _| PreflightProbe);
        for (dark, width, height) in [(false, 1069., 660.), (true, 400., 380.)] {
            visual.update(|_, cx| {
                let mut theme = ThemeState::default();
                theme.target_dark = dark;
                cx.set_global(theme);
            });
            visual.simulate_resize(size(px(width), px(height)));
            visual.run_until_parked();
            let status = visual.debug_bounds("launch-task-status").expect("status row");
            let button = visual.debug_bounds("launch-task-log-disclosure").expect("log control");
            let closed = visual.debug_bounds("launch-task-paper").expect("dialog");
            assert!(button.size.width < status.size.width / 2.);
            assert!(button.right() <= status.right() + px(1.));
            assert!(button.origin.x > status.center().x);
            assert!((button.center().y - status.center().y).abs() <= px(1.));
            assert!(visual.debug_bounds("launch-task-log-panel").is_none());

            visual.simulate_click(point(status.left() + px(10.), status.center().y), Modifiers::none());
            visual.run_until_parked();
            assert!(visual.debug_bounds("launch-task-log-panel").is_none());

            visual.simulate_click(button.center(), Modifiers::none());
            visual.run_until_parked();
            let panel = visual.debug_bounds("launch-task-log-panel").expect("opened logs");
            let button = visual.debug_bounds("launch-task-log-disclosure").expect("unchanged control");
            let footer = visual.debug_bounds("launch-task-footer").expect("fixed actions");
            let open = visual.debug_bounds("launch-task-paper").expect("expanded dialog");
            assert!(open.size.height > closed.size.height);
            assert!(panel.top() >= button.bottom());
            assert!(panel.bottom() <= footer.top() + px(1.));
            assert!(footer.bottom() <= open.bottom() + px(1.));

            visual.simulate_click(button.center(), Modifiers::none());
            visual.run_until_parked();
            assert!(visual.debug_bounds("launch-task-log-panel").is_none());
            assert_eq!(
                visual.debug_bounds("launch-task-paper").expect("closed again").size,
                closed.size,
            );
        }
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
        for dark in [false, true] {
            visual.update(|_, cx| {
                let mut theme = ThemeState::default();
                theme.target_dark = dark;
                theme.from = if dark { 1. } else { 0. };
                theme.to = theme.from;
                cx.set_global(theme);
            });
            for (w, h) in [(760., 420.), (1069., 660.)] {
                visual.simulate_resize(size(px(w), px(h)));
                visual.run_until_parked();
                let paper = visual.debug_bounds("launch-task-paper").expect("launch dialog");
                let footer = visual.debug_bounds("launch-task-footer").expect("fixed action bar");
                assert!(paper.size.height <= px(h * 0.9 + 1.));
                assert!(footer.size.height >= px(34.) && footer.bottom() <= paper.bottom() + px(1.));
                assert!(footer.origin.y >= paper.origin.y);
            }
        }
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
