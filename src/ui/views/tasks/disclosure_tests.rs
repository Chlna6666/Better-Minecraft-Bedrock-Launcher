//! Production task-card disclosure interaction in a real GPUI test window.
use super::*;
use crate::ui::state::{i18n::I18n, theme::ThemeState};
use gpui::{Modifiers, TestAppContext, px, size};

fn snapshot(
    id: &str,
    title: &str,
    parent: Option<&str>,
    status: &str,
    done: u64,
    total: u64,
    message: Option<&str>,
) -> Arc<TaskSnapshot> {
    Arc::new(TaskSnapshot {
        id: id.into(),
        title: title.into(),
        detail: None,
        stage: if parent.is_some() {
            TaskStage::DOWNLOADING
        } else {
            TaskStage::DOWNLOADING_PROTON_GDK
        },
        total: Some(total),
        done,
        speed_bytes_per_sec: 0.,
        eta: "unknown".into(),
        percent: Some(done as f64 * 100. / total as f64),
        status: status.into(),
        cancel_requested: false,
        message: message.map(Arc::from),
        supports_pause: false,
        visualization: None,
        started_at_unix: 1,
        last_update_unix: 1,
        sequence: 1,
        visibility: task_manager::TaskVisibility::Visible,
        parent_id: parent.map(Arc::from),
        task_type: if parent.is_some() {
            task_manager::TaskType::Transfer
        } else {
            task_manager::TaskType::Workflow
        },
        generic_title: false,
    })
}

#[gpui::test]
fn workflow_disclosure_toggles_all_assets_in_narrow_and_wide_windows(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(I18n::new());
        cx.set_global(ThemeState::default());
    });
    let (view, visual) = cx.add_window_view(|_, _| {
        let tasks = [
            snapshot("fixture-bundle", "Proton-GDK", None, "running", 0, 1, None),
            snapshot(
                "fixture-complete",
                "GamePatch.zip",
                Some("fixture-bundle"),
                "completed",
                10,
                10,
                None,
            ),
            snapshot(
                "fixture-error",
                "GDK-Proton-xuser.tar.gz",
                Some("fixture-bundle"),
                "error",
                20,
                90,
                Some("Failed to read source"),
            ),
            snapshot(
                "fixture-running",
                "Proton-Launch-umu.tar.gz",
                Some("fixture-bundle"),
                "running",
                30,
                100,
                None,
            ),
            snapshot(
                "fixture-queued",
                "GameRunningFixKit.tar.gz",
                Some("fixture-bundle"),
                "queued",
                0,
                10,
                None,
            ),
        ];
        let render_model =
            build_render_model_from_snapshots(tasks.iter().cloned(), TaskFilter::All);
        // Inject snapshots instead of starting real downloads or subscribing to
        // shared global task records from concurrently executing tests.
        TasksPageView {
            _subscriptions: Vec::new(),
            confirm_dialog: None,
            details_task: None,
            expanded_workflows: Default::default(),
            task_snapshots: tasks
                .into_iter()
                .map(|task| (task.id.clone(), task))
                .collect(),
            dismissed_completed: Default::default(),
            render_model,
            filter: TaskFilter::All,
            card_motions: Default::default(),
            pending_exit_motions: Default::default(),
            transition_cards: Default::default(),
            motion_sequence: 0,
            active: true,
        }
    });
    for width in [420., 1069.] {
        visual.simulate_resize(size(px(width), px(660.)));
        visual.run_until_parked();
        let closed = visual
            .debug_bounds("task-card-fixture-bundle")
            .expect("workflow card");
        let button = visual
            .debug_bounds("task-disclose-fixture-bundle")
            .expect("disclosure button");
        assert!(button.left() >= closed.left() && button.right() <= closed.right());
        assert!(visual.debug_bounds("task-child-fixture-complete").is_none());
        assert!(visual.debug_bounds("task-child-fixture-error").is_none());
        visual.simulate_click(button.center(), Modifiers::none());
        visual.run_until_parked();
        let expanded = visual
            .debug_bounds("task-card-fixture-bundle")
            .expect("expanded workflow");
        assert!(expanded.size.height > closed.size.height);
        assert_eq!(
            visual
                .debug_bounds("task-disclose-fixture-bundle")
                .unwrap()
                .top(),
            button.top()
        );
        let complete = visual
            .debug_bounds("task-child-fixture-complete")
            .expect("completed child");
        let failed = visual
            .debug_bounds("task-child-fixture-error")
            .expect("failed child");
        let error = visual
            .debug_bounds("task-child-error-fixture-error")
            .expect("failure details");
        let running = visual
            .debug_bounds("task-child-fixture-running")
            .expect("running child");
        let queued = visual
            .debug_bounds("task-child-fixture-queued")
            .expect("queued child");
        for bounds in [complete, failed, running, queued] {
            assert!(bounds.left() >= expanded.left() && bounds.right() <= expanded.right());
            assert!(bounds.top() >= button.bottom() && bounds.bottom() <= expanded.bottom());
        }
        assert!(error.left() >= failed.left() && error.right() <= failed.right());
        assert!(error.top() >= failed.top() && error.bottom() <= failed.bottom());
        visual.update(|_, cx| {
            let model = &view.read(cx).render_model.active[0];
            assert!((model.percent.unwrap() - 6000. / 210.).abs() < 0.001);
            assert!(
                model
                    .children
                    .iter()
                    .any(|child| child.status.as_ref() == "completed")
            );
            assert!(
                model
                    .children
                    .iter()
                    .any(|child| child.status.as_ref() == "error")
            );
            assert!(
                model
                    .children
                    .iter()
                    .any(|child| child.status.as_ref() == "running")
            );
            assert!(
                model
                    .children
                    .iter()
                    .any(|child| child.status.as_ref() == "queued")
            );
        });
        visual.simulate_click(button.center(), Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds("task-child-fixture-complete").is_none());
        assert!(
            visual
                .debug_bounds("task-child-error-fixture-error")
                .is_none()
        );
        assert_eq!(
            visual
                .debug_bounds("task-card-fixture-bundle")
                .unwrap()
                .size,
            closed.size
        );
    }
}
