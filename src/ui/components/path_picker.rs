//! Shared native path field: editable input + platform picker commands.
//! Selecting a name is not a filesystem capability or an IO operation.
use bmcbl_plugin_api::{PathDialog, PathPicker, PathPickerMode};
use gpui::{
    AnyElement, App, Entity, Focusable, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use std::{path::PathBuf, rc::Rc};

use crate::ui::{
    components::{button::command, icon::themed_icon, input::{Input, InputState}},
    theme::{ThemeColors, tokens::{font, space}},
};

#[derive(Default)]
struct PickerState {
    pending: bool,
    error: Option<(String, SharedString)>,
}

/// Reusable for first-party forms and plugin path fields. The caller owns
/// the value and its business validation; on_selected must reject stale results.
pub(crate) fn path_field(
    id: SharedString,
    input: &Entity<InputState>,
    placeholder: &str,
    spec: &PathPicker,
    colors: &ThemeColors,
    window: &mut Window,
    cx: &mut App,
    on_selected: impl Fn(String, &mut App) -> bool + 'static,
) -> AnyElement {
    let scope = window.use_keyed_state(SharedString::from(format!("{id}-picker-state")), cx, |_, _| PickerState::default());
    let pending = scope.read(cx).pending;
    let disabled = pending || spec.disabled;
    let current = input.read(cx).value().to_string();
    if scope.read(cx).error.as_ref().is_some_and(|(previous, _)| *previous != current) {
        // Do not revive a failed selection message if the user later edits
        // the field back to its old spelling.
        scope.update(cx, |state, _| state.error = None);
    }
    let mut actions = div().flex().flex_wrap().items_center().gap(px(space::XS));
    let on_selected = Rc::new(on_selected);
    for (index, choice) in spec.choices.iter().enumerate() {
        let choice = choice.clone();
        let icon = match choice.mode {
            PathPickerMode::Folder => lucide_gpui::icon!(folder_open),
            PathPickerMode::OpenFile => lucide_gpui::icon!(file),
            PathPickerMode::SaveFile => lucide_gpui::icon!(save),
        };
        let button = command(colors, SharedString::from(format!("{id}-browse-{index}")), false)
            .h(px(38.))
            .max_w(px(210.))
            .child(themed_icon(icon, 16., colors.text_secondary).flex_none())
            .child(div().min_w(px(0.)).truncate().child(choice.label.clone()));
        let button = if disabled {
            button.tab_stop(false).cursor_default().opacity(0.45)
        } else {
            let state = scope.clone();
            let input = input.clone();
            let on_selected = on_selected.clone();
            button.on_click(move |event, window, cx| {
                if !event.standard_click() || state.read(cx).pending { return; }
                let before = input.read(cx).value().to_string();
                let Some(dialog) = crate::utils::file_picker::prompt_path(window, &choice, &before) else { return; };
                state.update(cx, |state, cx| {
                    state.pending = true;
                    state.error = None;
                    cx.notify();
                });
                let weak_state = state.downgrade();
                let weak_input = input.downgrade();
                let choice = choice.clone();
                let on_selected = on_selected.clone();
                window.spawn(cx, async move |cx| {
                    let selected = dialog.await.map(|path| normalize_selected(path, &choice));
                    let _ = cx.update(|window, cx| {
                        // Ownership is tied to the original field/window, not
                        // the global process or an arbitrary plugin action.
                        let Some(scope) = weak_state.upgrade() else { return; };
                        let Some(input) = weak_input.upgrade() else { return; };
                        scope.update(cx, |scope, cx| { scope.pending = false; cx.notify(); });
                        match selected {
                            Some(Ok(path)) => {
                                if on_selected(path.clone(), cx) {
                                    input.update(cx, |input, cx| input.accept_chosen_value(path, cx));
                                }
                            }
                            Some(Err(error)) => {
                                let message = match error {
                                    PathSelectionError::Encoding => crate::t!("PluginPathPicker.path_encoding"),
                                    PathSelectionError::Filter => crate::t!("PluginPathPicker.file_type"),
                                };
                                scope.update(cx, |s, cx| { s.error = Some((before, SharedString::from(message))); cx.notify(); });
                            }
                            None => {} // A cancel is not a change or an error.
                        }
                        input.read(cx).focus_handle(cx).focus(window, cx);
                        window.refresh();
                    });
                }).detach();
            })
        };
        actions = actions.child(button);
    }
    let input_view = if disabled {
        let value = if current.is_empty() { placeholder.to_owned() } else { current.clone() };
        div().w_full().h(px(38.)).pl(px(11.)).pr(px(4.)).rounded(px(10.))
            .border_1().border_color(colors.border).bg(colors.canvas_field)
            .flex().items_center().text_size(px(font::BODY)).text_color(colors.text_muted)
            .gap(px(3.))
            .child(div().flex_1().min_w(px(0.)).truncate().child(value))
            .child(div().size(px(28.)).flex_none())
            .into_any_element()
    } else {
        Input::new(input).cleanable(true).value_tooltip(true).h(px(38.)).w_full().min_w(px(0.)).into_any_element()
    };

    // Container-relative flex wrapping: an embedded modal/inspector can
    // occupy only a fraction of the window. Keep a useful editing width,
    // and flow commands onto the next row only if the actual field cannot
    // fit both. A sole input may still shrink to the entire narrower panel.
    let field = div().flex().flex_wrap().w_full().min_w(px(0.)).items_center().gap(px(space::SM))
        .child(div().flex_1().flex_basis(px(300.)).min_w(px(0.)).max_w_full().child(input_view))
        .child(actions.flex_none().min_w(px(0.)).max_w_full());
    let local_error = scope.read(cx).error.as_ref().filter(|(value, _)| *value == current).map(|(_, value)| value.clone());
    let error = local_error.or_else(|| spec.error.as_ref().map(|s| SharedString::from(s.clone())));
    div().w_full().min_w(px(0.)).flex().flex_col().gap(px(space::XS)).child(field)
        .children(error.map(|error| div().text_size(px(font::CAPTION)).text_color(colors.danger).child(error)))
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathSelectionError { Encoding, Filter }

fn normalize_selected(mut path: PathBuf, choice: &PathDialog) -> Result<String, PathSelectionError> {
    if choice.mode != PathPickerMode::Folder && !choice.filters.is_empty() {
        let mut extensions = choice.filters.iter().flat_map(|filter| &filter.extensions);
        if choice.mode == PathPickerMode::SaveFile && path.extension().is_none() {
            if let Some(extension) = extensions.next() {
                path.set_extension(extension);
            }
        }
        if !choice.filters.iter().flat_map(|filter| &filter.extensions).any(|extension| {
            path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        }) {
            return Err(PathSelectionError::Filter);
        }
    }
    path.into_os_string().into_string().map_err(|_| PathSelectionError::Encoding)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_filter_is_case_insensitive_and_save_appends_only_missing_extension() {
        let picker = PathPicker::save_file("Save", "ZIP", &["zip"], "world.zip");
        let choice = &picker.choices[0];
        assert_eq!(normalize_selected(PathBuf::from("world"), choice), Ok("world.zip".into()));
        assert_eq!(normalize_selected(PathBuf::from("world.ZIP"), choice), Ok("world.ZIP".into()));
        assert_eq!(normalize_selected(PathBuf::from("world.exe"), choice), Err(PathSelectionError::Filter));
        let choice = &PathPicker::open_file("Open", "ZIP", &["zip"]).choices[0];
        assert_eq!(normalize_selected(PathBuf::from("world"), choice), Err(PathSelectionError::Filter));
    }
}
