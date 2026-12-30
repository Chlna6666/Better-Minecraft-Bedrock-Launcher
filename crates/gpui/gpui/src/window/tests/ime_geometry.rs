use super::*;
use crate::{Element, IntoElement, Utf16Selection};
use std::ops::Range;

#[derive(Clone)]
struct Editor {
    focus: FocusHandle,
    geometry: Rc<Cell<Bounds<Pixels>>>,
    selection: Rc<Cell<(usize, usize, bool)>>,
    requested_offset: Rc<Cell<usize>>,
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.clone()
    }
}

impl IntoElement for Editor {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Editor {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(&self.focus, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_input_handler(&self.focus, self.clone(), cx);
    }
}

impl InputHandler for Editor {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Utf16Selection> {
        let (start, end, reversed) = self.selection.get();
        Some(Utf16Selection {
            range: start..end,
            reversed,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        None
    }
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        None
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        assert_eq!(range.start, range.end, "publish the insertion point");
        self.requested_offset.set(range.start);
        Some(self.geometry.get())
    }
}

fn caret(x: f32, y: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(0.), px(20.)))
}

#[gpui::test]
fn ime_geometry_follows_committed_selection_and_does_not_follow_scene_only_frames(
    cx: &mut TestAppContext,
) {
    let start = caret(80., 160.);
    let geometry = Rc::new(Cell::new(start));
    let selection = Rc::new(Cell::new((2, 6, false)));
    let requested_offset = Rc::new(Cell::new(0));
    let (editor, window) = cx.add_window_view(|_, cx| Editor {
        focus: cx.focus_handle(),
        geometry: geometry.clone(),
        selection: selection.clone(),
        requested_offset: requested_offset.clone(),
    });
    window.update(|window, cx| {
        let native = window.platform_window.as_test().unwrap().clone();
        native.enable_ime_geometry();
        window.active.set(true);
        window.focus(&editor.read(cx).focus.clone(), cx);
        window.refresh();
        window.draw(cx).clear();
        assert_eq!(native.ime_geometry(), Some(start));
        assert_eq!(requested_offset.get(), 6);

        let after = caret(32., 70.);
        geometry.set(after);
        selection.set((2, 6, true));
        window.refresh();
        window.draw(cx).clear();
        assert_eq!(native.ime_geometry(), Some(after));
        assert_eq!(requested_offset.get(), 2);

        // A renderer-only presentation must not publish uncommitted geometry.
        // A platform presentation *request* is intentionally allowed to be
        // merged with pending UI work, so exercise the presentation phase
        // itself rather than scheduling a potentially mixed frame.
        geometry.set(caret(190., 140.));
        window.present();
        assert_eq!(native.ime_geometry(), Some(after));

        window.blur(cx);
        window.refresh();
        window.draw(cx).clear();
        assert_eq!(native.ime_geometry(), None);
    });
}
