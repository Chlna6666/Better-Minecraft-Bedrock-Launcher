use super::*;

#[gpui::test]
fn native_close_defers_app_access(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| EmptyTestView);
    let platform_window = cx.test_window(window.into());
    {
        let app = cx.app.borrow_mut();
        platform_window.simulate_close();
        assert!(app.windows.contains_key(window.window_id()));
    }
    cx.run_until_parked();
    assert!(!cx.app.borrow().windows.contains_key(window.window_id()));
}

#[gpui::test]
fn native_close_after_app_removal_is_harmless(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| EmptyTestView);
    let platform_window = cx.test_window(window.into());
    window
        .update(cx, |_, window, _| window.remove_window())
        .expect("window exists before removal");
    assert!(!cx.app.borrow().windows.contains_key(window.window_id()));
    platform_window.simulate_close();
    cx.run_until_parked();
    assert!(!cx.app.borrow().windows.contains_key(window.window_id()));
}

struct DependencyView(crate::Entity<usize>);

impl Render for DependencyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::div().child(self.0.read(cx).to_string())
    }
}

#[gpui::test]
fn closing_children_releases_their_render_dependencies(cx: &mut TestAppContext) {
    let model = cx.update(|cx| cx.new(|_| 42usize));
    let main = cx.add_window(|_, _| DependencyView(model.clone()));
    main.update(cx, |_, w, cx| w.draw(cx).clear()).unwrap();
    let baseline = cx.read(|cx| {
        (
            cx.tracked_entities.len(),
            cx.window_invalidators_by_entity.len(),
        )
    });
    for cycle in 0..24 {
        let child = cx.add_window(|_, _| DependencyView(model.clone()));
        let seen = child
            .update(cx, |_, w, cx| {
                w.draw(cx).clear();
                Rc::downgrade(&w.dirty_frame_diagnostics)
            })
            .unwrap();
        cx.update(|cx| {
            WindowTabRegistry::add_tab(
                cx,
                child.window_id(),
                vec![WindowTab::new("Child".into(), child.into())],
            );
            assert!(
                cx.global::<WindowTabRegistry>()
                    .tabs(child.window_id())
                    .is_some()
            );
        });
        cx.read(|cx| {
            let readers = &cx.window_invalidators_by_entity[&model.entity_id()];
            assert!(readers.contains_key(&main.window_id()));
            assert!(readers.contains_key(&child.window_id()));
        });
        if cycle % 2 == 0 {
            child.update(cx, |_, w, _| w.remove_window()).unwrap();
        } else {
            cx.test_window(child.into()).simulate_close();
        }
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(
                !cx.tracked_entities.contains_key(&child.window_id()),
                "cycle {cycle}: closed window still tracks render dependencies"
            );
            assert_eq!(
                cx.window_invalidators_by_entity[&model.entity_id()].len(),
                1
            );
            assert!(
                cx.window_invalidators_by_entity[&model.entity_id()]
                    .contains_key(&main.window_id())
            );
            assert_eq!(
                (
                    cx.tracked_entities.len(),
                    cx.window_invalidators_by_entity.len()
                ),
                baseline
            );
            assert!(
                cx.global::<WindowTabRegistry>()
                    .tabs(child.window_id())
                    .is_none()
            );
            assert!(
                seen.upgrade().is_none(),
                "closed window's invalidation state is still retained"
            );
        });
    }
}
